//! How far the uploads of a sync have got, and how long the rest will take.

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::sync::SyncEvent;

/// How far back the speed looks. Long enough to even out the gaps between small files.
const WINDOW: Duration = Duration::from_secs(15);
/// The speed isn't known until it has been measured for this long.
const SHORTEST: Duration = Duration::from_secs(2);

/// Adds up the events of a sync, from [`SyncEvent::Checked`] on.
#[derive(Debug, Default)]
pub struct Transfer {
    total: u64,
    /// The size of the files that have been dealt with, however they ended.
    finished: u64,
    active: Vec<ActiveUpload>,
    /// Everything that was sent, including attempts that failed.
    sent: u64,
    /// What `sent` was at some earlier moments, oldest first.
    samples: VecDeque<(Instant, u64)>,
}

/// A file that is being uploaded, or that waits for another attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveUpload {
    pub path: PathBuf,
    /// In bytes, as is `sent`.
    pub size: u64,
    pub sent: u64,
}

impl ActiveUpload {
    /// From 0 to 1.
    #[must_use]
    pub fn fraction(&self) -> f64 {
        ratio(self.sent, self.size)
    }
}

impl Transfer {
    /// Takes in an event that happened at `now`.
    pub fn apply(&mut self, event: &SyncEvent, now: Instant) {
        match event {
            SyncEvent::Checked { bytes, .. } => {
                *self = Self {
                    total: *bytes,
                    ..Self::default()
                };
                self.samples.push_back((now, 0));
            }
            SyncEvent::Uploading { path, size } => {
                if let Some(upload) = self.find(path) {
                    upload.sent = 0;
                } else {
                    self.active.push(ActiveUpload {
                        path: path.clone(),
                        size: *size,
                        sent: 0,
                    });
                }
            }
            SyncEvent::Sending { path, sent } => {
                if let Some(upload) = self.find(path) {
                    let more = sent.saturating_sub(upload.sent);
                    upload.sent = *sent;
                    self.sent += more;
                    self.add_sample(now);
                }
            }
            SyncEvent::Uploaded { path } | SyncEvent::Skipped { path, .. } => self.finish(path),
            SyncEvent::Failed { error } => {
                if let Some(path) = error.path() {
                    self.finish(path);
                }
            }
            SyncEvent::Interrupted { path } => self.active.retain(|upload| upload.path != *path),
            // It was part of `finished`.
            SyncEvent::Requeued { size, .. } => {
                self.finished = self.finished.saturating_sub(*size);
            }
            SyncEvent::Found { .. } | SyncEvent::Hashing { .. } | SyncEvent::Retrying { .. } => {}
        }
    }

    /// Forgets the speed. To be called when a pause ends, as the pause would count as slow.
    pub fn restart_clock(&mut self, now: Instant) {
        self.samples.clear();
        self.samples.push_back((now, self.sent));
    }

    fn find(&mut self, path: &Path) -> Option<&mut ActiveUpload> {
        self.active.iter_mut().find(|upload| upload.path == path)
    }

    /// Files that never started aren't part of the total, and change nothing.
    fn finish(&mut self, path: &Path) {
        if let Some(index) = self.active.iter().position(|upload| upload.path == path) {
            self.finished += self.active.remove(index).size;
        }
    }

    fn add_sample(&mut self, now: Instant) {
        self.samples.push_back((now, self.sent));
        // The first one is kept until the second is old enough to take its place.
        while self
            .samples
            .get(1)
            .is_some_and(|(at, _)| now.duration_since(*at) >= WINDOW)
        {
            self.samples.pop_front();
        }
    }

    /// The files in progress, in the order they were started.
    #[must_use]
    pub fn active(&self) -> &[ActiveUpload] {
        &self.active
    }

    /// The size of everything to upload, in bytes.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.total
    }

    /// How much of `total` needs nothing more, in bytes.
    #[must_use]
    pub fn done(&self) -> u64 {
        let active: u64 = self
            .active
            .iter()
            .map(|upload| upload.sent.min(upload.size))
            .sum();
        (self.finished + active).min(self.total)
    }

    /// From 0 to 1.
    #[must_use]
    pub fn fraction(&self) -> f64 {
        ratio(self.done(), self.total)
    }

    /// Bytes a second of late, or `None` if that isn't known yet or nothing moves.
    #[must_use]
    pub fn speed(&self, now: Instant) -> Option<u64> {
        let (since, before) = self.samples.front()?;
        let elapsed = now.duration_since(*since);
        if elapsed < SHORTEST {
            return None;
        }
        let millis = u64::try_from(elapsed.as_millis()).ok()?;
        let speed = (self.sent - before).saturating_mul(1000) / millis;
        (speed > 0).then_some(speed)
    }

    /// How long the rest will take at the current speed, if that is known.
    #[must_use]
    pub fn time_left(&self, now: Instant) -> Option<Duration> {
        let speed = self.speed(now)?;
        Some(Duration::from_secs(
            (self.total - self.done()).div_ceil(speed),
        ))
    }

    /// How long the files in progress will take at the current speed, if that is known.
    #[must_use]
    pub fn active_time_left(&self, now: Instant) -> Option<Duration> {
        let speed = self.speed(now)?;
        let left: u64 = self
            .active
            .iter()
            .map(|upload| upload.size.saturating_sub(upload.sent))
            .sum();
        Some(Duration::from_secs(left.div_ceil(speed)))
    }
}

