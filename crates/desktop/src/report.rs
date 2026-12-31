//! What a job did with its files, as recorded in the history: a line with numbers, and a list of what was left alone.

use std::time::Duration;

use adw::{glib::format_size, prelude::*};
use picha_core::database::{Database, DatabaseError, FileResult, Job, JobFile, JobKind, LeftOut};
use relm4::{adw, gtk};

use crate::progress::capitalised;

/// Every row is a set of widgets that stays in memory, and a job can leave out thousands of files.
const MAX_FILES: usize = 100;

#[derive(Debug)]
pub struct Report {
    pub job: Job,
    /// The files that were imported, uploaded or changed.
    done: Vec<JobFile>,
    /// The files that failed, with the errors.
    failed: Vec<(JobFile, String)>,
    /// The files that were left out, by reason, in the order the reasons first came up.
    left_out: Vec<(LeftOut, Vec<JobFile>)>,
}

impl Report {
    /// Reads a job from the database. Returns `None` if it isn't there.
    pub fn load(job: i64) -> Result<Option<Self>, DatabaseError> {
        let database = Database::open_default()?;
        let Some(job) = database.job(job)? else {
            return Ok(None);
        };
        let files = database.job_files(job.id)?;
        Ok(Some(Self::new(job, files)))
    }

    fn new(job: Job, files: Vec<JobFile>) -> Self {
        let mut left_out: Vec<(LeftOut, Vec<JobFile>)> = Vec::new();
        let (mut done, mut failed) = (Vec::new(), Vec::new());
        for file in files {
            let reason = match &file.result {
                FileResult::LeftOut(reason) => *reason,
                FileResult::Done => {
                    done.push(file);
                    continue;
                }
                FileResult::Failed(error) => {
                    let error = capitalised(error);
                    failed.push((file, error));
                    continue;
                }
            };
            match left_out.iter_mut().find(|(other, _)| *other == reason) {
                Some((_, files)) => files.push(file),
                None => left_out.push((reason, vec![file])),
            }
        }
        Self {
            job,
            done,
            failed,
            left_out,
        }
    }

    /// How much was moved, how long that took and how fast it went, such as `7.3 GB · took 6 min 32 s · 18.6 MB/s`.
    pub fn numbers(&self) -> String {
        let bytes = self.job.bytes;
        let size = (bytes > 0).then(|| format_size(bytes).to_string());
        let duration = self.job.duration;
        let time = duration.map(|duration| format!("took {}", took(duration)));
        // The others also read files that they don't count, or several times, so their speed would say little.
        let is_upload = self.job.kind == JobKind::Upload;
        let speed = duration
            .and_then(|duration| bytes.checked_div(duration.as_secs()))
            .filter(|speed| is_upload && *speed > 0)
            .map(|speed| format!("{}/s on average", format_size(speed)));
        let parts = [size, time, speed];
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }

    /// Makes a dialog with all there is to know about the job. `result` says what came of it, and `time` when it was.
    pub fn dialog(&self, title: &str, result: &str, time: &str) -> adw::Dialog {
        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(24)
            .width_request(500)
            .margin_start(20)
            .margin_end(20)
            .margin_bottom(20)
            .build();
        content.append(&self.summary(result, time));

        let error_row = |title: &str, error: &str| -> adw::PreferencesRow {
            let row = adw::ActionRow::builder()
                .use_markup(false)
                .title(title)
                .subtitle(error)
                .subtitle_selectable(true)
                .build();
            row.upcast()
        };
        let mut failed = Vec::new();
        if let Some(error) = &self.job.error {
            failed.push(error_row("Stopped Early", &capitalised(error)));
        }
        for (file, error) in self.failed.iter().take(MAX_FILES) {
            failed.push(error_row(&path(file), error));
        }
        failed.extend(more(self.failed.len()).map(Cast::upcast));
        let mut done: Vec<adw::PreferencesRow> = Vec::new();
        if !self.done.is_empty() {
            let title = match self.job.kind {
                JobKind::Import => "Imported",
                JobKind::Upload => "Uploaded",
                JobKind::Edit => "Changed",
                JobKind::Make => "Made",
            };
            done.push(expander(title, "", &self.done).upcast());
        }
        for (title, rows) in [
            ("Failed", failed),
            ("Done", done),
            ("Left Alone", self.rows()),
        ] {
            if !rows.is_empty() {
                // A titled list of rows, drawn as one rounded box.
                let group = adw::PreferencesGroup::builder().title(title).build();
                for row in rows {
                    group.add(&row);
                }
                content.append(&group);
            }
        }

        // Adds scroll bars when its content is too big. The dialog is as high as its content, if there is room.
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&content)
            .build();
        // Keeps the header bar at the top. That has the title of the dialog, and a button that closes it.
        let view = adw::ToolbarView::builder().content(&scrolled).build();
        view.add_top_bar(&adw::HeaderBar::new());
        // Shown inside the window, over the rest of it.
        adw::Dialog::builder()
            .title(title)
            .follows_content_size(true)
            .child(&view)
            .build()
    }

    /// Makes the card at the top of the dialog.
    fn summary(&self, result: &str, time: &str) -> gtk::Box {
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .css_classes(["card"])
            .build();
        let lines = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(18)
            .margin_bottom(18)
            .margin_start(18)
            .margin_end(18)
            .build();
        card.append(&lines);
        let mut texts = vec![(result, "title-2"), (time, "dim-label")];
        let numbers = self.numbers();
        if !numbers.is_empty() {
            texts.push((&numbers, "dim-label"));
        }
        for (text, class) in texts {
            let label = gtk::Label::builder()
                .label(text)
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .css_classes([class, "numeric"])
                .build();
            lines.append(&label);
        }
        card
    }

    /// Makes a row for each reason why files were left alone, with how many there were.
    pub fn rows(&self) -> Vec<adw::PreferencesRow> {
        let mut rows = Vec::new();
        for (reason, files) in &self.left_out {
            let (title, subtitle) = words(*reason);
            rows.push(expander(title, subtitle, files).upcast());
        }
        let known = match self.job.kind {
            JobKind::Import => "Dealt With Before",
            JobKind::Upload => "Already in Immich",
            JobKind::Edit => "Changed Before",
            JobKind::Make => "Made Before",
        };
        for (title, count) in [
            (known, self.job.known),
            ("Not Reached", self.job.not_reached),
        ] {
            if count > 0 {
                // A list row with a title and subtitle, and room for widgets at either end.
                let row = adw::ActionRow::builder().title(title).build();
                row.add_suffix(&count_label(count));
                rows.push(row.upcast());
            }
        }
        rows
    }
}

/// The path of a file as it is shown.
fn path(file: &JobFile) -> String {
    let path = file.path.as_deref();
    path.map_or_else(
        || "Unknown file".to_owned(),
        |path| path.to_string_lossy().into_owned(),
    )
}

/// What a reason is called, and what it means.
fn words(reason: LeftOut) -> (&'static str, &'static str) {
    match reason {
        LeftOut::InImmich => (
            "Already in Immich",
            "Not copied, as Immich has a version of them",
        ),
        LeftOut::Declined => ("Not Imported", "You chose to leave them where they are"),
        LeftOut::Duplicate => ("Duplicates", "The same as another file in this import"),
        LeftOut::SidecarAlone => (
            "Sidecars on Their Own",
            "Their photo or video wasn't imported this time",
        ),
        LeftOut::Sidecar => (
            "Sidecars",
            "Immich doesn't accept them as files of their own",
        ),
        LeftOut::NoLocation => ("No Location", "Held back until they have one"),
        LeftOut::Deleted => (
            "Deleted from Immich",
            "Only uploaded again if you choose them",
        ),
        LeftOut::Changed => (
            "Changed After Upload",
            "Immich would keep both versions, so they weren't uploaded again",
        ),
        LeftOut::ByUser => ("Left Out by You", "Only uploaded if you choose them"),
        LeftOut::Made => ("Made by Picha", "Only uploaded once you include them"),
        LeftOut::PassedOver => (
            "Passed Over",
            "You had left them out of Immich before importing them",
        ),
    }
}

