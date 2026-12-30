//! Adding up how much an import reads, for showing how far it has got.

use std::time::{Duration, Instant};

use crate::{pace::Pace, transfer::ratio};

/// Reports closer together than this wouldn't be noticed.
const INTERVAL: Duration = Duration::from_millis(100);

/// How far an import has got, by size. Every file counts once for each time it is read from the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reading {
    /// The file it is busy with, if any.
    pub file: Option<FileReading>,
    /// In bytes, as is `total`.
    pub done: u64,
    /// Goes down if a file turns out to need less than expected, such as one that was imported from another card.
    pub total: u64,
    /// The part of `done` that was for copying.
    pub copied: u64,
    /// The size of everything to copy.
    pub to_copy: u64,
}

/// How far a step has got with one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileReading {
    pub step: Step,
    /// In bytes, as is `size`.
    pub done: u64,
    pub size: u64,
}

impl FileReading {
    /// From 0 to 1.
    #[must_use]
    pub fn fraction(self) -> f64 {
        ratio(self.done, self.size)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Reading a file to recognise it.
    Checking,
    /// Reading a file that Immich has already, only to recognise it later.
    Noting,
    /// Reading a file that the user doesn't want to import, only to recognise it later.
    Declining,
    Copying,
    /// Reading a copy back. This isn't part of the total, as the copy is on another disk, which can be far faster.
    CheckingCopy,
}

/// Follows the readings of an import, to tell how fast it goes.
#[derive(Debug, Default)]
pub struct ReadingPace {
    latest: Option<Reading>,
    pace: Pace,
}

impl ReadingPace {
    /// Takes in a reading that came at `now`.
    pub fn apply(&mut self, reading: Reading, now: Instant) {
        if let Some(before) = &self.latest {
            self.pace.resume(now);
            self.pace.add(reading.done.saturating_sub(before.done), now);
        } else {
            self.pace = Pace::start(now);
        }
        // The total leaves this step out, so it would only seem slow.
        let is_checking_copy = |file: FileReading| file.step == Step::CheckingCopy;
        if reading.file.is_some_and(is_checking_copy) {
            self.pace.pause(now);
        }
        self.latest = Some(reading);
    }

    #[must_use]
    pub fn latest(&self) -> Option<Reading> {
        self.latest
    }

    /// Bytes a second of late, if that is known.
    #[must_use]
    pub fn speed(&self, now: Instant) -> Option<u64> {
        self.pace.speed(now)
    }

    /// How long the rest will take, if that is known.
    #[must_use]
    pub fn time_left(&self, now: Instant) -> Option<Duration> {
        let reading = self.latest?;
        self.pace.time_for(reading.total - reading.done, now)
    }
}

#[derive(Debug, Default)]
pub(super) struct Tally {
    /// What the steps that have ended have read.
    done: u64,
    total: u64,
    /// The parts of `done` and `total` that are for copying.
    copied: u64,
    to_copy: u64,
    /// How much of the current file has been read from the source.
    read: u64,
    file: Option<FileReading>,
    reported: Option<Instant>,
}

impl Tally {
    /// Adds something that will have to be checked.
    pub fn expect_check(&mut self, bytes: u64) {
        self.total += bytes;
    }

    /// Adds something that will have to be copied.
    pub fn expect_copy(&mut self, bytes: u64) {
        self.total += bytes;
        self.to_copy += bytes;
    }

    /// Takes off something that doesn't have to be copied after all.
    pub fn forgo_copy(&mut self, bytes: u64) {
        self.total = self.total.saturating_sub(bytes);
        self.to_copy = self.to_copy.saturating_sub(bytes);
    }

    /// Records that a step has read this much of a file with this size.
    pub fn read(&mut self, step: Step, done: u64, size: u64) {
        // The file may have grown since it was found.
        let done = done.min(size);
        if step != Step::CheckingCopy {
            self.read = done;
        }
        self.file = Some(FileReading { step, done, size });
    }

