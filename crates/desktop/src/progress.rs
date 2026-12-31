//! What the window shows about a job, such as a sync or an import.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use jiff::ZonedDateTime;
use picha_core::{
    edit::{self, EditEvent, Working},
    import::{self, FileReading, ImportEvent, Reading, ReadingPace, Step},
    make_video::MakeEvent,
    sync::{self, SyncEvent},
    transfer::{ActiveUpload, Transfer},
};

/// The status of a job that has only just started.
pub const FIRST_STATUS: &str = "Looking for files…";

/// Most files were checked by an earlier sync, and an upload takes far longer than a check.
const SYNC_CHECK_SHARE: f64 = 0.1;
/// As far as the bar goes before the last file is done, which leaves a gap that can be seen. The last files can be tiny
/// next to the others.
const ALMOST_DONE: f64 = 0.98;

/// How much of the bar of a file that is imported is for copying it. The rest is for reading the copy back, which is
/// usually faster, as cards are slow.
const COPY_SHARE: f64 = 0.8;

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
    /// How many files weren't uploaded for having no location. They are among the skipped ones.
    held_back: usize,
    /// Files of the total that failed. `failures` also has those from the scan.
    failed: usize,
    /// Whether the files that need nothing have been left out of the total.
    is_total_known: bool,
    /// How much was uploaded, in bytes. `None` for other jobs, and until the files have been checked.
    pub transfer: Option<Transfer>,
    /// How much of an import has been read, and how fast that goes. Stays empty for other jobs.
    reading: ReadingPace,
    /// How far a change to metadata is. `None` for other jobs, and until the first file.
    working: Option<Working>,
    /// How much of a video has been made, from 0 to 1. `None` for other jobs.
    made: Option<f64>,
    /// Files that will be uploaded once more after a wait.
    pub waiting: Vec<Waiting>,
    /// Set while an upload waits for a server that can't be reached.
    pub outage: Option<Outage>,
    is_paused: bool,
    /// Whether an import only reads files that the user doesn't want. Those are then its results.
    pub is_declining: bool,
    /// Its ID in the history, once it is there.
    pub job: Option<i64>,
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

/// What an import or a change to metadata is doing with a file.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FileProgress {
    pub step: &'static str,
    /// In bytes.
    pub size: u64,
    /// From 0 to 1, or `None` if that can't be told.
    pub fraction: Option<f64>,
}

impl From<FileReading> for FileProgress {
    fn from(file: FileReading) -> Self {
        // One bar for both, as they belong together.
        let fraction = match file.step {
            Step::Copying => COPY_SHARE * file.fraction(),
            Step::CheckingCopy => COPY_SHARE + (1.0 - COPY_SHARE) * file.fraction(),
            Step::Checking | Step::Noting | Step::Declining => file.fraction(),
        };
        Self {
            step: match file.step {
                Step::Checking => "Checking",
                Step::Noting => "Already in Immich",
                Step::Declining => "Noting",
                Step::Copying => "Copying",
                Step::CheckingCopy => "Checking the copy",
            },
            size: file.size,
            fraction: Some(fraction),
        }
    }
}

impl From<Working> for FileProgress {
    fn from(working: Working) -> Self {
        Self {
            step: match working.step {
                edit::Step::Checking => "Checking",
                edit::Step::Writing => "Writing a copy",
                edit::Step::Comparing => "Comparing with the copy",
                edit::Step::CheckingCopy => "Checking the copy",
            },
            size: working.size,
            fraction: working.done.map(|done| ratio(done, working.size)),
        }
    }
}

/// A time during which the server can't be reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outage {
    pub reason: String,
    /// The time of day it began.
    pub since: String,
}

/// A file that waits for another attempt at uploading it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub path: PathBuf,
    pub reason: String,
    /// When that will be.
    pub until: Instant,
}

/// A file that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The file or folder, if it can be tried again by itself.
    pub path: Option<PathBuf>,
    /// Whether that is possible before the job has ended.
    pub can_rejoin: bool,
    /// The name of the file, or of a folder that couldn't be read.
    pub name: String,
    pub reason: String,
}

