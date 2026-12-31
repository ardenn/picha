//! A job in the sidebar, such as an import, and the dialog with its details.

mod files;

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use adw::{glib, prelude::*};
use jiff::ZonedDateTime;
use picha_core::{
    database::DatabaseError,
    edit::{self, EditError, EditEvent, Original},
    import::{self, ImportError, ImportEvent},
    overlay::OverlayError,
    sync::{self, SyncError, SyncEvent},
};
use relm4::{
    Component, ComponentParts, ComponentSender, RelmWidgetExt, Sender, adw, gtk,
    prelude::FactoryVecDeque,
};
use tracing::{info, warn};

use self::files::{FailureRow, Retries, Retry, SendingRow, WaitingRow, file_icon};
use crate::{
    progress::{self, Outage, Progress},
    report::Report,
};

/// Every row is a set of widgets that stays in memory, and a card that is pulled out can fail thousands of files.
const MAX_FAILURE_ROWS: usize = 100;

/// What a job is about, which decides its words.
#[derive(Debug, Clone)]
pub enum Kind {
    /// From the source with this name.
    Import(String),
    /// Files that stay on the source with this name, as the user doesn't want to import them.
    Decline(String),
    /// To the server with this name.
    Sync(String),
    /// A change to metadata, with this description.
    Edit(String),
    /// A copy of the video with this path, with its telemetry on top.
    Overlay(PathBuf),
}

impl Kind {
    pub fn title(&self, is_active: bool) -> String {
        match (self, is_active) {
            (Self::Import(source), true) => format!("Importing from {source}"),
            (Self::Import(source), false) => format!("Import from {source}"),
            (Self::Decline(source), true) => format!("Leaving files on {source}"),
            (Self::Decline(source), false) => format!("Files left on {source}"),
            (Self::Sync(server), true) => format!("Uploading to {server}"),
            (Self::Sync(server), false) => format!("Upload to {server}"),
            (Self::Edit(description), _) => description.clone(),
            (Self::Overlay(video), true) => format!("Exporting {}", progress::name(video)),
            (Self::Overlay(video), false) => format!("Export of {}", progress::name(video)),
        }
    }

    /// What happens to the files that work.
    fn verb(&self) -> &'static str {
        match self {
            Self::Import(_) => "imported",
            Self::Decline(_) => "not imported",
            Self::Sync(_) => "uploaded",
            Self::Edit(_) => "changed",
            Self::Overlay(_) => "saved",
        }
    }

    /// Whether it makes sense to do it again. A change to metadata has to be worked out and reviewed anew, and for an
    /// export the user chooses a file.
    fn can_repeat(&self) -> bool {
        !matches!(self, Self::Edit(_) | Self::Overlay(_))
    }
}

pub struct JobRow {
    kind: Kind,
    progress: Progress,
    state: State,
    /// Whether the job could be started again now.
    can_retry: bool,
    /// The rows for the first failures in `progress`.
    failures: FactoryVecDeque<FailureRow>,
    /// The rows for the files that are being uploaded.
    sending: FactoryVecDeque<SendingRow>,
    /// The rows for the files that wait for another attempt.
    waiting: FactoryVecDeque<WaitingRow>,
    /// What `failures` was last told.
    retries: Retries,
    /// How fast an import or upload goes, and how long the rest will take. Only changes once a second, or it couldn't be read.
    speed: Option<String>,
    time_left: Option<String>,
    /// How many files of an import are ready to upload, if that isn't all of them.
    for_upload: Option<String>,
    /// Sends `Input::Tick` every second while an import or upload is running.
    clock: Option<glib::SourceId>,
    started: Instant,
    /// What the history says about the job, once it has ended.
    report: Option<Report>,
    /// Holds the rows of `report`.
    left_out: adw::PreferencesGroup,
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Running,
    /// It was told to stop. An import still finishes a set of files that it has begun to copy.
    Stopping,
    Ended {
        outcome: Outcome,
        /// The time of day.
        at: String,
    },
}

/// How a job ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    Cancelled,
    /// The whole job stopped, for this reason.
    Failed(String),
}

impl Outcome {
    fn completed_or_cancelled(is_cancelled: bool) -> Self {
        if is_cancelled {
            Self::Cancelled
        } else {
            Self::Completed
        }
    }

    fn failed(error: impl Into<anyhow::Error>) -> Self {
        Self::Failed(progress::capitalised(&format!("{:#}", error.into())))
    }
}

