//! The jobs of one day in the history.

use adw::prelude::*;
use jiff::{ZonedDateTime, civil::Date, tz::TimeZone};
use picha_core::database::{EditState, Job, JobKind, JobOutcome};
use relm4::{
    FactorySender, adw, gtk,
    prelude::{DynamicIndex, FactoryComponent},
};

use crate::{job_row, library, report::took};

/// A job as it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub job: Job,
    pub title: String,
    /// Whether it can be undone, for a change to metadata that changed something.
    pub edit: Option<EditState>,
}

impl Entry {
    /// `server` is the name of the server, for an upload.
    pub fn new(job: Job, server: Option<&str>, edit: Option<EditState>) -> Self {
        let name = server.unwrap_or(&job.name).to_owned();
        let title = match job.kind {
            JobKind::Import if is_decline(&job) => job_row::Kind::Decline(name),
            JobKind::Import => job_row::Kind::Import(name),
            JobKind::Upload => job_row::Kind::Sync(name),
            JobKind::Edit => job_row::Kind::Edit(name),
            JobKind::Make => job_row::Kind::Make(name),
        }
        .title(false);
        Self { job, title, edit }
    }

    pub fn started(&self) -> ZonedDateTime {
        self.job.started.to_zoned_datetime(TimeZone::system())
    }

    /// What came of it, such as `385 imported, 1 failed`.
    pub fn result(&self) -> String {
        let (count, verb) = match self.job.kind {
            JobKind::Import if is_decline(&self.job) => (self.job.declined, "not imported"),
            JobKind::Import => (self.job.done, "imported"),
            JobKind::Upload => (self.job.done, "uploaded"),
            JobKind::Edit => (self.job.done, "changed"),
            JobKind::Make => (self.job.done, "made"),
        };
        match self.job.failed {
            0 => format!("{count} {verb}"),
            failed => format!("{count} {verb}, {failed} failed"),
        }
    }

    /// How it ended, if that was before it was done.
    pub fn ending(&self, is_running: bool) -> Option<&'static str> {
        match self.job.outcome {
            Some(JobOutcome::Completed) => None,
            Some(JobOutcome::Cancelled) => Some("Cancelled"),
            Some(JobOutcome::Failed) => Some("Stopped"),
            None if is_running => Some("Running now"),
            None => Some("Interrupted"),
        }
    }

    fn needs_attention(&self) -> bool {
        self.job.failed > 0 || self.job.outcome == Some(JobOutcome::Failed)
    }

    fn subtitle(&self, is_running: bool) -> String {
        let duration = self.job.duration.filter(|time| time.as_secs() > 0);
        let undo = match self.edit {
            Some(EditState::Undone) => Some("undone"),
            Some(EditState::Uploaded) => Some("uploaded, can't be undone"),
            Some(EditState::InPlace) | None => None,
        };
        let parts = [
            Some(self.started().strftime("%H:%M").to_string()),
            self.ending(is_running).map(str::to_owned),
            Some(self.result()),
            duration.map(took),
            undo.map(str::to_owned),
        ];
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }
}

/// Whether all that came of an import was to leave files where they are, as the user chose.
fn is_decline(job: &Job) -> bool {
    job.done == 0 && job.declined > 0
}

/// A day with a row for each job that started on it.
#[derive(Debug)]
pub struct Day {
    date: Date,
    entries: Vec<Entry>,
    /// The job that is running, if any.
    running: Option<i64>,
    /// These don't work while a job is running.
    undo_buttons: Vec<gtk::Button>,
}

#[derive(Debug)]
pub enum Output {
    Open(Box<Entry>),
    /// Undo this change to metadata.
    Undo {
        batch: i64,
        description: String,
    },
}

#[relm4::factory(pub)]
impl FactoryComponent for Day {
    /// The entries, and the job that is running.
    type Init = (Date, Vec<Entry>, Option<i64>);
    /// Whether a job is running.
    type Input = bool;
    type Output = Output;
    type CommandOutput = ();
    type ParentWidget = gtk::Box;

    view! {
        // A titled list of rows, drawn as one rounded box.
        #[root]
        adw::PreferencesGroup {
            set_title: &library::day(self.date, ZonedDateTime::now().date()),
        }
    }

    fn init_model(
        (date, entries, running): Self::Init,
        _index: &DynamicIndex,
        _sender: FactorySender<Self>,
    ) -> Self {
        Self {
            date,
            entries,
            running,
            undo_buttons: Vec::new(),
        }
    }

