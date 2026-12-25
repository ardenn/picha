//! What the window shows about a sync.

use picha_core::sync::{SkipReason, SyncEvent};

/// How far a sync has got, built up from its events.
#[derive(Debug, Default)]
pub struct Progress {
    files: usize,
    hashed: usize,
    finished: usize,
    pub status: String,
    /// One line for each file that failed.
    pub failures: Vec<String>,
}

impl Progress {
    pub fn apply(&mut self, event: SyncEvent) {
        match event {
            SyncEvent::Found { files } => {
                self.files = files;
                self.status = format!("Found {files} files");
            }
            SyncEvent::Hashing { .. } => {
                self.hashed += 1;
                self.status = format!("Checking {} of {}", self.hashed, self.files);
            }
            SyncEvent::Uploading { path } => {
                let name = path.file_name().unwrap_or(path.as_os_str());
                self.status = format!("Uploading {}", name.display());
            }
            SyncEvent::Uploaded { .. }
            | SyncEvent::Skipped {
                reason: SkipReason::AlreadyInImmich,
                ..
            } => self.finished += 1,
            SyncEvent::Failed { error } => {
                // Before any file is found, failures come from the scan and aren't part of the total.
                if self.files > 0 {
                    self.finished += 1;
                }
                self.failures
                    .push(format!("{:#}", anyhow::Error::from(error)));
            }
            SyncEvent::Skipped {
                reason: SkipReason::Sidecar,
                ..
            } => {}
        }
    }

    /// From 0 to 1. Checking a file and dealing with it afterwards each count as half.
    pub fn fraction(&self) -> f64 {
        if self.files == 0 {
            return 0.0;
        }
        #[expect(clippy::cast_precision_loss, reason = "a rough value is enough")]
        let fraction = (self.hashed + self.finished) as f64 / (self.files * 2) as f64;
        fraction
    }
}

#[cfg(test)]
mod tests {
    use std::{io, path::PathBuf};

    use picha_core::sync::FileError;

    use super::*;

    fn after(events: impl IntoIterator<Item = SyncEvent>) -> Progress {
        let mut progress = Progress::default();
        for event in events {
            progress.apply(event);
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

        progress.apply(SyncEvent::Hashing { path: path() });
        progress.apply(SyncEvent::Uploading { path: path() });
        assert_eq!(progress.status, "Uploading a.jpg");
        assert_fraction(&progress, 0.5);

        progress.apply(SyncEvent::Uploaded { path: path() });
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
}
