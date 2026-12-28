//! What the window shows about a job, such as a sync or an import.

use std::{path::Path, time::Instant};

use picha_core::{
    edit::EditEvent,
    import::{self, ImportEvent},
    media::MediaKind,
    sync::{self, SyncEvent},
    transfer::Transfer,
};

/// The status of a job that has only just started.
pub const FIRST_STATUS: &str = "Looking for files…";

/// Files are read once to check them, and again to copy them.
const IMPORT_CHECK_SHARE: f64 = 0.5;
/// Most files were checked by an earlier sync, and an upload takes far longer than a check.
const SYNC_CHECK_SHARE: f64 = 0.1;

/// How far a job has got, built up from its events.
#[derive(Debug, Default)]
pub struct Progress {
    /// How many files are looked at first.
    to_check: usize,
    checked: usize,
    /// How much of the bar is for that, from 0 to 1.
    check_share: f64,
    /// How many files there are to import or upload, and so the total. Until they have been checked, this is all of them.
    files: usize,
    /// Files of the total that have been dealt with, however they ended.
    processed: usize,
    /// Imported or uploaded.
    succeeded: usize,
    skipped: usize,
    /// Files of the total that failed. `failures` also has those from the scan.
    failed: usize,
    /// Whether the files that need nothing have been left out of the total.
    is_total_known: bool,
    /// How much was uploaded, in bytes. `None` for other jobs, and until the files have been checked.
    pub transfer: Option<Transfer>,
    pub status: String,
    /// The name of the file the job is busy with.
    pub file: String,
    pub failures: Vec<Failure>,
}

/// What a page shows about the job that is running.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Activity {
    #[default]
    Idle,
    /// The job belongs to another page.
    Elsewhere,
    Here {
        status: String,
        percent: u8,
        /// Whether it has been told to stop.
        is_stopping: bool,
    },
}

impl Activity {
    pub fn is_here(&self) -> bool {
        matches!(self, Self::Here { .. })
    }

    pub fn can_cancel(&self) -> bool {
        matches!(
            self,
            Self::Here {
                is_stopping: false,
                ..
            }
        )
    }

    /// What the job is doing, if it belongs to the page.
    pub fn status(&self) -> Option<&str> {
        match self {
            Self::Here { status, .. } => Some(status),
            Self::Idle | Self::Elsewhere => None,
        }
    }

    /// From 0 to 1.
    pub fn fraction(&self) -> f64 {
        match self {
            Self::Here { percent, .. } => f64::from(*percent) / 100.0,
            Self::Idle | Self::Elsewhere => 0.0,
        }
    }
}

/// A file that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The name of the file, or of a folder that couldn't be read.
    pub name: String,
    pub reason: String,
}

impl Failure {
    fn new(name: Option<String>, error: impl Into<anyhow::Error>) -> Self {
        Self {
            name: name.unwrap_or_else(|| "Unknown file".to_owned()),
            reason: format!("{:#}", error.into()),
        }
    }
}

impl Progress {
    pub fn new() -> Self {
        Self {
            status: FIRST_STATUS.to_owned(),
            ..Self::default()
        }
    }

