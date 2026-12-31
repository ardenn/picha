//! The page with what Picha was asked to do: imports, uploads and changes to metadata. The last can be undone.

mod day;

use std::collections::{BTreeMap, HashMap};

use adw::prelude::*;
use jiff::civil::Date;
use picha_core::{
    config::{self, Config},
    database::{Database, DatabaseError, JobKind},
};
use relm4::{
    Component, ComponentParts, ComponentSender, RelmWidgetExt, adw, gtk, prelude::FactoryVecDeque,
};

use self::day::{Day, Entry};
use crate::{report::Report, toast};

/// Every row is a set of widgets that stays in memory.
const MAX_ENTRIES: u32 = 100;

/// The kinds of jobs that can be shown on their own. The names are those of the buttons.
const FILTERS: [(&str, Option<JobKind>); 5] = [
    ("all", None),
    ("imports", Some(JobKind::Import)),
    ("uploads", Some(JobKind::Upload)),
    ("metadata", Some(JobKind::Edit)),
    ("videos", Some(JobKind::Make)),
];

pub struct History {
    /// Shows only jobs of this kind, if given.
    filter: Option<JobKind>,
    /// The latest jobs, newest first.
    entries: Vec<Entry>,
    /// Holds a list for each day in `entries`.
    days: FactoryVecDeque<Day>,
    /// Whether a job is running. There is only ever one at a time.
    is_busy: bool,
    /// What the rows were last made for.
    running: Option<i64>,
}

#[derive(Debug)]
pub enum Input {
    /// Something may have been done, undone or uploaded.
    Reload,
    /// A job has started or ended.
    Busy(bool),
    Filter(Option<JobKind>),
    Day(day::Output),
}

#[derive(Debug)]
pub enum Output {
    /// Undo this change to metadata.
    Undo { batch: i64, description: String },
}

#[derive(Debug)]
pub enum CommandOutput {
    Loaded {
        filter: Option<JobKind>,
        entries: Result<Vec<Entry>, DatabaseError>,
    },
    /// The details of a job, to show in a dialog.
    Details(Box<Entry>, Result<Option<Report>, DatabaseError>),
}

#[relm4::component(pub)]
impl Component for History {
    type Init = ();
    type Input = Input;
    type Output = Output;
    type CommandOutput = CommandOutput;

    view! {
        #[root]
        // Keeps bars fixed at the top or bottom, with the content between them.
        adw::ToolbarView {
            add_top_bar = &adw::HeaderBar {
                // A row of buttons of which one is always chosen.
                pack_start = &adw::ToggleGroup {
                    add_css_class: "filters",
                    add = adw::Toggle {
                        set_name: Some("all"),
                        set_label: Some("All"),
                    },
                    add = adw::Toggle {
                        set_name: Some("imports"),
                        set_label: Some("Imports"),
                    },
                    add = adw::Toggle {
                        set_name: Some("uploads"),
                        set_label: Some("Uploads"),
                    },
                    add = adw::Toggle {
                        set_name: Some("metadata"),
                        set_label: Some("Metadata"),
                    },
                    add = adw::Toggle {
                        set_name: Some("videos"),
                        set_label: Some("Videos"),
                    },
                    connect_active_name_notify[sender] => move |group| {
                        let name = group.active_name();
                        let filter = FILTERS.iter().find(|(other, _)| name.as_deref() == Some(other));
                        if let Some((_, kind)) = filter {
                            sender.input(Input::Filter(*kind));
                        }
                    },
                },

                // A title that can have a smaller line below it.
                #[wrap(Some)]
                set_title_widget = &adw::WindowTitle {
                    set_title: "History",
                },
            },

            gtk::Box {
                // A centred icon, title and description that fill the page.
                adw::StatusPage {
                    set_hexpand: true,
                    set_icon_name: Some("document-open-recent-symbolic"),
                    #[watch]
                    set_title: model.empty_title(),
                    set_description: Some("What Picha did with your photos and videos is listed here."),
                    #[watch]
                    set_visible: model.entries.is_empty(),
                },

                // Adds scroll bars when its content is too big.
                gtk::ScrolledWindow {
                    set_hexpand: true,
                    set_hscrollbar_policy: gtk::PolicyType::Never,
                    #[watch]
                    set_visible: !model.entries.is_empty(),

                    // Limits how wide its content gets, and centres it when there is more room.
                    adw::Clamp {
                        set_margin_horizontal: 12,
                        set_margin_vertical: 24,

                        gtk::Box {
                            set_orientation: gtk::Orientation::Vertical,
                            set_spacing: 24,

                            gtk::Label {
                                set_xalign: 0.0,
                                set_wrap: true,
                                add_css_class: "dim-label",
                                set_label: "Changes to metadata can be undone until the files are uploaded. Undo the \
                                            newest first if several are about the same files.",
                                #[watch]
                                set_visible: model.entries.iter().any(|entry| entry.edit.is_some()),
                            },

                            #[local_ref]
                            days -> gtk::Box {
                                set_orientation: gtk::Orientation::Vertical,
                                set_spacing: 24,
                            },
                        },
                    },
                },
            },
        }
    }