    /// Ends checking a file with this size. Whatever wasn't read of it is taken off the total.
    pub fn end_check(&mut self, size: u64) {
        self.done += self.read;
        self.total = self.total.saturating_sub(size.saturating_sub(self.read));
        self.read = 0;
        self.file = None;
    }

    /// Ends copying a file with this size. Whatever wasn't read of it is taken off the total.
    pub fn end_copy(&mut self, size: u64) {
        self.done += self.read;
        self.copied += self.read;
        self.forgo_copy(size.saturating_sub(self.read));
        self.read = 0;
        self.file = None;
    }

    /// Whether the last report was long enough ago for another.
    pub fn is_due(&self, now: Instant) -> bool {
        self.reported
            .is_none_or(|reported| now.duration_since(reported) >= INTERVAL)
    }

    /// Returns what to report at `now`.
    pub fn report(&mut self, now: Instant) -> Reading {
        self.reported = Some(now);
        let is_copy = self
            .file
            .is_some_and(|file| matches!(file.step, Step::Copying | Step::CheckingCopy));
        let copied = self.copied + if is_copy { self.read } else { 0 };
        Reading {
            file: self.file,
            done: (self.done + self.read).min(self.total),
            total: self.total,
            copied: copied.min(self.to_copy),
            to_copy: self.to_copy,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_a_file_for_each_time_it_is_read() {
        let now = Instant::now();
        let mut tally = Tally::default();
        tally.expect_check(100);
        tally.expect_copy(100);
        tally.read(Step::Checking, 40, 100);
        assert_eq!((tally.report(now).done, tally.report(now).total), (40, 200));
        tally.read(Step::Checking, 100, 100);
        assert_eq!(tally.report(now).copied, 0);
        tally.end_check(100);
        tally.read(Step::Copying, 50, 100);
        let reading = tally.report(now);
        assert_eq!(
            (reading.done, reading.copied, reading.to_copy),
            (150, 50, 100)
        );
        tally.read(Step::Copying, 100, 100);
        // Reading the copy changes only what is said about the file.
        tally.read(Step::CheckingCopy, 10, 100);
        let reading = tally.report(now);
        assert_eq!((reading.done, reading.copied), (200, 100));
        assert_eq!(reading.file.unwrap().done, 10);
    }

    #[test]
    fn checking_a_copy_does_not_count_as_slow() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        let reading = |step, done| Reading {
            file: Some(FileReading {
                step,
                done,
                size: 1000,
            }),
            done,
            total: 2000,
            copied: 0,
            to_copy: 1000,
        };
        let mut pace = ReadingPace::default();
        pace.apply(reading(Step::Checking, 0), start);
        assert_eq!(pace.time_left(after(1)), None);
        pace.apply(reading(Step::Checking, 500), after(5));
        assert_eq!(pace.speed(after(5)), Some(100));
        assert_eq!(pace.time_left(after(5)), Some(Duration::from_secs(15)));

        pace.apply(reading(Step::CheckingCopy, 500), after(5));
        pace.apply(reading(Step::CheckingCopy, 500), after(30));
        assert_eq!(pace.speed(after(40)), Some(100));
        pace.apply(reading(Step::Checking, 500), after(41));
        pace.apply(reading(Step::Checking, 600), after(42));
        assert_eq!(pace.speed(after(42)), Some(100));
    }

    #[test]
    fn takes_off_what_was_not_read() {
        let mut tally = Tally::default();
        tally.expect_check(100);
        tally.expect_copy(200);
        tally.read(Step::Checking, 30, 100);
        tally.end_check(100);
        tally.forgo_copy(100);
        let reading = tally.report(Instant::now());
        assert_eq!((reading.done, reading.total), (30, 130));
        assert_eq!((reading.copied, reading.to_copy), (0, 100));
    }

    #[test]
    fn reports_only_so_often() {
        let start = Instant::now();
        let mut tally = Tally::default();
        assert!(tally.is_due(start));
        tally.report(start);
        assert!(!tally.is_due(start + INTERVAL / 2));
        assert!(tally.is_due(start + INTERVAL));
    }
}