impl From<Result<import::Summary, ImportError>> for Outcome {
    fn from(result: Result<import::Summary, ImportError>) -> Self {
        result.map_or_else(Self::failed, |summary| {
            Self::completed_or_cancelled(summary.is_cancelled)
        })
    }
}

impl From<Result<sync::Summary, SyncError>> for Outcome {
    fn from(result: Result<sync::Summary, SyncError>) -> Self {
        result.map_or_else(Self::failed, |summary| {
            Self::completed_or_cancelled(summary.is_cancelled)
        })
    }
}

impl From<Result<edit::Summary, EditError>> for Outcome {
    fn from(result: Result<edit::Summary, EditError>) -> Self {
        result.map_or_else(Self::failed, |summary| {
            Self::completed_or_cancelled(summary.is_cancelled)
        })
    }
}

impl From<Result<(), OverlayError>> for Outcome {
    fn from(result: Result<(), OverlayError>) -> Self {
        match result {
            Ok(()) => Self::Completed,
            Err(OverlayError::Cancelled) => Self::Cancelled,
            Err(error) => Self::failed(error),
        }
    }
}

#[derive(Debug)]
pub enum Input {
    Import(ImportEvent),
    /// How many of the imported files are there to be uploaded, and how many aren't.
    ForUpload {
        ready: usize,
        left_out: usize,
    },
    Sync(SyncEvent),
    Edit(EditEvent),
    /// How much of a video has been made, from 0 to 1.
    Overlay(f64),
    /// The job has been told to stop.
    Stopping,
    Ended(Outcome),
    CanRetry(bool),
    /// Pause an upload, or carry on.
    TogglePause,
    /// Try this file again.
    RetryFile(PathBuf),
    /// A second has passed.
    Tick,
    /// Show the details.
    Open,
}

#[derive(Debug)]
pub enum Output {
    /// Stop the job.
    Cancel,
    /// Start the job again.
    Retry,
    /// Upload just this file, now that the job has ended.
    RetryFile(PathBuf),
    /// Tell the upload that is running to do this.
    Steer(sync::Command),
    /// The row isn't needed any more.
    Dismiss,
    /// The status or the percentage has changed.
    Progress { status: String, percent: u8 },
}

#[relm4::component(pub)]
impl Component for JobRow {
    type Init = Kind;
    type Input = Input;
    type Output = Output;
    type CommandOutput = Result<Option<Report>, DatabaseError>;