    pub fn apply_sync(&mut self, event: SyncEvent) {
        if matches!(event, SyncEvent::Checked { .. }) {
            self.transfer = Some(Transfer::default());
        }
        if let Some(transfer) = &mut self.transfer {
            transfer.apply(&event, Instant::now());
        }
        match event {
            SyncEvent::Found { files } => self.found(files, SYNC_CHECK_SHARE),
            SyncEvent::Hashing { path } => {
                self.checked += 1;
                self.status = format!("Checking {} of {}", self.checked, self.files);
                self.file = name(&path);
            }
            SyncEvent::Checked { to_upload, .. } => {
                // Those that couldn't be read stay part of the total.
                self.files = to_upload + self.failed;
                self.processed = self.failed;
                self.is_total_known = true;
            }
            // Counted by `transfer`.
            SyncEvent::Sending { .. } => {}
            SyncEvent::Uploading { path, .. } => {
                self.status = format!("Uploading {} of {}", self.processed + 1, self.files);
                self.file = name(&path);
            }
            SyncEvent::Retrying { .. } => {
                self.status = "Lost contact, trying again…".into();
            }
            SyncEvent::Uploaded { .. } => {
                self.succeeded += 1;
                self.processed += 1;
            }
            SyncEvent::Skipped {
                reason: sync::SkipReason::AlreadyInImmich | sync::SkipReason::NoLocation,
                ..
            } => {
                self.skipped += 1;
                // Before that, they aren't part of the total.
                self.processed += usize::from(self.is_total_known);
            }
            SyncEvent::Failed { error } => self.failed(Failure::new(error.path().map(name), error)),
            // Not part of the total.
            SyncEvent::Skipped {
                reason: sync::SkipReason::Sidecar,
                ..
            } => self.skipped += 1,
        }
    }

    pub fn apply_import(&mut self, event: ImportEvent) {
        match event {
            ImportEvent::Found { files } => self.found(files, IMPORT_CHECK_SHARE),
            ImportEvent::Remaining { files } => {
                self.to_check = files;
                self.files = files;
                self.is_total_known = true;
            }
            ImportEvent::Hashing { path } => {
                self.checked += 1;
                self.importing(&path);
            }
            ImportEvent::Importing { path } => {
                // Sidecars are part of the total, but aren't checked.
                if MediaKind::from_path(&path) == Some(MediaKind::Sidecar) {
                    self.checked += 1;
                }
                self.importing(&path);
            }
            // Before that, they aren't part of the total.
            ImportEvent::Skipped { .. } if !self.is_total_known => self.skipped += 1,
            ImportEvent::Skipped { reason, .. } => {
                if reason == import::SkipReason::SidecarAlone {
                    self.checked += 1;
                }
                self.skipped += 1;
                self.processed += 1;
            }
            ImportEvent::Imported { .. } | ImportEvent::Planned { .. } => {
                self.succeeded += 1;
                self.processed += 1;
            }
            ImportEvent::Failed { error } => {
                self.failed(Failure::new(error.path().map(name), error));
            }
        }
    }

    pub fn apply_edit(&mut self, event: EditEvent) {
        match event {
            // Nothing is checked first.
            EditEvent::Found { files } => self.found(files, 0.0),
            EditEvent::Writing { path } => {
                self.status = format!("Changing {} of {}", self.processed + 1, self.files);
                self.file = name(&path);
            }
            EditEvent::Written { .. } => {
                self.succeeded += 1;
                self.processed += 1;
            }
            EditEvent::Failed { error } => self.failed(Failure::new(error.path().map(name), error)),
        }
    }

    fn found(&mut self, files: usize, check_share: f64) {
        self.to_check = files;
        self.files = files;
        self.check_share = check_share;
        self.status = format!("Found {files} files");
    }

    fn importing(&mut self, path: &Path) {
        self.status = format!("Importing {} of {}", self.processed + 1, self.files);
        self.file = name(path);
    }

    fn failed(&mut self, failure: Failure) {
        // Before any file is found, failures come from the scan and aren't part of the total.
        if self.files > 0 {
            self.failed += 1;
            self.processed += 1;
        }
        self.failures.push(failure);
    }

    /// Whether it has got past looking at files, to importing or uploading them.
    pub fn has_results(&self) -> bool {
        self.processed > 0
    }

    /// How many files of the total are fine, whether or not anything had to be done.
    pub fn done_of_total(&self) -> String {
        format!("{} of {}", self.processed - self.failed, self.files)
    }

    /// What came of it. `verb` is what happens to the files that work, such as "imported".
    pub fn outcome(&self, verb: &str) -> String {
        match self.failures.len() {
            0 => format!("{} {verb}", self.succeeded),
            failed => format!("{} {verb}, {failed} failed", self.succeeded),
        }
    }

    pub fn skipped(&self) -> usize {
        self.skipped
    }