impl Failure {
    fn new(name: Option<String>, error: impl Into<anyhow::Error>) -> Self {
        Self {
            path: None,
            can_rejoin: false,
            name: name.unwrap_or_else(|| "Unknown file".to_owned()),
            reason: capitalised(&format!("{:#}", error.into())),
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
        if let Some(path) = attempted(&event) {
            self.waiting.retain(|waiting| waiting.path != path);
        }
        match event {
            SyncEvent::Recorded { job } => self.job = Some(job),
            SyncEvent::Found { files } => self.found(files, SYNC_CHECK_SHARE),
            SyncEvent::Hashing { path } => {
                self.checked += 1;
                self.status = self.checking();
                self.file = name(&path);
            }
            SyncEvent::Checked { to_upload, .. } => {
                // Those that couldn't be read stay part of the total.
                self.files = to_upload + self.failed;
                self.processed = self.failed;
                self.is_total_known = true;
            }
            // Counted by `transfer`.
            SyncEvent::Sending { .. } | SyncEvent::Interrupted { .. } => {}
            SyncEvent::Uploading { path, .. } => {
                self.file = name(&path);
            }
            SyncEvent::Retrying { path, wait, reason } => self.waiting.push(Waiting {
                path,
                reason: capitalised(&reason.to_string()),
                until: Instant::now() + wait,
            }),
            SyncEvent::ServerLost { reason } => {
                self.outage = Some(Outage {
                    reason: capitalised(&reason.to_string()),
                    since: ZonedDateTime::now().strftime("%H:%M").to_string(),
                });
            }
            SyncEvent::ServerBack => {
                self.outage = None;
                self.status = self.checking();
            }
            SyncEvent::Requeued { path, .. } => self.remove_failure(&path),
            SyncEvent::Uploaded { .. } => {
                self.succeeded += 1;
                self.processed += 1;
            }
            SyncEvent::Skipped {
                reason:
                    reason @ (sync::SkipReason::AlreadyInImmich
                    | sync::SkipReason::NoLocation
                    | sync::SkipReason::Matched
                    | sync::SkipReason::Withheld(_)),
                ..
            } => {
                self.skipped += 1;
                self.held_back += usize::from(matches!(reason, sync::SkipReason::NoLocation));
                // Before that, they aren't part of the total.
                self.processed += usize::from(self.is_total_known);
            }
            SyncEvent::Failed { error } => {
                let can_rejoin = matches!(error, sync::FileError::Upload { .. });
                let path = error.path().map(Path::to_owned);
                let name = path.as_deref().map(name);
                let failure = match error {
                    // The rest of the error only names the file again.
                    sync::FileError::Upload { source, .. } => Failure::new(name, source),
                    error => Failure::new(name, error),
                };
                self.failed(Failure {
                    path,
                    can_rejoin,
                    ..failure
                });
            }
            // Not part of the total.
            SyncEvent::Skipped {
                reason: sync::SkipReason::Sidecar,
                ..
            } => self.skipped += 1,
        }
        self.update_sync_status();
    }

    fn checking(&self) -> String {
        format!("Checking {} of {}", self.checked, self.files)
    }

    /// Says what the uploads are doing, once they have started, or that the server is gone.
    fn update_sync_status(&mut self) {
        if self.outage.is_some() && !self.is_paused {
            "Waiting for the server…".clone_into(&mut self.status);
            return;
        }
        let Some(transfer) = &self.transfer else {
            return;
        };
        let active = transfer.active().len();
        let sending = active.saturating_sub(self.waiting.len());
        self.status = match (self.is_paused, sending > 0) {
            (true, true) if sending == 1 => "Pausing after 1 file".to_owned(),
            (true, true) => format!("Pausing after {sending} files"),
            (true, false) => "Paused".to_owned(),
            (false, false) if active > 0 => "Lost contact, trying again…".to_owned(),
            (false, true) => format!("Uploading {} of {}", self.processed + 1, self.files),
            // Between two files, or at the end.
            (false, false) => return,
        };
    }

    /// Whether no new uploads are to be started.
    pub fn is_paused(&self) -> bool {
        self.is_paused
    }

    /// Whether it is paused, other than for files that are still being sent.
    pub fn is_pausing(&self) -> bool {
        self.is_paused && self.sending().next().is_some()
    }

    pub fn set_paused(&mut self, is_paused: bool) {
        self.is_paused = is_paused;
        // The speed is still needed while the last files are being sent.
        if !is_paused && let Some(transfer) = &mut self.transfer {
            transfer.restart_clock(Instant::now());
        }
        self.update_sync_status();
    }

    /// The files that are being sent now.
    pub fn sending(&self) -> impl Iterator<Item = &ActiveUpload> {
        let is_waiting = |path: &Path| self.waiting.iter().any(|waiting| waiting.path == path);
        self.transfer
            .iter()
            .flat_map(Transfer::active)
            .filter(move |upload| !is_waiting(&upload.path))
    }

    /// Forgets that this file failed, as it is being tried again.
    pub fn remove_failure(&mut self, path: &Path) {
        let is_it = |failure: &Failure| failure.path.as_deref() == Some(path);
        if let Some(index) = self.failures.iter().position(is_it) {
            self.failures.remove(index);
            // Those from the scan were never counted.
            self.processed = self.processed.saturating_sub(1);
            self.failed = self.failed.saturating_sub(1);
        }
    }

    pub fn apply_import(&mut self, event: ImportEvent) {
        match event {
            ImportEvent::Recorded { job } => self.job = Some(job),
            // Both checking and copying are counted by `reading`.
            ImportEvent::Found { files } => self.found(files, 0.0),
            ImportEvent::Remaining { files } => {
                self.to_check = files;
                self.files = files;
                self.is_total_known = true;
            }
            ImportEvent::Hashing { path } | ImportEvent::Importing { path } => {
                let action = if self.is_declining {
                    "Noting"
                } else {
                    "Importing"
                };
                self.status = format!("{action} {} of {}", self.processed + 1, self.files);
                self.file = name(&path);
            }
            ImportEvent::Reading(reading) => self.reading.apply(reading, Instant::now()),
            // Before that, they aren't part of the total.
            ImportEvent::Skipped { .. } if !self.is_total_known => self.skipped += 1,
            ImportEvent::Skipped {
                reason: import::SkipReason::Declined,
                ..
            } if self.is_declining => {
                self.succeeded += 1;
                self.processed += 1;
            }
            ImportEvent::Skipped { .. } => {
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
            EditEvent::Recorded { job } => self.job = Some(job),
            // Nothing is checked first.
            EditEvent::Found { files } => self.found(files, 0.0),
            EditEvent::Writing { path } => {
                self.status = format!("Changing {} of {}", self.processed + 1, self.files);
                self.file = name(&path);
            }
            EditEvent::Working(working) => self.working = Some(working),
            EditEvent::Written { .. } => {
                self.succeeded += 1;
                self.processed += 1;
            }
            EditEvent::Failed { error } => self.failed(Failure::new(error.path().map(name), error)),
        }
    }

    /// Takes in how far a video is that is made from the one with the name `original`.
    pub fn apply_make(&mut self, original: &str, event: MakeEvent) {
        let made = match event {
            MakeEvent::Recorded(job) => {
                self.job = Some(job);
                return;
            }
            MakeEvent::Progress(made) => made,
        };
        self.files = 1;
        original.clone_into(&mut self.file);
        self.made = Some(made);
        self.status = format!("{:.0}% done", (made * 100.0).floor());
    }

    /// The video is there.
    pub fn finish_make(&mut self) {
        self.succeeded = 1;
        self.processed = 1;
        self.made = Some(1.0);
    }

    fn found(&mut self, files: usize, check_share: f64) {
        self.to_check = files;
        self.files = files;
        self.check_share = check_share;
        self.status = format!("Found {files} files");
    }

    /// How much of an import has been read. `None` for other jobs, and until it is known what has to be read.
    pub fn reading(&self) -> Option<Reading> {
        self.reading.latest()
    }

    /// Which files an import is reading only to recognise them later, in words. `None` while there is more to copy.
    pub fn noting(&self) -> Option<&'static str> {
        let reading = self.reading()?;
        if reading.copied < reading.to_copy {
            return None;
        }
        match reading.file?.step {
            Step::Noting => Some("Noting files already in Immich"),
            Step::Declining => Some("Noting files you don’t want"),
            Step::Checking | Step::Copying | Step::CheckingCopy => None,
        }
    }

    /// How far it is with the current file, for an import or a change to metadata.
    pub fn file_progress(&self) -> Option<FileProgress> {
        let reading = self.reading().and_then(|reading| reading.file);
        reading
            .map(FileProgress::from)
            .or_else(|| self.working.map(FileProgress::from))
    }

    /// Bytes a second of late, if that is known.
    pub fn speed(&self, now: Instant) -> Option<u64> {
        match &self.transfer {
            Some(transfer) => transfer.speed(now),
            None => self.reading.speed(now),
        }
    }

    /// How long the rest will take, or only the files in progress if it is pausing.
    pub fn time_left(&self, now: Instant) -> Option<Duration> {
        match &self.transfer {
            Some(transfer) if self.is_paused => transfer.active_time_left(now),
            Some(transfer) => transfer.time_left(now),
            None => self.reading.time_left(now),
        }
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
        let result = match self.failures.len() {
            0 if self.did_nothing() => format!("Nothing {verb}"),
            0 => format!("{} {verb}", self.succeeded),
            failed => format!("{} {verb}, {failed} failed", self.succeeded),
        };
        match self.held_back {
            0 => result,
            1 => format!("{result} · 1 has no location"),
            held_back => format!("{result} · {held_back} have no location"),
        }
    }

    /// Whether files without a location are all there was, so that none was uploaded.
    pub fn did_nothing(&self) -> bool {
        self.succeeded == 0 && self.held_back > 0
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
        if let Some(made) = self.made {
            return made;
        }
        if self.to_check == 0 {
            return 0.0;
        }
        // Videos are many times larger than photos, so the number of files says little about an upload.
        let dealt_with = match (&self.transfer, self.reading(), &self.working) {
            (Some(transfer), ..) => transfer.fraction(),
            (_, Some(reading), _) if reading.total > 0 => ratio(reading.done, reading.total),
            // At the end, the last file may have failed before the end.
            (.., Some(working)) if working.total > 0 && self.processed < self.files => {
                ratio(working.finished, working.total)
            }
            _ => ratio(self.processed as u64, self.files as u64),
        };
        let fraction = self.check_share * ratio(self.checked as u64, self.to_check as u64)
            + (1.0 - self.check_share) * dealt_with;
        if self.processed < self.files {
            fraction.min(ALMOST_DONE)
        } else {
            fraction
        }
    }
}

/// How much of `total` is done, from 0 to 1.
fn ratio(done: u64, total: u64) -> f64 {
    if total == 0 {
        return 1.0;
    }
    #[expect(clippy::cast_precision_loss, reason = "a rough value is enough")]
    let ratio = done as f64 / total as f64;
    ratio.min(1.0)
}

/// The file whose wait for another attempt is over with this event, if it was waiting.
fn attempted(event: &SyncEvent) -> Option<&Path> {
    match event {
        SyncEvent::Uploading { path, .. }
        | SyncEvent::Interrupted { path }
        | SyncEvent::Uploaded { path }
        | SyncEvent::Skipped { path, .. } => Some(path),
        SyncEvent::Failed { error } => error.path(),
        _ => None,
    }
}

/// Starts a sentence with this text.
pub fn capitalised(text: &str) -> String {
    let mut letters = text.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(letters).collect()
    })
}