    fn init((): (), root: Self::Root, sender: ComponentSender<Self>) -> ComponentParts<Self> {
        let model = History {
            filter: None,
            entries: Vec::new(),
            days: FactoryVecDeque::builder()
                .launch(gtk::Box::default())
                .forward(sender.input_sender(), Input::Day),
            is_busy: false,
            running: None,
        };
        let days = model.days.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::Reload => self.reload(&sender),
            Input::Busy(is_busy) => {
                self.is_busy = is_busy;
                self.days.broadcast(is_busy);
            }
            Input::Filter(filter) => {
                self.filter = filter;
                self.reload(&sender);
            }
            Input::Day(day::Output::Undo { batch, description }) => {
                // Only fails if the window has been closed.
                let _ = sender.output(Output::Undo { batch, description });
            }
            Input::Day(day::Output::Open(entry)) => sender.spawn_oneshot_command(move || {
                let report = Report::load(entry.job.id);
                CommandOutput::Details(entry, report)
            }),
        }
    }

    fn update_cmd(
        &mut self,
        output: CommandOutput,
        _sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match output {
            // Another filter may have been chosen since.
            CommandOutput::Loaded { filter, .. } if filter != self.filter => {}
            CommandOutput::Loaded { entries, .. } => match entries {
                Ok(entries) => self.show(entries),
                Err(error) => toast::show_error(error),
            },
            CommandOutput::Details(entry, Ok(Some(report))) => {
                let is_running = self.is_busy && self.running == Some(entry.job.id);
                let time = entry.started().strftime("%-d %b %Y, %H:%M").to_string();
                let ending = entry.ending(is_running);
                let time = ending.map_or(time.clone(), |ending| format!("{ending} · {time}"));
                let dialog = report.dialog(&entry.title, &entry.result(), &time);
                dialog.present(Some(root));
            }
            CommandOutput::Details(_, Ok(None)) => {}
            CommandOutput::Details(_, Err(error)) => toast::show_error(error),
        }
    }
}

impl History {
    fn reload(&self, sender: &ComponentSender<Self>) {
        let filter = self.filter;
        sender.spawn_oneshot_command(move || CommandOutput::Loaded {
            filter,
            entries: load(filter),
        });
    }

    fn show(&mut self, entries: Vec<Entry>) {
        // Only the newest can be the one that is running.
        let newest = entries.first().map(|entry| &entry.job);
        let running = newest.filter(|job| self.is_busy && job.outcome.is_none());
        let running = running.map(|job| job.id);
        // Keeps the rows, and with them how far the page was scrolled.
        if entries == self.entries && running == self.running {
            return;
        }
        self.running = running;
        let mut rows = self.days.guard();
        rows.clear();
        for (date, entries) in by_day(&entries) {
            rows.push_back((date, entries, running));
        }
        drop(rows);
        self.days.broadcast(self.is_busy);
        self.entries = entries;
    }

    fn empty_title(&self) -> &'static str {
        match self.filter {
            None => "Nothing Done Yet",
            Some(JobKind::Import) => "No Imports Yet",
            Some(JobKind::Upload) => "No Uploads Yet",
            Some(JobKind::Edit) => "No Changes Yet",
            Some(JobKind::Make) => "No Videos Made Yet",
        }
    }
}

/// Puts the entries that started on the same day together, in the same order.
fn by_day(entries: &[Entry]) -> Vec<(Date, Vec<Entry>)> {
    entries
        .chunk_by(|a, b| a.started().date() == b.started().date())
        .map(|entries| (entries[0].started().date(), entries.to_vec()))
        .collect()
}

fn load(filter: Option<JobKind>) -> Result<Vec<Entry>, DatabaseError> {
    let database = Database::open_default()?;
    let states: HashMap<_, _> = database
        .edit_history()?
        .into_iter()
        .map(|batch| (batch.id, batch.state))
        .collect();
    // Without the settings, the IDs of the servers have to do.
    let config = config::default_path().and_then(|path| Config::load(&path));
    let servers: HashMap<_, _> = config
        .map_or_else(|_| BTreeMap::new(), |config| config.servers)
        .into_iter()
        .map(|(id, server)| (id.to_string(), server.name))
        .collect();
    let jobs = database.jobs(filter, MAX_ENTRIES)?;
    let entries = jobs.into_iter().map(|job| {
        let is_upload = job.kind == JobKind::Upload;
        let server = servers.get(&job.name).filter(|_| is_upload);
        let state = job.edit_batch.and_then(|batch| states.get(&batch).copied());
        Entry::new(job, server.map(String::as_str), state)
    });
    Ok(entries.collect())
}

#[cfg(test)]
mod tests {
    use picha_core::database::EditState;
    use relm4::ComponentController;

    use super::{day::tests::entry, *};

    #[test]
    fn puts_jobs_of_the_same_day_together() {
        let mut entries = vec![
            entry(3, JobKind::Upload, None),
            entry(2, JobKind::Import, None),
            entry(1, JobKind::Import, None),
        ];
        entries[2].job.started = "2026-12-20T10:09:00Z".parse().unwrap();
        let days = by_day(&entries);
        let ids: Vec<Vec<_>> = days
            .iter()
            .map(|(_, entries)| entries.iter().map(|entry| entry.job.id).collect())
            .collect();
        assert_eq!(ids, [vec![3, 2], vec![1]]);
    }

    /// Makes the page without opening it.
    #[test]
    #[ignore = "needs a desktop"]
    fn shows_the_latest_state_of_each_job() {
        adw::init().unwrap();
        let page = History::builder().launch(()).detach();
        let edit = |id, state| entry(id, JobKind::Edit, Some(state));
        let mut parts = page.state().get_mut();
        parts.model.show(vec![edit(1, EditState::InPlace)]);
        assert_eq!(parts.model.days.len(), 1);
        let entries = vec![edit(2, EditState::InPlace), edit(1, EditState::Undone)];
        parts.model.show(entries.clone());
        assert_eq!(parts.model.days.len(), 1);
        assert_eq!(parts.model.entries, entries);
    }
}