    /// The fraction as a whole percentage, rounded down.
    pub fn percent(&self) -> u8 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "between 0 and 100"
        )]
        let percent = (self.fraction() * 100.0) as u8;
        percent
    }

    /// From 0 to 1. Checking the files is the first part, and dealing with them the rest.
    pub fn fraction(&self) -> f64 {
        if self.to_check == 0 {
            return 0.0;
        }
        // Videos are many times larger than photos, so the number of files says little about an upload.
        let dealt_with = self
            .transfer
            .as_ref()
            .map_or_else(|| ratio(self.processed, self.files), Transfer::fraction);
        self.check_share * ratio(self.checked, self.to_check)
            + (1.0 - self.check_share) * dealt_with
    }
}

/// How much of `total` is done, from 0 to 1.
fn ratio(done: usize, total: usize) -> f64 {
    if total == 0 {
        return 1.0;
    }
    #[expect(clippy::cast_precision_loss, reason = "a rough value is enough")]
    let ratio = done as f64 / total as f64;
    ratio.min(1.0)
}

fn name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.display().to_string()
}

#[cfg(test)]
mod tests {
    use std::{io, path::PathBuf};

    use picha_core::{edit::Original, sync::FileError};

    use super::*;

    fn after(events: impl IntoIterator<Item = SyncEvent>) -> Progress {
        let mut progress = Progress::default();
        for event in events {
            progress.apply_sync(event);
        }
        progress
    }

    fn path() -> PathBuf {
        PathBuf::from("DCIM/a.jpg")
    }

    fn failed() -> SyncEvent {
        let error = FileError::Read {
            path: path(),
            source: io::Error::other("bad sector"),
        };
        SyncEvent::Failed { error }
    }

    fn assert_fraction(progress: &Progress, expected: f64) {
        let fraction = progress.fraction();
        assert!((fraction - expected).abs() < f64::EPSILON, "{fraction}");
    }

    #[test]
    fn starts_at_zero() {
        assert_fraction(&after([]), 0.0);
        assert_fraction(&after([SyncEvent::Found { files: 0 }]), 0.0);
        assert_eq!(after([]).percent(), 0);
    }

    #[test]
    fn follows_changes_to_metadata() {
        let mut progress = Progress::default();
        progress.apply_edit(EditEvent::Found { files: 2 });
        progress.apply_edit(EditEvent::Writing { path: path() });
        assert_eq!(progress.status, "Changing 1 of 2");
        progress.apply_edit(EditEvent::Written {
            path: path(),
            original: Original::Separate,
        });
        assert_fraction(&progress, 0.5);
        let error = picha_core::edit::FileError::Uploaded(path());
        progress.apply_edit(EditEvent::Failed { error });
        assert_fraction(&progress, 1.0);
        assert_eq!(progress.outcome("changed"), "1 changed, 1 failed");
        assert_eq!(progress.failures[0].name, "a.jpg");
    }

    #[test]
    fn counts_only_the_files_to_upload() {
        let skipped = SyncEvent::Skipped {
            path: path(),
            reason: sync::SkipReason::AlreadyInImmich,
        };
        let mut progress = after([
            SyncEvent::Found { files: 4 },
            SyncEvent::Hashing { path: path() },
            SyncEvent::Hashing { path: path() },
        ]);
        assert_eq!(progress.status, "Checking 2 of 4");
        assert_fraction(&progress, 0.05);

        progress.apply_sync(SyncEvent::Hashing { path: path() });
        progress.apply_sync(SyncEvent::Hashing { path: path() });
        progress.apply_sync(skipped);
        progress.apply_sync(SyncEvent::Skipped {
            path: path(),
            reason: sync::SkipReason::NoLocation,
        });
        assert!(!progress.has_results());
        progress.apply_sync(SyncEvent::Checked {
            to_upload: 2,
            bytes: 200,
        });
        progress.apply_sync(SyncEvent::Uploading {
            path: path(),
            size: 100,
        });
        assert_eq!(progress.status, "Uploading 1 of 2");
        assert_eq!(progress.file, "a.jpg");
        assert_fraction(&progress, 0.1);

        progress.apply_sync(SyncEvent::Uploaded { path: path() });
        assert_fraction(&progress, 0.55);
        assert_eq!(progress.percent(), 55);
        assert_eq!(progress.done_of_total(), "1 of 2");
        assert_eq!(progress.skipped(), 2);
    }