/// How much of `total` is done, from 0 to 1. Nothing to do counts as done.
fn ratio(done: u64, total: u64) -> f64 {
    if total == 0 {
        return 1.0;
    }
    #[expect(clippy::cast_precision_loss, reason = "a rough value is enough")]
    let ratio = done as f64 / total as f64;
    ratio.min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked(bytes: u64) -> SyncEvent {
        let to_upload = 2;
        SyncEvent::Checked { to_upload, bytes }
    }

    fn uploading(path: &str, size: u64) -> SyncEvent {
        let path = path.into();
        SyncEvent::Uploading { path, size }
    }

    fn sending(path: &str, sent: u64) -> SyncEvent {
        let path = path.into();
        SyncEvent::Sending { path, sent }
    }

    fn uploaded(path: &str) -> SyncEvent {
        SyncEvent::Uploaded { path: path.into() }
    }

    #[test]
    fn adds_up_files_that_overlap() {
        let now = Instant::now();
        let mut transfer = Transfer::default();
        for event in [
            checked(400),
            uploading("a", 100),
            uploading("b", 300),
            sending("a", 50),
            sending("b", 150),
        ] {
            transfer.apply(&event, now);
        }
        assert_eq!(transfer.done(), 200);
        assert!((transfer.active()[0].fraction() - 0.5).abs() < f64::EPSILON);

        // The server may already have it, and then doesn't wait for the rest.
        transfer.apply(&uploaded("a"), now);
        assert_eq!((transfer.done(), transfer.active().len()), (250, 1));
        assert!((transfer.fraction() - 0.625).abs() < f64::EPSILON);
    }

    #[test]
    fn a_new_attempt_starts_from_nothing() {
        let now = Instant::now();
        let mut transfer = Transfer::default();
        for event in [checked(100), uploading("a", 100), sending("a", 80)] {
            transfer.apply(&event, now);
        }
        transfer.apply(&uploading("a", 100), now);
        assert_eq!((transfer.done(), transfer.active().len()), (0, 1));
    }

    #[test]
    fn measures_the_speed_of_late() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut transfer = Transfer::default();
        transfer.apply(&checked(10_000), start);
        transfer.apply(&uploading("a", 10_000), start);
        transfer.apply(&sending("a", 100), after(1));
        assert_eq!(transfer.speed(after(1)), None);

        for second in 2..=10 {
            transfer.apply(&sending("a", second * 100), after(second));
        }
        assert_eq!(transfer.speed(after(10)), Some(100));
        assert_eq!(transfer.time_left(after(10)), Some(Duration::from_secs(90)));

        // Faster from here on, which is all that counts after a while.
        for second in 11..=30 {
            transfer.apply(&sending("a", 1000 + (second - 10) * 300), after(second));
        }
        assert_eq!(transfer.speed(after(30)), Some(300));
    }

    #[test]
    fn a_file_that_is_tried_once_more_is_not_done() {
        let now = Instant::now();
        let mut transfer = Transfer::default();
        for event in [checked(100), uploading("a", 60)] {
            transfer.apply(&event, now);
        }
        transfer.finish(Path::new("a"));
        assert_eq!(transfer.done(), 60);
        let path = "a".into();
        transfer.apply(&SyncEvent::Requeued { path, size: 60 }, now);
        assert_eq!(transfer.done(), 0);
    }

    #[test]
    fn a_file_that_was_cut_off_is_not_done() {
        let start = Instant::now();
        let later = start + Duration::from_secs(4);
        let mut transfer = Transfer::default();
        for event in [checked(1000), uploading("a", 600), uploading("b", 400)] {
            transfer.apply(&event, start);
        }
        transfer.apply(&sending("a", 400), later);
        // At 100 bytes a second.
        assert_eq!(
            transfer.active_time_left(later),
            Some(Duration::from_secs(6))
        );
        let path = "a".into();
        transfer.apply(&SyncEvent::Interrupted { path }, later);
        assert_eq!((transfer.done(), transfer.active().len()), (0, 1));
    }

    #[test]
    fn a_pause_does_not_count_as_slow() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let mut transfer = Transfer::default();
        transfer.apply(&checked(10_000), start);
        transfer.apply(&uploading("a", 10_000), start);
        transfer.restart_clock(after(10));
        assert_eq!(transfer.speed(after(11)), None);
        transfer.apply(&sending("a", 500), after(15));
        assert_eq!(transfer.speed(after(15)), Some(100));
    }

    #[test]
    fn has_no_speed_while_nothing_moves() {
        let start = Instant::now();
        let mut transfer = Transfer::default();
        transfer.apply(&checked(100), start);
        let later = start + Duration::from_secs(5);
        assert_eq!(transfer.speed(later), None);
        assert_eq!(transfer.time_left(later), None);
    }

    #[test]
    fn having_nothing_to_upload_is_done() {
        let mut transfer = Transfer::default();
        transfer.apply(&checked(0), Instant::now());
        assert!((transfer.fraction() - 1.0).abs() < f64::EPSILON);
    }
}