    view! {
        #[root]
        gtk::Button {
            // Draws a rounded box with a background, which reacts to the pointer. It adds no space inside.
            add_css_class: "card",
            add_css_class: "activatable",
            // In `style.css`.
            add_css_class: "job",
            set_tooltip_text: Some("Show Details"),
            connect_clicked => Input::Open,

            gtk::Box {
                set_orientation: gtk::Orientation::Vertical,
                set_spacing: 8,

                gtk::Box {
                    set_spacing: 10,

                    gtk::Image {
                        #[watch]
                        set_icon_name: Some(model.ending_icon()),
                        #[watch]
                        set_css_classes: if model.needs_attention() { &["error"] } else { &["dim-label"] },
                        #[watch]
                        set_visible: !model.is_active(),
                    },

                    gtk::Box {
                        set_orientation: gtk::Orientation::Vertical,
                        set_hexpand: true,

                        gtk::Label {
                            set_xalign: 0.0,
                            set_wrap: true,
                            set_wrap_mode: gtk::pango::WrapMode::WordChar,
                            #[watch]
                            set_label: &model.title(),
                        },

                        gtk::Box {
                            set_spacing: 4,

                            gtk::Label {
                                set_ellipsize: gtk::pango::EllipsizeMode::End,
                                add_css_class: "caption",
                                add_css_class: "dim-label",
                                // Keeps the digits the same width, so that the text doesn't jump about.
                                add_css_class: "numeric",
                                #[watch]
                                set_label: &model.short_status(),
                            },

                            gtk::Label {
                                add_css_class: "caption-heading",
                                add_css_class: "error",
                                #[watch]
                                set_visible: !model.progress.failures.is_empty(),
                                #[watch]
                                set_label: &format!("· {} failed", model.progress.failures.len()),
                            },
                        },
                    },

                    gtk::Image {
                        set_icon_name: Some("go-next-symbolic"),
                    },
                },

                gtk::ProgressBar {
                    #[watch]
                    set_visible: model.is_active(),
                    #[watch]
                    set_fraction: model.progress.fraction(),
                },
            },
        },

        // Shown inside the window, over the rest of it.
        #[name = "dialog"]
        adw::Dialog {
            // Lets it grow when a failure is added while it is open.
            set_follows_content_size: true,
            #[watch]
            set_title: &model.title(),

            // Keeps bars fixed at the top or bottom, with the content between them.
            #[wrap(Some)]
            set_child = &adw::ToolbarView {
                // Has the title of the dialog, and a button that closes it.
                add_top_bar = &adw::HeaderBar {},

                // Adds scroll bars when its content is too big.
                gtk::ScrolledWindow {
                    set_hscrollbar_policy: gtk::PolicyType::Never,
                    // Makes the dialog as high as its content, if there is room.
                    set_propagate_natural_height: true,

                    gtk::Box {
                        set_orientation: gtk::Orientation::Vertical,
                        set_spacing: 24,
                        set_width_request: 500,
                        set_margin_start: 20,
                        set_margin_end: 20,
                        set_margin_bottom: 20,

                        gtk::Box {
                            add_css_class: "card",

                            gtk::Box {
                                set_orientation: gtk::Orientation::Vertical,
                                set_spacing: 10,
                                set_margin_all: 18,

                                gtk::Box {
                                    set_spacing: 12,

                                    gtk::Label {
                                        set_hexpand: true,
                                        set_xalign: 0.0,
                                        set_wrap: true,
                                        add_css_class: "title-2",
                                        add_css_class: "numeric",
                                        #[watch]
                                        set_label: &model.headline(),
                                    },

                                    gtk::Label {
                                        add_css_class: "dim-label",
                                        #[watch]
                                        set_label: model.pace_or_ending().as_str(),
                                    },
                                },

                                gtk::ProgressBar {
                                    #[watch]
                                    set_fraction: model.progress.fraction(),
                                },

                                gtk::Label {
                                    set_xalign: 0.0,
                                    set_wrap: true,
                                    set_wrap_mode: gtk::pango::WrapMode::WordChar,
                                    set_selectable: true,
                                    add_css_class: "error",
                                    #[watch]
                                    set_visible: model.error().is_some(),
                                    #[watch]
                                    set_label: model.error().unwrap_or_default(),
                                },

                                gtk::Label {
                                    set_xalign: 0.0,
                                    add_css_class: "caption",
                                    add_css_class: "dim-label",
                                    #[watch]
                                    add_css_class: "numeric",
                                    #[watch]
                                    set_visible: !model.numbers().is_empty(),
                                    #[watch]
                                    set_label: &model.numbers(),
                                },
                            },
                        },

                        // A titled list of rows, drawn as one rounded box.
                        adw::PreferencesGroup {
                            #[watch]
                            set_visible: model.outage().is_some(),

                            adw::ActionRow {
                                set_use_markup: false,
                                set_title: "Waiting for the Server",
                                #[watch]
                                set_subtitle: &model.outage_text(),

                                add_prefix = &gtk::Image {
                                    set_icon_name: Some("network-offline-symbolic"),
                                    add_css_class: "warning",
                                },

                                add_suffix = &gtk::Button {
                                    set_label: "Try Now",
                                    set_valign: gtk::Align::Center,
                                    #[watch]
                                    set_sensitive: !model.progress.is_paused(),
                                    connect_clicked[sender] => move |_| {
                                        // Only fails if the window has been closed.
                                        let _ = sender.output(Output::Steer(sync::Command::TryServer));
                                    },
                                },
                            },
                        },

                        adw::PreferencesGroup {
                            set_title: "In Progress",
                            #[watch]
                            set_visible: model.shows_file(),

                            // A list row with a title and subtitle, and room for widgets at either end.
                            adw::ActionRow {
                                // Otherwise an `&` in a name would be read as markup.
                                set_use_markup: false,
                                #[watch]
                                set_title: &model.progress.file,
                                #[watch]
                                set_subtitle: &model.file_status(),

                                add_prefix = &gtk::Image {
                                    #[watch]
                                    set_icon_name: Some(file_icon(Path::new(&model.progress.file))),
                                },

                                // Turns while nobody can tell how far the step is.
                                add_suffix = &adw::Spinner {
                                    #[watch]
                                    set_visible: model.is_step_unmeasured(),
                                },
                                add_suffix = &gtk::ProgressBar {
                                    set_width_request: 130,
                                    set_valign: gtk::Align::Center,
                                    #[watch]
                                    set_visible: model.file_fraction().is_some(),
                                    #[watch]
                                    set_fraction: model.file_fraction().unwrap_or_default(),
                                },
                                add_suffix = &gtk::Label {
                                    // Wide enough for "100%", so that the bar doesn't move.
                                    set_width_chars: 5,
                                    set_xalign: 1.0,
                                    add_css_class: "caption",
                                    add_css_class: "dim-label",
                                    add_css_class: "numeric",
                                    #[watch]
                                    set_visible: model.file_fraction().is_some(),
                                    #[watch]
                                    set_label: &format!(
                                        "{:.0}%",
                                        (model.file_fraction().unwrap_or_default() * 100.0).floor()
                                    ),
                                },
                            },
                        },

                        #[local_ref]
                        sending -> adw::PreferencesGroup {
                            set_title: "In Progress",
                            #[watch]
                            set_visible: model.is_active() && !model.sending.is_empty(),
                        },

                        gtk::Box {
                            set_orientation: gtk::Orientation::Vertical,
                            set_spacing: 12,
                            #[watch]
                            set_visible: model.is_waiting() || !model.progress.failures.is_empty(),

                            #[local_ref]
                            waiting -> adw::PreferencesGroup {
                                set_title: "Needs Attention",
                                #[watch]
                                set_visible: model.is_waiting(),
                            },

                            #[local_ref]
                            failures -> adw::PreferencesGroup {
                                // Continues the group above, if that is there.
                                #[watch]
                                set_title: if model.is_waiting() { "" } else { "Needs Attention" },
                                #[watch]
                                set_visible: !model.progress.failures.is_empty(),
                            },

                            gtk::Label {
                                add_css_class: "caption",
                                add_css_class: "dim-label",
                                #[watch]
                                set_visible: model.hidden_failures() > 0,
                                #[watch]
                                set_label: &format!("And {} more", model.hidden_failures()),
                            },
                        },

                        #[local_ref]
                        left_out -> adw::PreferencesGroup {
                            set_title: "Left Alone",
                            #[watch]
                            set_visible: model.has_left_out(),
                        },

                        gtk::Box {
                            set_spacing: 8,
                            set_halign: gtk::Align::End,

                            gtk::Button {
                                #[watch]
                                set_visible: model.is_active() && model.progress.transfer.is_some(),
                                #[watch]
                                set_sensitive: model.state == State::Running,
                                #[watch]
                                set_label: if model.progress.is_paused() { "Resume" } else { "Pause" },
                                #[watch]
                                set_tooltip_text: (!model.progress.is_paused())
                                    .then_some("Files that are being sent are finished first"),
                                connect_clicked => Input::TogglePause,
                            },

                            gtk::Button {
                                #[watch]
                                set_visible: model.is_active(),
                                #[watch]
                                set_sensitive: model.state == State::Running,
                                #[watch]
                                set_label: if model.state == State::Stopping { "Stopping…" } else { "Cancel" },
                                connect_clicked[sender] => move |_| {
                                    // Only fails if the window has been closed.
                                    let _ = sender.output(Output::Cancel);
                                },
                            },

                            gtk::Button {
                                set_label: "Dismiss",
                                #[watch]
                                set_visible: !model.is_active(),
                                connect_clicked[sender] => move |_| {
                                    let _ = sender.output(Output::Dismiss);
                                },
                            },

                            gtk::Button {
                                // Each file has a button of its own if it can be tried again by itself.
                                set_label: if matches!(model.kind, Kind::Sync(_)) { "Retry All" } else { "Retry" },
                                #[watch]
                                set_visible: model.can_repeat(),
                                #[watch]
                                set_sensitive: model.can_retry,
                                connect_clicked[sender] => move |_| {
                                    let _ = sender.output(Output::Retry);
                                },
                            },
                        },
                    },
                },
            },
        }
    }

