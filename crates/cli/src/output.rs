//! What commands that go through many files print: a progress line, failures and a summary. The files themselves are
//! only listed in verbose mode.

use std::{
    fmt::Arguments,
    io::{self, ErrorKind, IsTerminal, Stderr, Stdout, Write},
    time::Duration,
};

use anyhow::Context;

/// Returns to the start of the line and erases it.
const CLEAR: &str = "\r\x1b[K";

/// The progress line and failures go to stderr, so that they still show when the rest goes to a file or another
/// program.
///
/// Unlike `println!`, this doesn't panic if stdout can't be written to. The first error is kept for `finish`.
pub struct Output<O: Write, E: Write> {
    stdout: O,
    stderr: E,
    is_verbose: bool,
    /// Whether there is a terminal to show progress on.
    can_show_progress: bool,
    is_progress_shown: bool,
    files: usize,
    finished: usize,
    error: Option<io::Error>,
}

impl Output<Stdout, Stderr> {
    pub fn new(is_verbose: bool) -> Self {
        let stderr = io::stderr();
        let can_show_progress = stderr.is_terminal();
        Self::to(io::stdout(), stderr, is_verbose, can_show_progress)
    }
}

impl<O: Write, E: Write> Output<O, E> {
    fn to(stdout: O, stderr: E, is_verbose: bool, can_show_progress: bool) -> Self {
        Self {
            stdout,
            stderr,
            is_verbose,
            can_show_progress,
            is_progress_shown: false,
            files: 0,
            finished: 0,
            error: None,
        }
    }

    pub fn line(&mut self, text: Arguments) {
        self.clear_progress();
        if self.error.is_none() {
            self.error = writeln!(self.stdout, "{text}").err();
        }
    }

    /// Prints a line about a single file, in verbose mode only.
    pub fn detail(&mut self, text: Arguments) {
        if self.is_verbose {
            self.line(text);
        }
    }

    pub fn failure(&mut self, error: impl Into<anyhow::Error>) {
        self.clear_progress();
        // `{:#}` includes the underlying causes. If this can't be written, there is nowhere left to say so.
        let _ = writeln!(self.stderr, "Failed: {:#}", error.into());
    }

    /// Sets the number of files to go through, and starts counting.
    pub fn found(&mut self, files: usize) {
        self.line(format_args!("Checking {files} files"));
        self.files = files;
        self.finished = 0;
    }

    /// Counts from the start again, with only the files that are left.
    pub fn left(&mut self, files: usize) {
        self.files = files;
        self.finished = 0;
    }

    pub fn file_finished(&mut self) {
        self.finished += 1;
    }

    /// Shows what is happening to the next unfinished file, such as `Checking 3 of 10`.
    pub fn progress(&mut self, action: &str) {
        self.progress_at(action, self.finished + 1);
    }

    pub fn progress_at(&mut self, action: &str, number: usize) {
        let files = self.files;
        self.show_progress(format_args!("{action} {number} of {files}"));
    }

    /// Like [`Self::progress`], followed by a note, such as `Uploading 3 of 10 · 25%`.
    pub fn progress_with(&mut self, action: &str, note: &str) {
        let (number, files) = (self.finished + 1, self.files);
        self.show_progress(format_args!("{action} {number} of {files} · {note}"));
    }

    fn show_progress(&mut self, text: Arguments) {
        if self.can_show_progress {
            let _ = write!(self.stderr, "{CLEAR}{text}");
            let _ = self.stderr.flush();
            self.is_progress_shown = true;
        }
    }

    fn clear_progress(&mut self) {
        if self.is_progress_shown {
            let _ = write!(self.stderr, "{CLEAR}");
            let _ = self.stderr.flush();
            self.is_progress_shown = false;
        }
    }

    /// Whether what is printed no longer gets anywhere.
    pub fn is_broken(&self) -> bool {
        self.error.is_some()
    }

    /// Returns an error if some lines couldn't be written, unless that was because nobody was reading them any more, as
    /// with `| head`.
    pub fn finish(mut self) -> anyhow::Result<()> {
        match self.error.take() {
            Some(error) if error.kind() != ErrorKind::BrokenPipe => {
                Err(error).context("could not write the output")
            }
            _ => Ok(()),
        }
    }
}

/// How much is done, how fast that goes in bytes a second and how long the rest will take, each if it is known. Such as
/// `45%, 104 MB/s, 3 min left`.
pub fn note(percent: u64, speed: Option<u64>, time_left: Option<Duration>) -> String {
    let speed = speed.map(|speed| format!("{} MB/s", speed.div_ceil(1_000_000)));
    let time_left = time_left.map(|left| match left.as_secs() {
        0..60 => "less than a minute left".to_owned(),
        seconds => format!("{} min left", seconds.div_ceil(60)),
    });
    let parts = [Some(format!("{percent}%")), speed, time_left];
    parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
}

/// Clears the progress line however the command ends, or its error would be printed on the same line.
impl<O: Write, E: Write> Drop for Output<O, E> {
    fn drop(&mut self) {
        self.clear_progress();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Goes through two files, one of which fails, and returns what went to stdout and stderr.
    fn printed(is_verbose: bool, can_show_progress: bool) -> (String, String) {
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let mut output = Output::to(&mut stdout, &mut stderr, is_verbose, can_show_progress);
        output.found(2);
        output.progress("Checking");
        output.detail(format_args!("Imported a.jpg"));
        output.file_finished();
        output.progress("Checking");
        output.failure(io::Error::other("bad sector"));
        output.file_finished();
        output.line(format_args!("Done"));
        output.finish().unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (text(stdout), text(stderr))
    }

    #[test]
    fn lists_files_only_when_verbose() {
        assert_eq!(printed(false, false).0, "Checking 2 files\nDone\n");
        assert_eq!(
            printed(true, false).0,
            "Checking 2 files\nImported a.jpg\nDone\n"
        );
    }

    #[test]
    fn shows_progress_only_on_a_terminal() {
        assert_eq!(printed(false, false).1, "Failed: bad sector\n");
        assert_eq!(
            printed(false, true).1,
            format!("{CLEAR}Checking 1 of 2{CLEAR}Checking 2 of 2{CLEAR}Failed: bad sector\n")
        );
    }

    #[test]
    fn notes_only_what_is_known() {
        assert_eq!(note(4, None, None), "4%");
        let minutes = Some(Duration::from_secs(130));
        assert_eq!(note(45, None, minutes), "45%, 3 min left");
        assert_eq!(
            note(99, Some(103_200_000), Some(Duration::from_secs(5))),
            "99%, 104 MB/s, less than a minute left"
        );
    }

    #[test]
    fn stopping_early_clears_the_progress() {
        let mut stderr = Vec::new();
        let mut output = Output::to(Vec::new(), &mut stderr, false, true);
        output.found(2);
        output.progress("Checking");
        drop(output);
        let expected = format!("{CLEAR}Checking 1 of 2{CLEAR}");
        assert_eq!(String::from_utf8(stderr).unwrap(), expected);
    }

    #[test]
    fn only_a_reader_that_left_is_not_an_error() {
        struct Broken(ErrorKind);
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(self.0.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let finish = |kind| {
            let mut output = Output::to(Broken(kind), Vec::new(), false, false);
            output.line(format_args!("Done"));
            assert!(output.is_broken());
            output.finish()
        };
        finish(ErrorKind::BrokenPipe).unwrap();
        finish(ErrorKind::StorageFull).unwrap_err();
    }
}
