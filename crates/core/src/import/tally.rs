//! Adding up how much an import reads, for showing how far it has got.

use std::time::{Duration, Instant};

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
}

/// How far a step has got with one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileReading {
    pub step: Step,
    /// In bytes, as is `size`.
    pub done: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Reading a file to recognise it.
    Checking,
    Copying,
    /// Reading a copy back. This isn't part of the total, as the copy is on another disk, which can be far faster.
    CheckingCopy,
}

#[derive(Debug, Default)]
pub(super) struct Tally {
    /// What the steps that have ended have read.
    done: u64,
    total: u64,
    /// How much of the current file has been read from the source.
    read: u64,
    file: Option<FileReading>,
    reported: Option<Instant>,
}

impl Tally {
    /// Adds something that will have to be read.
    pub fn expect(&mut self, bytes: u64) {
        self.total += bytes;
    }

    /// Takes off something expected that doesn't have to be read after all.
    pub fn forgo(&mut self, bytes: u64) {
        self.total = self.total.saturating_sub(bytes);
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

    /// Ends reading a file with this size. Whatever wasn't read of it is taken off the total.
    pub fn end_file(&mut self, size: u64) {
        self.done += self.read;
        self.forgo(size.saturating_sub(self.read));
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
        Reading {
            file: self.file,
            done: (self.done + self.read).min(self.total),
            total: self.total,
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
        tally.expect(200);
        tally.read(Step::Checking, 40, 100);
        assert_eq!((tally.report(now).done, tally.report(now).total), (40, 200));
        tally.read(Step::Checking, 100, 100);
        tally.end_file(100);
        tally.read(Step::Copying, 50, 100);
        assert_eq!(tally.report(now).done, 150);
        tally.read(Step::Copying, 100, 100);
        // Reading the copy changes only what is said about the file.
        tally.read(Step::CheckingCopy, 10, 100);
        let reading = tally.report(now);
        assert_eq!(reading.done, 200);
        assert_eq!(reading.file.unwrap().done, 10);
    }

    #[test]
    fn takes_off_what_was_not_read() {
        let mut tally = Tally::default();
        tally.expect(300);
        tally.read(Step::Checking, 30, 100);
        tally.end_file(100);
        tally.forgo(100);
        let reading = tally.report(Instant::now());
        assert_eq!((reading.done, reading.total), (30, 130));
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