    fn init(
        kind: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let has_speed = matches!(kind, Kind::Import(_) | Kind::Decline(_) | Kind::Sync(_));
        let clock = has_speed.then(|| {
            let sender = sender.input_sender().clone();
            glib::timeout_add_seconds_local(1, move || {
                sender.emit(Input::Tick);
                glib::ControlFlow::Continue
            })
        });
        let retry_file = |Retry(path)| Input::RetryFile(path);
        let mut progress = Progress::new();
        progress.is_declining = matches!(kind, Kind::Decline(_));
        let model = JobRow {
            kind,
            progress,
            state: State::Running,
            can_retry: false,
            failures: FactoryVecDeque::builder()
                .launch(adw::PreferencesGroup::default())
                .forward(sender.input_sender(), retry_file),
            sending: FactoryVecDeque::builder()
                .launch(adw::PreferencesGroup::default())
                .detach(),
            waiting: FactoryVecDeque::builder()
                .launch(adw::PreferencesGroup::default())
                .forward(sender.input_sender(), retry_file),
            retries: Retries::None,
            speed: None,
            time_left: None,
            for_upload: None,
            clock,
            started: Instant::now(),
            report: None,
            left_out: adw::PreferencesGroup::default(),
        };
        info!("{}", model.title());
        let failures = model.failures.widget();
        let sending = model.sending.widget();
        let waiting = model.waiting.widget();
        let left_out = &model.left_out;
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        input: Input,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match input {
            Input::Import(event) => self.advance(&sender, |progress| progress.apply_import(event)),
            Input::ForUpload { ready, left_out } => {
                self.for_upload = upload_counts(ready, left_out);
            }
            Input::Sync(event) => self.advance(&sender, |progress| progress.apply_sync(event)),
            Input::Edit(event) => {
                if let EditEvent::Written {
                    path,
                    original: Original::Missed,
                } = &event
                {
                    warn!("the original of {} was not changed", path.display());
                }
                self.advance(&sender, |progress| progress.apply_edit(event));
            }
            Input::Overlay(made) => {
                if let Kind::Overlay(video) = &self.kind {
                    let video = video.clone();
                    self.advance(&sender, |progress| progress.apply_overlay(&video, made));
                    self.time_left = rest(self.started.elapsed(), made).map(time_left);
                }
            }
            Input::Stopping => {
                // The job may have ended just before the click arrived.
                if self.state == State::Running {
                    self.state = State::Stopping;
                }
            }
            Input::Ended(outcome) => {
                if matches!(self.kind, Kind::Overlay(_)) && outcome == Outcome::Completed {
                    self.progress.finish_overlay();
                }
                info!(
                    "{}: {outcome:?}, {}",
                    self.title(),
                    self.progress.outcome(self.kind.verb())
                );
                self.stop_clock();
                self.state = State::Ended {
                    outcome,
                    at: ZonedDateTime::now().strftime("%H:%M").to_string(),
                };
                if let Some(job) = self.progress.job {
                    sender.spawn_oneshot_command(move || Report::load(job));
                }
            }
            Input::CanRetry(can_retry) => self.can_retry = can_retry,
            Input::TogglePause => {
                // The job may have ended, or been told to stop, just before the click arrived.
                if self.state == State::Running {
                    let is_paused = !self.progress.is_paused();
                    self.advance(&sender, |progress| progress.set_paused(is_paused));
                    self.measure();
                    let _ = sender.output(Output::Steer(if is_paused {
                        sync::Command::Pause
                    } else {
                        sync::Command::Resume
                    }));
                }
            }
            Input::RetryFile(path) => self.retry_file(path, &sender),
            Input::Tick => {
                self.measure();
                self.update_waiting_rows();
            }
            Input::Open => widgets.dialog.present(Some(root)),
        }
        self.update_retries();
        self.update_view(widgets, sender);
    }

