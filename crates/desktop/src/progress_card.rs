//! A card that shows how far an import or a sync has got, with the files that failed below it.

use adw::prelude::*;
use picha_core::{
    import::{self, ImportError, ImportEvent},
    sync::{self, SyncError, SyncEvent},
};
use relm4::{
    Component, ComponentParts, ComponentSender, FactorySender, RelmWidgetExt, adw, gtk,
    prelude::{DynamicIndex, FactoryComponent, FactoryVecDeque},
};

use crate::progress::{Failure, Progress};

/// Every row is a set of widgets that stays in memory, and a card that is pulled out can fail thousands of files.
const MAX_FAILURE_ROWS: usize = 100;

/// What a card is about, which decides its words.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Import,
    Sync,
}

pub struct ProgressCard {
    kind: Kind,
    progress: Progress,
    state: State,
    /// The rows for the first failures in `progress`.
    failures: FactoryVecDeque<FailureRow>,
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Running,
    /// Cancel was clicked. An import still finishes the files in progress.
    Stopping,
    Ended(Outcome),
}

/// How a job ended.
#[derive(Debug, PartialEq, Eq)]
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
        Self::Failed(format!("{:#}", error.into()))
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

#[derive(Debug)]
pub enum Input {
    /// A new job has started, so everything about the last one goes.
    Started,
    Import(ImportEvent),
    Sync(SyncEvent),
    Ended(Outcome),
    /// The button was clicked.
    Cancel,
}

#[derive(Debug)]
pub enum Output {
    Cancel,
    /// The percentage has changed.
    Percent(u8),
    /// The card isn't needed any more.
    Close,
}

#[relm4::component(pub)]
impl Component for ProgressCard {
    type Init = Kind;
    type Input = Input;
    type Output = Output;
    type CommandOutput = ();

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_spacing: 12,

            gtk::Box {
                // Draws a rounded box with a background. It adds no space inside.
                add_css_class: "card",

                gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,
                    set_spacing: 10,
                    set_margin_all: 16,

                    gtk::Box {
                        set_spacing: 12,

                        gtk::Label {
                            add_css_class: "heading",
                            #[watch]
                            set_label: model.title(),
                        },

                        gtk::Label {
                            set_hexpand: true,
                            set_xalign: 1.0,
                            set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                            add_css_class: "caption",
                            add_css_class: "dim-label",
                            #[watch]
                            set_label: if model.is_active() { &model.progress.file } else { "" },
                        },

                        gtk::Button {
                            #[watch]
                            set_visible: model.is_active(),
                            #[watch]
                            set_sensitive: model.state == State::Running,
                            #[watch]
                            set_label: if model.state == State::Stopping { "Stopping…" } else { "Cancel" },
                            connect_clicked => Input::Cancel,
                        },

                        gtk::Button {
                            set_icon_name: "window-close-symbolic",
                            set_tooltip_text: Some("Close"),
                            add_css_class: "flat",
                            #[watch]
                            set_visible: !model.is_active(),
                            connect_clicked[sender] => move |_| {
                                // Only fails if the window has been closed.
                                let _ = sender.output(Output::Close);
                            },
                        },
                    },

                    gtk::ProgressBar {
                        #[watch]
                        set_visible: model.is_active(),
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
                        set_label: &model.counts(),
                    },
                },
            },

            #[local_ref]
            failures -> adw::PreferencesGroup {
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
        }
    }

    fn init(
        kind: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = ProgressCard {
            kind,
            progress: Progress::default(),
            state: State::Running,
            failures: FactoryVecDeque::builder()
                .launch(adw::PreferencesGroup::default())
                .detach(),
        };
        let failures = model.failures.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::Started => {
                self.progress = Progress::default();
                self.progress.status = "Looking for files…".into();
                self.state = State::Running;
                self.failures.guard().clear();
            }
            Input::Import(event) => self.advance(&sender, |progress| progress.apply_import(event)),
            Input::Sync(event) => self.advance(&sender, |progress| progress.apply_sync(event)),
            Input::Ended(outcome) => self.state = State::Ended(outcome),
            Input::Cancel => {
                // The job may have ended just before the click arrived.
                if self.state == State::Running {
                    self.state = State::Stopping;
                    let _ = sender.output(Output::Cancel);
                }
            }
        }
    }
}

impl ProgressCard {
    /// Applies an event to the progress, then shows and reports what it changed.
    fn advance(&mut self, sender: &ComponentSender<Self>, apply: impl FnOnce(&mut Progress)) {
        let before = self.progress.percent();
        apply(&mut self.progress);
        let percent = self.progress.percent();
        if percent != before {
            // Only fails if the window has been closed.
            let _ = sender.output(Output::Percent(percent));
        }
        self.add_failure_rows();
    }

    /// Whether the job is still running.
    fn is_active(&self) -> bool {
        matches!(self.state, State::Running | State::Stopping)
    }

    fn title(&self) -> &str {
        let State::Ended(outcome) = &self.state else {
            return &self.progress.status;
        };
        match (self.kind, outcome) {
            (Kind::Import, Outcome::Completed) => "Import complete",
            (Kind::Import, Outcome::Cancelled) => "Import cancelled",
            (Kind::Import, Outcome::Failed(_)) => "Import stopped",
            (Kind::Sync, Outcome::Completed) => "Sync complete",
            (Kind::Sync, Outcome::Cancelled) => "Sync cancelled",
            (Kind::Sync, Outcome::Failed(_)) => "Sync stopped",
        }
    }

    /// Why the whole job stopped, if it did.
    fn error(&self) -> Option<&str> {
        match &self.state {
            State::Ended(Outcome::Failed(reason)) => Some(reason),
            _ => None,
        }
    }

    fn counts(&self) -> String {
        self.progress.counts(match self.kind {
            Kind::Import => "imported",
            Kind::Sync => "uploaded",
        })
    }

    /// Adds rows for the failures that don't have one yet, while there is room.
    fn add_failure_rows(&mut self) {
        let shown = self.failures.len();
        let new = self.progress.failures.iter().take(MAX_FAILURE_ROWS);
        for failure in new.skip(shown) {
            self.failures.guard().push_back(failure.clone());
        }
    }

    fn hidden_failures(&self) -> usize {
        self.progress
            .failures
            .len()
            .saturating_sub(MAX_FAILURE_ROWS)
    }
}

/// A file that failed, and why.
struct FailureRow {
    failure: Failure,
}

#[relm4::factory]
impl FactoryComponent for FailureRow {
    type Init = Failure;
    type Input = ();
    type Output = ();
    type CommandOutput = ();
    type ParentWidget = adw::PreferencesGroup;

    view! {
        // A list row with a title and subtitle, and room for widgets at either end.
        adw::ActionRow {
            // Otherwise an `&` in a name would be read as markup.
            set_use_markup: false,
            set_title: &self.failure.name,
            set_subtitle: &self.failure.reason,
            set_subtitle_selectable: true,

            add_prefix = &gtk::Image {
                set_icon_name: Some("dialog-warning-symbolic"),
                add_css_class: "error",
            },
        }
    }

    fn init_model(failure: Failure, _index: &DynamicIndex, _sender: FactorySender<Self>) -> Self {
        Self { failure }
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
}
