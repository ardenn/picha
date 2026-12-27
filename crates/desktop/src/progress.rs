//! What the window shows about a sync or an import.

use std::path::Path;

use picha_core::{
    import::{self, ImportEvent},
    media::MediaKind,
    sync::{self, SyncEvent},
};

/// How far a job has got, built up from its events.
#[derive(Debug, Default)]
pub struct Progress {
    files: usize,
    checked: usize,
    finished: usize,
    pub status: String,
    /// One line for each file that failed.
    pub failures: Vec<String>,
}

impl Progress {
    pub fn apply_sync(&mut self, event: SyncEvent) {
        match event {
            SyncEvent::Found { files } => self.found(files),
            SyncEvent::Hashing { .. } => self.checking(),
            SyncEvent::Uploading { path } => self.status = format!("Uploading {}", name(&path)),
            SyncEvent::Retrying { path, .. } => {
                self.status = format!("Lost contact, trying {} again", name(&path));
            }
            SyncEvent::Uploaded { .. }
            | SyncEvent::Skipped {
                reason: sync::SkipReason::AlreadyInImmich,
                ..
            } => self.finished += 1,
            SyncEvent::Failed { error } => self.failed(error),
            // Not part of the total.
            SyncEvent::Skipped {
                reason: sync::SkipReason::Sidecar,
                ..
            } => {}
        }
    }

    pub fn apply_import(&mut self, event: ImportEvent) {
        match event {
            ImportEvent::Found { files } => self.found(files),
            ImportEvent::Hashing { .. } => self.checking(),
            ImportEvent::Importing { path } => {
                // Sidecars are part of the total, but aren't checked.
                if MediaKind::from_path(&path) == Some(MediaKind::Sidecar) {
                    self.checked += 1;
                }
                self.status = format!("Importing {} of {}", self.finished + 1, self.files);
            }
            ImportEvent::Skipped { reason, .. } => {
                if reason == import::SkipReason::SidecarAlone {
                    self.checked += 1;
                }
                self.finished += 1;
            }
            ImportEvent::Imported { .. } | ImportEvent::Planned { .. } => self.finished += 1,
            ImportEvent::Failed { error } => self.failed(error),
        }
    }

    fn found(&mut self, files: usize) {
        self.files = files;
        self.status = format!("Found {files} files");
    }

    fn checking(&mut self) {
        self.checked += 1;
        self.status = format!("Checking {} of {}", self.checked, self.files);
    }

    fn failed(&mut self, error: impl Into<anyhow::Error>) {
        // Before any file is found, failures come from the scan and aren't part of the total.
        if self.files > 0 {
            self.finished += 1;
        }
        self.failures.push(format!("{:#}", error.into()));
    }

    /// From 0 to 1. Checking a file and dealing with it afterwards each count as half.
    pub fn fraction(&self) -> f64 {
        if self.files == 0 {
            return 0.0;
        }
        #[expect(clippy::cast_precision_loss, reason = "a rough value is enough")]
        let fraction = (self.checked + self.finished) as f64 / (self.files * 2) as f64;
        fraction
    }
}

fn name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.display().to_string()
}

#[cfg(test)]
mod tests {
    use std::{io, path::PathBuf};

    use picha_core::sync::FileError;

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
    }

    #[test]
    fn advances_when_a_file_is_checked_and_when_it_is_uploaded() {
        let mut progress = after([
            SyncEvent::Found { files: 2 },
            SyncEvent::Hashing { path: path() },
        ]);
        assert_eq!(progress.status, "Checking 1 of 2");
        assert_fraction(&progress, 0.25);

        progress.apply_sync(SyncEvent::Hashing { path: path() });
        progress.apply_sync(SyncEvent::Uploading { path: path() });
        assert_eq!(progress.status, "Uploading a.jpg");
        assert_fraction(&progress, 0.5);

        progress.apply_sync(SyncEvent::Uploaded { path: path() });
        assert_fraction(&progress, 0.75);
    }

    #[test]
    fn a_file_that_cannot_be_read_still_completes_the_bar() {
        let progress = after([
            SyncEvent::Found { files: 1 },
            SyncEvent::Hashing { path: path() },
            failed(),
        ]);
        assert_fraction(&progress, 1.0);
        assert_eq!(progress.failures, ["could not read DCIM/a.jpg: bad sector"]);
    }

    #[test]
    fn scan_failures_do_not_move_the_bar() {
        let progress = after([failed(), SyncEvent::Found { files: 1 }]);
        assert_fraction(&progress, 0.0);
        assert_eq!(progress.failures.len(), 1);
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
            ImportEvent::Found { files: 3 },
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
        assert!(progress.fraction() < 1.0);
        progress.apply_import(imported("a.xmp"));
        assert!((progress.fraction() - 1.0).abs() < f64::EPSILON);
    }
}