    fn update_cmd(
        &mut self,
        loaded: Self::CommandOutput,
        _sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        match loaded {
            Ok(report) => {
                for row in report.iter().flat_map(Report::rows) {
                    self.left_out.add(&row);
                }
                self.report = report;
            }
            // The rest of the details is still right.
            Err(error) => warn!("{:#}", anyhow::Error::from(error)),
        }
    }

    /// Runs when the row is removed, which also has to take its dialog away.
    fn shutdown(&mut self, widgets: &mut Self::Widgets, _output: Sender<Output>) {
        self.stop_clock();
        widgets.dialog.force_close();
    }
}

impl JobRow {
    /// Applies an event to the progress, then shows and reports what it changed.
    fn advance(&mut self, sender: &ComponentSender<Self>, apply: impl FnOnce(&mut Progress)) {
        let percent = self.progress.percent();
        let status = self.progress.status.clone();
        let failed = self.progress.failures.len();
        apply(&mut self.progress);
        // There can also be fewer than before.
        for failure in self.progress.failures.iter().skip(failed) {
            warn!("{}: {}", failure.name, failure.reason);
        }
        if percent != self.progress.percent() || status != self.progress.status {
            // Only fails if the window has been closed.
            let _ = sender.output(Output::Progress {
                status: self.progress.status.clone(),
                percent: self.progress.percent(),
            });
        }
        self.update_failure_rows();
        self.update_sending_rows();
        self.update_waiting_rows();
    }