/// The name of a file, without its folder.
pub fn name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.display().to_string()
}

#[cfg(test)]
mod tests {
    use std::{io, time::Duration};

    use picha_core::{edit::Original, immich::ImmichError, sync::FileError};

    use super::*;

    #[test]
    fn shows_how_much_of_a_video_is_made() {
        let mut progress = Progress::new();
        progress.apply_make("GX010155.MP4", MakeEvent::Recorded(7));
        progress.apply_make("GX010155.MP4", MakeEvent::Progress(0.439));
        assert_eq!(progress.job, Some(7));
        assert_eq!(progress.percent(), 43);
        assert_eq!(progress.status, "43% done");
        assert_eq!(progress.file, "GX010155.MP4");
        progress.finish_make();
        assert_eq!(progress.outcome("made"), "1 made");
    }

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

    /// Two files of 100 bytes to upload, the first of which has started.
    fn uploading() -> Progress {
        after([
            SyncEvent::Found { files: 2 },
            SyncEvent::Checked {
                to_upload: 2,
                bytes: 200,
            },
            SyncEvent::Uploading {
                path: path(),
                size: 100,
            },
        ])
    }

    #[test]
    fn the_bar_is_not_full_before_the_last_file_is_done() {
        let (video, photo) = (PathBuf::from("a.mp4"), PathBuf::from("b.jpg"));
        let (large, small) = (1_000_000, 1);
        let mut progress = after([
            SyncEvent::Found { files: 2 },
            SyncEvent::Checked {
                to_upload: 2,
                bytes: large + small,
            },
            SyncEvent::Uploading {
                path: video.clone(),
                size: large,
            },
            SyncEvent::Uploaded { path: video },
            SyncEvent::Uploading {
                path: photo.clone(),
                size: small,
            },
        ]);
        progress.checked = 2;
        assert_fraction(&progress, ALMOST_DONE);
        progress.apply_sync(SyncEvent::Uploaded { path: photo });
        assert_fraction(&progress, 1.0);
    }