    fn init_widgets(
        &mut self,
        _index: &DynamicIndex,
        root: Self::Root,
        _returned_widget: &gtk::Widget,
        sender: FactorySender<Self>,
    ) -> Self::Widgets {
        let widgets = view_output!();
        for entry in &self.entries {
            let is_running = self.running == Some(entry.job.id);
            // A list row with a title and subtitle, and room for widgets at either end.
            let row = adw::ActionRow::builder()
                // Otherwise an `&` in a name would be read as markup.
                .use_markup(false)
                .title(&entry.title)
                .subtitle(entry.subtitle(is_running))
                .activatable(true)
                .build();
            row.add_prefix(&icon(entry));
            if let (Some(_), Some(batch)) = (entry.edit, entry.job.edit_batch) {
                let button = gtk::Button::builder()
                    .label("Undo")
                    .valign(gtk::Align::Center)
                    .sensitive(self.running.is_none() && entry.edit == Some(EditState::InPlace))
                    .build();
                let (output, description) =
                    (sender.output_sender().clone(), entry.job.name.clone());
                button.connect_clicked(move |_| {
                    let description = description.clone();
                    output.emit(Output::Undo { batch, description });
                });
                row.add_suffix(&button);
                if entry.edit == Some(EditState::InPlace) {
                    self.undo_buttons.push(button);
                }
            }
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            let (output, entry) = (sender.output_sender().clone(), entry.clone());
            row.connect_activated(move |_| output.emit(Output::Open(Box::new(entry.clone()))));
            root.add(&row);
        }
        widgets
    }

    fn update(&mut self, is_busy: bool, _sender: FactorySender<Self>) {
        for button in &self.undo_buttons {
            button.set_sensitive(!is_busy);
        }
    }
}

fn icon(entry: &Entry) -> gtk::Image {
    let (name, class) = if entry.needs_attention() {
        ("dialog-warning-symbolic", "error")
    } else {
        let name = match entry.job.kind {
            JobKind::Import => "folder-download-symbolic",
            JobKind::Upload => "send-to-symbolic",
            JobKind::Edit => "document-edit-symbolic",
            JobKind::Make => "video-x-generic-symbolic",
        };
        (name, "dim-label")
    };
    let icon = gtk::Image::from_icon_name(name);
    icon.add_css_class(class);
    icon
}

#[cfg(test)]
pub mod tests {
    use std::time::Duration;

    use super::*;

    pub fn entry(id: i64, kind: JobKind, edit: Option<EditState>) -> Entry {
        let job = Job {
            id,
            kind,
            name: "home".to_owned(),
            folder: None,
            started: "2026-12-28T10:09:00Z".parse().unwrap(),
            duration: Some(Duration::from_secs(392)),
            outcome: Some(JobOutcome::Completed),
            error: None,
            done: 7,
            bytes: 0,
            left_out: 0,
            declined: 0,
            failed: 0,
            known: 0,
            not_reached: 0,
            edit_batch: edit.map(|_| id),
        };
        Entry::new(job, None, edit)
    }

    /// The subtitle after the time of day, which depends on where this runs.
    fn rest(entry: &Entry, is_running: bool) -> String {
        entry.subtitle(is_running)[" 0:00 · ".len() - 1..].to_owned()
    }

    #[test]
    fn says_what_came_of_a_job() {
        let mut upload = entry(1, JobKind::Upload, None);
        assert_eq!(upload.title, "Upload to home");
        assert_eq!(rest(&upload, false), " 7 uploaded · 6 min 32 s");
        upload.job.failed = 2;
        upload.job.outcome = Some(JobOutcome::Cancelled);
        assert_eq!(
            rest(&upload, false),
            " Cancelled · 7 uploaded, 2 failed · 6 min 32 s"
        );
        upload.job.outcome = None;
        upload.job.duration = None;
        assert_eq!(rest(&upload, true), " Running now · 7 uploaded, 2 failed");
        assert_eq!(rest(&upload, false), " Interrupted · 7 uploaded, 2 failed");
    }

    #[test]
    fn says_why_a_change_can_not_be_undone() {
        let edit = entry(1, JobKind::Edit, Some(EditState::Uploaded));
        assert!(edit.subtitle(false).ends_with("uploaded, can't be undone"));
        let edit = entry(1, JobKind::Edit, Some(EditState::Undone));
        assert!(edit.subtitle(false).ends_with(" · undone"));
    }
}