    /// Whether the job is still running.
    fn is_active(&self) -> bool {
        matches!(self.state, State::Running | State::Stopping)
    }

    fn title(&self) -> String {
        self.kind.title(self.is_active())
    }

    /// Whether something went wrong that the user may want to do something about.
    fn needs_attention(&self) -> bool {
        self.error().is_some() || !self.progress.failures.is_empty()
    }

    fn ending_icon(&self) -> &'static str {
        match &self.state {
            _ if self.needs_attention() || self.progress.did_nothing() => "dialog-warning-symbolic",
            State::Ended {
                outcome: Outcome::Cancelled,
                ..
            } => "process-stop-symbolic",
            _ => "object-select-symbolic",
        }
    }

    /// Whether to offer to do the job again, as it didn't deal with every file.
    fn can_repeat(&self) -> bool {
        let is_complete = matches!(
            self.state,
            State::Ended {
                outcome: Outcome::Completed,
                ..
            }
        );
        !self.is_active() && self.kind.can_repeat() && (!is_complete || self.needs_attention())
    }

    /// Whether it is busy with a single file. Uploads have rows of their own.
    fn shows_file(&self) -> bool {
        self.is_active()
            && self.outage().is_none()
            && self.progress.transfer.is_none()
            && !self.progress.file.is_empty()
    }

    /// The outage that the upload is waiting out.
    fn outage(&self) -> Option<&Outage> {
        self.progress.outage.as_ref().filter(|_| self.is_active())
    }

    fn outage_text(&self) -> String {
        let Some(outage) = self.outage() else {
            return String::new();
        };
        if self.progress.is_paused() {
            return format!("{} · trying again after the pause", outage.reason);
        }
        format!("{} · since {}", outage.reason, outage.since)
    }

    fn has_left_out(&self) -> bool {
        let job = self.report.as_ref().map(|report| &report.job);
        job.is_some_and(|job| job.left_out + job.known + job.not_reached > 0)
    }

    fn short_status(&self) -> String {
        match &self.state {
            State::Running | State::Stopping
                if self.progress.is_paused()
                    || self.progress.outage.is_some()
                    || !self.progress.has_results() =>
            {
                self.progress.status.clone()
            }
            State::Ended {
                outcome: Outcome::Failed(_),
                ..
            } => "Stopped".to_owned(),
            State::Ended { outcome, .. } if !self.needs_attention() => {
                let result = self.progress.outcome(self.kind.verb());
                match outcome {
                    Outcome::Cancelled => format!("Cancelled · {result}"),
                    _ => result,
                }
            }
            _ => self.progress.done_of_total(),
        }
    }

    fn headline(&self) -> String {
        if !self.is_active() {
            self.progress.outcome(self.kind.verb())
        } else if self.progress.has_results() {
            format!("{} done", self.progress.done_of_total())
        } else {
            self.progress.status.clone()
        }
    }

    /// How it ended and when, or nothing while it is running.
    fn ending(&self) -> String {
        let State::Ended { outcome, at } = &self.state else {
            return String::new();
        };
        match outcome {
            Outcome::Completed => format!("Finished at {at}"),
            Outcome::Cancelled => format!("Cancelled at {at}"),
            Outcome::Failed(_) => format!("Stopped at {at}"),
        }
    }

    /// Why the whole job stopped, if it did.
    fn error(&self) -> Option<&str> {
        match &self.state {
            State::Ended {
                outcome: Outcome::Failed(reason),
                ..
            } => Some(reason),
            _ => None,
        }
    }

    /// How long the rest will take, or how the job ended.
    fn pace_or_ending(&self) -> String {
        if !self.is_active() {
            self.ending()
        } else if self.progress.is_paused() {
            let time_left = self.time_left.clone();
            let time_left = time_left.filter(|_| self.progress.is_pausing());
            // The headline is the status until there are results.
            let status = self
                .progress
                .has_results()
                .then(|| self.progress.status.clone());
            let parts = [status, time_left];
            parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
        } else {
            self.time_left.clone().unwrap_or_default()
        }
    }

    /// What the job is doing with the current file.
    fn file_status(&self) -> String {
        match self.progress.file_progress() {
            Some(file) => format!("{} · {}", file.step, glib::format_size(file.size)),
            None => self.progress.status.clone(),
        }
    }

    /// How far it is with the current file, from 0 to 1, if that is known.
    fn file_fraction(&self) -> Option<f64> {
        self.progress.file_progress()?.fraction
    }

    fn is_step_unmeasured(&self) -> bool {
        let file = self.progress.file_progress();
        file.is_some_and(|file| file.fraction.is_none())
    }

    /// How much was copied, or is left to upload, how fast that goes, and how many files were skipped.
    fn numbers(&self) -> String {
        if let Some(report) = &self.report {
            let numbers = report.numbers();
            return match &self.for_upload {
                Some(counts) if numbers.is_empty() => counts.clone(),
                Some(counts) => format!("{counts}\n{numbers}"),
                None => numbers,
            };
        }
        let copied = self
            .progress
            .reading()
            .filter(|reading| reading.to_copy > 0);
        let copied = copied.map(|reading| {
            let [copied, total] = [reading.copied, reading.to_copy].map(glib::format_size);
            if self.progress.noting().is_some() {
                format!("{copied} copied")
            } else {
                format!("{copied} of {total} copied")
            }
        });
        let noting = self.progress.noting().filter(|_| self.is_active());
        let noting = noting.map(str::to_owned);
        let uploaded = self.progress.transfer.as_ref().map(|transfer| {
            let (done, total) = (transfer.done(), transfer.total());
            if self.is_active() {
                // Near the end, what is done would round to the total.
                let [left, total] = [total - done, total].map(glib::format_size);
                format!("{left} of {total} left")
            } else {
                let [done, total] = [done, total].map(glib::format_size);
                format!("{done} of {total}")
            }
        });
        let skipped = self.progress.skipped();
        let skipped = (skipped > 0).then(|| format!("{skipped} skipped"));
        let parts = [copied, noting, uploaded, self.speed.clone(), skipped];
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }

    /// Works out how fast an import or upload goes at the moment.
    fn measure(&mut self) {
        let now = Instant::now();
        let is_moving = !self.progress.is_paused() || self.progress.is_pausing();
        let is_moving = is_moving && self.progress.outage.is_none();
        let progress = (self.is_active() && is_moving).then_some(&self.progress);
        let speed = progress.and_then(|progress| progress.speed(now));
        let left = progress.and_then(|progress| progress.time_left(now));
        self.speed = speed.map(|speed| format!("{}/s", glib::format_size(speed)));
        self.time_left = left.map(time_left);
    }

    fn stop_clock(&mut self) {
        if let Some(clock) = self.clock.take() {
            clock.remove();
        }
        self.speed = None;
        self.time_left = None;
    }

    /// Has the upload that is running try a file again, or starts a new one for it.
    fn retry_file(&mut self, path: PathBuf, sender: &ComponentSender<Self>) {
        match self.state {
            // Any row about it changes once the upload says so.
            State::Running => {
                let _ = sender.output(Output::Steer(sync::Command::Retry(path)));
            }
            State::Ended { .. } if self.can_retry => {
                self.progress.remove_failure(&path);
                self.update_failure_rows();
                let _ = sender.output(Output::RetryFile(path));
                if self.progress.failures.is_empty() && self.error().is_none() {
                    let _ = sender.output(Output::Dismiss);
                }
            }
            State::Stopping | State::Ended { .. } => {}
        }
    }

    /// Whether any file waits for another attempt.
    fn is_waiting(&self) -> bool {
        self.is_active() && !self.waiting.is_empty()
    }

    /// Tells the rows about failures whether they can be tried again, if that has changed.
    fn update_retries(&mut self) {
        let retries = match self.state {
            State::Running => Retries::Rejoining,
            State::Ended { .. } if self.can_retry => Retries::All,
            State::Stopping | State::Ended { .. } => Retries::None,
        };
        if self.retries != retries {
            self.retries = retries;
            self.failures.broadcast(retries);
        }
    }

    fn update_sending_rows(&mut self) {
        let uploads: Vec<_> = self.progress.sending().cloned().collect();
        if self.sending.iter().map(|row| &row.upload).eq(&uploads) {
            return;
        }
        // The rows change once this is dropped.
        let mut rows = self.sending.guard();
        for index in (0..rows.len()).rev() {
            let is_sent = |row: &SendingRow| uploads.iter().all(|one| one.path != row.upload.path);
            if rows.get(index).is_some_and(is_sent) {
                rows.remove(index);
            }
        }
        for upload in uploads {
            let index = rows.iter().position(|row| row.upload.path == upload.path);
            match index.and_then(|index| rows.get_mut(index)) {
                Some(row) => row.upload = upload,
                None => _ = rows.push_back(upload),
            }
        }
    }

    fn update_waiting_rows(&mut self) {
        let waiting = &self.progress.waiting;
        let is_paused = self.progress.is_paused();
        let mut rows = self.waiting.guard();
        for index in (0..rows.len()).rev() {
            if rows
                .get(index)
                .is_some_and(|row| !waiting.contains(&row.waiting))
            {
                rows.remove(index);
            }
        }
        for one in waiting {
            let seconds = WaitingRow::seconds_left(one);
            let index = rows.iter().position(|row| row.waiting == *one);
            match index {
                Some(index) => {
                    if rows
                        .get(index)
                        .is_some_and(|row| (row.seconds, row.is_paused) != (seconds, is_paused))
                        && let Some(row) = rows.get_mut(index)
                    {
                        row.seconds = seconds;
                        row.is_paused = is_paused;
                    }
                }
                None => _ = rows.push_back((one.clone(), is_paused)),
            }
        }
    }

    /// Removes the rows of files that are being tried again, and adds rows for new failures while there is room.
    fn update_failure_rows(&mut self) {
        let failures = &self.progress.failures;
        let shown = failures.len().min(MAX_FAILURE_ROWS);
        if self
            .failures
            .iter()
            .map(|row| &row.failure)
            .eq(&failures[..shown])
        {
            return;
        }
        let mut rows = self.failures.guard();
        // The rows are in the same order as the failures, so the first difference is a failure that has gone.
        let mut index = 0;
        while let Some(row) = rows.get(index) {
            if failures.get(index) == Some(&row.failure) {
                index += 1;
            } else {
                rows.remove(index);
            }
        }
        for failure in &failures[index..shown] {
            rows.push_back((failure.clone(), self.retries));
        }
    }

    fn hidden_failures(&self) -> usize {
        self.progress
            .failures
            .len()
            .saturating_sub(MAX_FAILURE_ROWS)
    }
}