/// A row that opens to show these files.
fn expander(title: &str, subtitle: &str, files: &[JobFile]) -> adw::ExpanderRow {
    // A list row that shows more rows below it when it is clicked.
    let row = adw::ExpanderRow::builder()
        .title(title)
        .subtitle(subtitle)
        .build();
    row.add_suffix(&count_label(files.len() as u64));
    for file in files.iter().take(MAX_FILES) {
        // Otherwise an `&` in a name would be read as markup.
        let file_row = adw::ActionRow::builder()
            .use_markup(false)
            .title(path(file))
            .build();
        if let Some(size) = file.size {
            let label = gtk::Label::new(Some(&format_size(size)));
            label.set_css_classes(&["caption", "dim-label", "numeric"]);
            file_row.add_suffix(&label);
        }
        row.add_row(&file_row);
    }
    if let Some(more) = more(files.len()) {
        row.add_row(&more);
    }
    row
}

/// A row that says how many of this many files aren't shown, if any.
fn more(files: usize) -> Option<adw::ActionRow> {
    let hidden = files.checked_sub(MAX_FILES).filter(|count| *count > 0)?;
    let row = adw::ActionRow::builder().title(format!("And {hidden} more"));
    Some(row.css_classes(["dim-label"]).build())
}

fn count_label(count: u64) -> gtk::Label {
    let label = gtk::Label::new(Some(&count.to_string()));
    label.set_css_classes(&["dim-label", "numeric"]);
    label
}

/// Says how long something took, such as `6 min 32 s`.
pub fn took(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
    match (hours, minutes, seconds % 60) {
        (0, 0, 0) => "less than a second".to_owned(),
        (0, 0, seconds) => format!("{seconds} s"),
        (0, minutes, 0) => format!("{minutes} min"),
        (0, minutes, seconds) => format!("{minutes} min {seconds} s"),
        (hours, 0, _) => format!("{hours} h"),
        (hours, minutes, _) => format!("{hours} h {minutes} min"),
    }
}

#[cfg(test)]
mod tests {
    use picha_core::database::JobOutcome;

    use super::*;

    fn job(kind: JobKind) -> Job {
        Job {
            id: 1,
            kind,
            name: "X-T3".to_owned(),
            folder: None,
            started: "2026-12-30T10:00:00Z".parse().unwrap(),
            duration: Some(Duration::from_secs(392)),
            outcome: Some(JobOutcome::Completed),
            error: None,
            done: 517,
            bytes: 7_300_000_000,
            left_out: 0,
            declined: 0,
            failed: 0,
            known: 0,
            not_reached: 0,
            edit_batch: None,
        }
    }

    #[test]
    fn says_how_much_was_moved_and_how_fast() {
        // GLib puts a no-break space before the unit.
        let numbers = |job| {
            Report::new(job, Vec::new())
                .numbers()
                .replace('\u{a0}', " ")
        };
        assert_eq!(
            numbers(job(JobKind::Upload)),
            "7.3 GB · took 6 min 32 s · 18.6 MB/s on average"
        );
        for kind in [JobKind::Import, JobKind::Edit, JobKind::Make] {
            assert_eq!(numbers(job(kind)), "7.3 GB · took 6 min 32 s");
        }
        let quick = Job {
            duration: Some(Duration::ZERO),
            bytes: 0,
            ..job(JobKind::Import)
        };
        assert_eq!(numbers(quick), "took less than a second");
    }

    #[test]
    fn says_how_long_it_took() {
        for (seconds, expected) in [
            (38, "38 s"),
            (120, "2 min"),
            (3600, "1 h"),
            (7500, "2 h 5 min"),
        ] {
            assert_eq!(took(Duration::from_secs(seconds)), expected);
        }
    }

    #[test]
    fn groups_the_files_by_reason() {
        let file = |reason| JobFile {
            path: Some("a.jpg".into()),
            checksum: None,
            size: None,
            result: reason,
        };
        let files = vec![
            file(FileResult::LeftOut(LeftOut::InImmich)),
            file(FileResult::Done),
            file(FileResult::LeftOut(LeftOut::Duplicate)),
            file(FileResult::LeftOut(LeftOut::InImmich)),
        ];
        let report = Report::new(job(JobKind::Import), files);
        let counts: Vec<_> = report
            .left_out
            .iter()
            .map(|(reason, files)| (*reason, files.len()))
            .collect();
        assert_eq!(counts, [(LeftOut::InImmich, 2), (LeftOut::Duplicate, 1)]);
    }
}