    #[test]
    fn a_file_waits_until_its_next_attempt() {
        let mut progress = uploading();
        progress.apply_sync(SyncEvent::Retrying {
            path: path(),
            wait: Duration::from_secs(4),
            reason: ImmichError::Stalled,
        });
        assert_eq!(progress.waiting[0].reason, "The upload stopped moving");
        assert_eq!(progress.status, "Lost contact, trying again…");
        assert_eq!(progress.sending().count(), 0);

        progress.apply_sync(SyncEvent::Uploading {
            path: path(),
            size: 100,
        });
        assert!(progress.waiting.is_empty());
        assert_eq!(progress.status, "Uploading 1 of 2");
        assert_eq!(progress.sending().count(), 1);
    }

    #[test]
    fn waits_for_a_server_that_is_gone() {
        let mut progress = uploading();
        progress.apply_sync(SyncEvent::ServerLost {
            reason: ImmichError::Stalled,
        });
        progress.apply_sync(SyncEvent::Interrupted { path: path() });
        assert_eq!(progress.status, "Waiting for the server…");
        assert_eq!(progress.sending().count(), 0);

        // It doesn't wait during a pause.
        progress.set_paused(true);
        assert_eq!(progress.status, "Paused");
        progress.set_paused(false);
        assert_eq!(progress.status, "Waiting for the server…");

        progress.apply_sync(SyncEvent::ServerBack);
        assert_eq!(progress.outage, None);
        progress.apply_sync(SyncEvent::Uploading {
            path: path(),
            size: 100,
        });
        assert_eq!(progress.status, "Uploading 1 of 2");
        assert!(progress.failures.is_empty());
    }

