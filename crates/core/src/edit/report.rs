//! Saying how far a change to metadata has got.

use std::time::{Duration, Instant};

use tokio::sync::mpsc::Sender;

use super::EditEvent;

/// Reports closer together than this wouldn't be noticed.
const INTERVAL: Duration = Duration::from_millis(100);

/// What is being done to a file, and how far that is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Working {
    pub step: Step,
    /// How much of the file the step has dealt with, in bytes. `None` if that can't be told.
    pub done: Option<u64>,
    /// The size of the file.
    pub size: u64,
    /// How much of `total` is behind it, going by how long each step takes. Files that failed count too.
    pub finished: u64,
    /// The size of all files to change.
    pub total: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Reading the file, to be sure that it is the expected one.
    Checking,
    /// Making a changed copy.
    Writing,
    /// Looking for differences between the file and the copy that shouldn't be there.
    Comparing,
    /// Reading the copy, to recognise it later.
    CheckingCopy,
}

/// Sends how far it is with the current file.
#[derive(Debug, Clone)]
pub(super) struct Reporter {
    events: Sender<EditEvent>,
    size: u64,
    /// The size of the files before this one.
    before: u64,
    total: u64,
}

impl Reporter {
    pub fn new(events: Sender<EditEvent>, total: u64) -> Self {
        Self {
            events,
            size: 0,
            before: 0,
            total,
        }
    }

    /// Goes on to the next file.
    pub fn start_file(&mut self, size: u64) {
        self.before += self.size;
        self.size = size;
    }

    pub fn report(&self, step: Step, done: Option<u64>) {
        // A changed copy can be a little larger than the file.
        let done = done.map(|done| done.min(self.size));
        // For a large video, comparing takes about three times as long as writing the copy, or as reading it.
        let fifth = self.size / 5;
        let finished = match step {
            Step::Checking => 0,
            Step::Writing => done.unwrap_or(0) / 5,
            Step::Comparing => fifth,
            Step::CheckingCopy => 4 * fifth + done.unwrap_or(0) / 5,
        };
        // Doesn't wait if the receiver is behind, as another report follows soon.
        let _ = self.events.try_send(EditEvent::Working(Working {
            step,
            done,
            size: self.size,
            finished: self.before + finished,
            total: self.total,
        }));
    }

    /// Returns a function that reports how much of the file has been read, but not each time it is called.
    pub fn reading(self, step: Step) -> impl FnMut(u64) {
        self.report(step, Some(0));
        let mut reported = Instant::now();
        move |done| {
            if reported.elapsed() >= INTERVAL {
                self.report(step, Some(done));
                reported = Instant::now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;

    use super::*;

    #[test]
    fn weighs_each_step_by_how_long_it_takes() {
        let (sender, mut receiver) = mpsc::channel(10);
        let mut reporter = Reporter::new(sender, 300);
        let mut finished = |reporter: &Reporter, step, done| {
            reporter.report(step, done);
            match receiver.try_recv() {
                Ok(EditEvent::Working(working)) => working.finished,
                other => panic!("{other:?}"),
            }
        };
        reporter.start_file(100);
        assert_eq!(finished(&reporter, Step::Checking, Some(50)), 0);
        assert_eq!(finished(&reporter, Step::Writing, Some(50)), 10);
        assert_eq!(finished(&reporter, Step::Writing, Some(104)), 20);
        assert_eq!(finished(&reporter, Step::Comparing, None), 20);
        assert_eq!(finished(&reporter, Step::CheckingCopy, Some(50)), 90);
        reporter.start_file(200);
        assert_eq!(finished(&reporter, Step::Checking, Some(0)), 100);
        assert_eq!(finished(&reporter, Step::CheckingCopy, Some(200)), 300);
    }

    #[test]
    fn does_not_wait_for_a_receiver_that_is_behind() {
        let (sender, _receiver) = mpsc::channel(1);
        let reporter = Reporter::new(sender, 0);
        for _ in 0..3 {
            reporter.report(Step::Comparing, None);
        }
    }
}