/// How long the rest of a job will take that has done this much, from 0 to 1. `None` until there is enough to go by.
fn rest(elapsed: Duration, done: f64) -> Option<Duration> {
    if elapsed < Duration::from_secs(3) || done < 0.01 {
        return None;
    }
    Duration::try_from_secs_f64(elapsed.as_secs_f64() * (1.0 - done) / done).ok()
}

fn upload_counts(ready: usize, left_out: usize) -> Option<String> {
    (left_out > 0).then(|| format!("{ready} ready to upload · {left_out} left out of uploads"))
}

/// Says how long a job will take, as roughly as it is known.
fn time_left(left: Duration) -> String {
    let minutes = (left.as_secs() + 30) / 60;
    match minutes {
        0 => "Less than a minute left".to_owned(),
        1 => "About a minute left".to_owned(),
        2..90 => format!("About {minutes} minutes left"),
        _ => format!("About {} hours left", (minutes + 30) / 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancelled_import_is_not_shown_as_completed() {
        let summary = import::Summary::default();
        assert_eq!(Outcome::from(Ok(summary)), Outcome::Completed);
        let summary = import::Summary {
            is_cancelled: true,
            ..summary
        };
        assert_eq!(Outcome::from(Ok(summary)), Outcome::Cancelled);
    }

    #[test]
    fn says_what_is_left_out_of_uploads() {
        assert_eq!(upload_counts(9, 0), None);
        assert_eq!(
            upload_counts(4, 5).unwrap(),
            "4 ready to upload · 5 left out of uploads"
        );
    }

    #[test]
    fn works_out_the_rest_from_what_is_done() {
        let rest = |seconds, done| rest(Duration::from_secs(seconds), done);
        assert_eq!(rest(20, 0.25), Some(Duration::from_secs(60)));
        assert_eq!(rest(1, 0.25), None);
        assert_eq!(rest(20, 0.0), None);
    }

    #[test]
    fn says_roughly_how_long_it_will_take() {
        for (seconds, expected) in [
            (10, "Less than a minute left"),
            (80, "About a minute left"),
            (230, "About 4 minutes left"),
            (2 * 3600, "About 2 hours left"),
        ] {
            assert_eq!(time_left(Duration::from_secs(seconds)), expected);
        }
    }
}