    #[test]
    fn having_nothing_to_upload_completes_the_bar() {
        let progress = after([
            SyncEvent::Found { files: 1 },
            SyncEvent::Skipped {
                path: path(),
                reason: sync::SkipReason::Sidecar,
            },
            SyncEvent::Hashing { path: path() },
            SyncEvent::Skipped {
                path: path(),
                reason: sync::SkipReason::AlreadyInImmich,
            },
            SyncEvent::Checked {
                to_upload: 0,
                bytes: 0,
            },
        ]);
        assert_fraction(&progress, 1.0);
        assert_eq!(progress.outcome("uploaded"), "0 uploaded");
        assert_eq!(progress.skipped(), 2);
    }

    #[test]
    fn a_file_that_cannot_be_read_stays_in_the_total() {
        let mut progress = after([
            SyncEvent::Found { files: 3 },
            failed(),
            SyncEvent::Checked {
                to_upload: 1,
                bytes: 100,
            },
        ]);
        progress.apply_sync(SyncEvent::Uploaded { path: path() });
        assert_eq!(progress.done_of_total(), "1 of 2");
    }

    #[test]
    fn a_file_that_cannot_be_read_still_completes_the_bar() {
        let progress = after([
            SyncEvent::Found { files: 1 },
            SyncEvent::Hashing { path: path() },
            failed(),
        ]);
        assert_fraction(&progress, 1.0);
        let failure = Failure {
            name: "a.jpg".into(),
            reason: "could not read DCIM/a.jpg: bad sector".into(),
        };
        assert_eq!(progress.failures, [failure]);
        assert_eq!(progress.done_of_total(), "0 of 1");
        assert_eq!(progress.outcome("uploaded"), "0 uploaded, 1 failed");
    }

    #[test]
    fn scan_failures_do_not_move_the_bar() {
        let progress = after([failed(), SyncEvent::Found { files: 1 }]);
        assert_fraction(&progress, 0.0);
        assert_eq!(progress.failures.len(), 1);
        assert_eq!(progress.done_of_total(), "0 of 1");
    }

    #[test]
    fn an_import_with_sidecars_fills_the_bar() {
        let mut progress = Progress::default();
        let path = |name: &str| PathBuf::from("/card").join(name);
        let importing = |name| ImportEvent::Importing { path: path(name) };
        let imported = |name| ImportEvent::Imported {
            from: path(name),
            to: path(name),
        };
        for event in [
            ImportEvent::Found { files: 5 },
            ImportEvent::Skipped {
                path: path("old.jpg"),
                reason: import::SkipReason::AlreadyImported,
            },
            ImportEvent::Skipped {
                path: path("old.xmp"),
                reason: import::SkipReason::SidecarAlone,
            },
            ImportEvent::Remaining { files: 3 },
            ImportEvent::Hashing {
                path: path("a.jpg"),
            },
            ImportEvent::Skipped {
                path: path("alone.xmp"),
                reason: import::SkipReason::SidecarAlone,
            },
            importing("a.jpg"),
            imported("a.jpg"),
            importing("a.xmp"),
        ] {
            progress.apply_import(event);
        }
        assert_eq!(progress.status, "Importing 3 of 3");
        assert_eq!(progress.file, "a.xmp");
        assert!(progress.fraction() < 1.0);
        assert_eq!(progress.percent(), 83);
        progress.apply_import(imported("a.xmp"));
        assert!((progress.fraction() - 1.0).abs() < f64::EPSILON);
        assert_eq!(progress.percent(), 100);
        assert_eq!(progress.outcome("imported"), "2 imported");
        assert_eq!(progress.done_of_total(), "3 of 3");
    }
}