    #[test]
    fn pausing_waits_for_what_is_being_sent() {
        let mut progress = uploading();
        progress.set_paused(true);
        assert_eq!(progress.status, "Pausing after 1 file");
        assert!(progress.is_pausing());
        progress.apply_sync(SyncEvent::Uploaded { path: path() });
        assert_eq!(progress.status, "Paused");
        assert!(!progress.is_pausing());
    }

    #[test]
    fn a_file_that_is_tried_again_has_not_failed() {
        let mut progress = uploading();
        let source = ImmichError::Stalled;
        let error = FileError::Upload {
            path: path(),
            source,
        };
        progress.apply_sync(SyncEvent::Failed { error });
        assert!(progress.failures[0].can_rejoin);
        assert_eq!(progress.failures[0].reason, "The upload stopped moving");
        assert_eq!(progress.done_of_total(), "0 of 2");
        assert_fraction(&progress, 0.9 * 0.5);

        progress.apply_sync(SyncEvent::Requeued {
            path: path(),
            size: 100,
        });
        assert!(progress.failures.is_empty());
        assert_eq!(progress.done_of_total(), "0 of 2");
        assert_fraction(&progress, 0.0);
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
    fn copying_and_checking_the_copy_share_a_bar() {
        let fraction = |step, done| {
            let file = FileReading {
                step,
                done,
                size: 100,
            };
            (FileProgress::from(file).fraction.unwrap() * 100.0).round()
        };
        assert_eq!(fraction(Step::Checking, 100), 100.0);
        assert_eq!(fraction(Step::Copying, 50), 40.0);
        assert_eq!(fraction(Step::Copying, 100), 80.0);
        assert_eq!(fraction(Step::CheckingCopy, 0), 80.0);
        assert_eq!(fraction(Step::CheckingCopy, 100), 100.0);
    }

    #[test]
    fn says_why_nothing_was_uploaded() {
        let held_back = || SyncEvent::Skipped {
            path: path(),
            reason: sync::SkipReason::NoLocation,
        };
        let mut progress = after([SyncEvent::Found { files: 3 }, held_back()]);
        assert!(progress.did_nothing());
        assert_eq!(
            progress.outcome("uploaded"),
            "Nothing uploaded · 1 has no location"
        );
        progress.apply_sync(held_back());
        progress.apply_sync(SyncEvent::Checked {
            to_upload: 1,
            bytes: 100,
        });
        progress.apply_sync(SyncEvent::Uploaded { path: path() });
        assert!(!progress.did_nothing());
        assert_eq!(
            progress.outcome("uploaded"),
            "1 uploaded · 2 have no location"
        );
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
            path: Some(path()),
            can_rejoin: false,
            name: "a.jpg".into(),
            reason: "Could not read DCIM/a.jpg: bad sector".into(),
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
        assert_eq!(progress.percent(), 66);
        progress.apply_import(imported("a.xmp"));
        assert!((progress.fraction() - 1.0).abs() < f64::EPSILON);
        assert_eq!(progress.percent(), 100);
        assert_eq!(progress.outcome("imported"), "2 imported");
        assert_eq!(progress.done_of_total(), "3 of 3");
    }

    #[test]
    fn declined_files_are_the_result_if_nothing_else_is_asked() {
        let skipped = |reason| ImportEvent::Skipped {
            path: path(),
            reason,
        };
        for (is_declining, outcome) in [(true, "1 not imported"), (false, "0 not imported")] {
            let mut progress = Progress {
                is_declining,
                ..Progress::new()
            };
            for event in [
                ImportEvent::Found { files: 2 },
                ImportEvent::Remaining { files: 2 },
                skipped(import::SkipReason::Declined),
                skipped(import::SkipReason::SidecarAlone),
            ] {
                progress.apply_import(event);
            }
            assert_eq!(progress.outcome("not imported"), outcome);
            assert_eq!(progress.percent(), 100);
        }
    }

    #[test]
    fn a_metadata_change_goes_by_size() {
        let mut progress = Progress::default();
        progress.apply_edit(EditEvent::Found { files: 2 });
        progress.apply_edit(EditEvent::Writing { path: path() });
        let working = |step, done, finished| {
            EditEvent::Working(Working {
                step,
                done,
                size: 100,
                finished,
                total: 400,
            })
        };
        progress.apply_edit(working(edit::Step::Writing, Some(50), 50));
        assert_eq!(progress.percent(), 12);
        let file = progress.file_progress().unwrap();
        assert_eq!((file.step, file.fraction), ("Writing a copy", Some(0.5)));
        progress.apply_edit(working(edit::Step::Comparing, None, 100));
        assert_eq!(progress.percent(), 25);
        assert_eq!(progress.file_progress().unwrap().fraction, None);
        for _ in 0..2 {
            let source = io::Error::other("full");
            let error = edit::FileError::Io {
                path: path(),
                source,
            };
            progress.apply_edit(EditEvent::Failed { error });
        }
        assert_eq!(progress.percent(), 100);
    }

    #[test]
    fn an_import_goes_by_how_much_was_read() {
        let mut progress = Progress::default();
        progress.apply_import(ImportEvent::Found { files: 2 });
        progress.apply_import(ImportEvent::Remaining { files: 2 });
        progress.apply_import(ImportEvent::Reading(Reading {
            file: Some(FileReading {
                step: Step::Checking,
                done: 500,
                size: 1000,
            }),
            done: 500,
            total: 2000,
            copied: 0,
            to_copy: 1000,
        }));
        assert_eq!(progress.percent(), 25);
        let file = progress.file_progress().unwrap();
        assert_eq!((file.step, file.fraction), ("Checking", Some(0.5)));
        assert_eq!(progress.noting(), None);

        progress.apply_import(ImportEvent::Reading(Reading {
            file: Some(FileReading {
                step: Step::Noting,
                done: 100,
                size: 200,
            }),
            done: 1900,
            total: 2000,
            copied: 1000,
            to_copy: 1000,
        }));
        assert_eq!(progress.noting(), Some("Noting files already in Immich"));
    }
}
