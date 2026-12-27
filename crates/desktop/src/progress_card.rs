//! A card that shows how far an import has got, with the files that failed below it.

use adw::prelude::*;
use picha_core::import::{ImportError, ImportEvent, Summary};
use relm4::{
    Component, ComponentParts, ComponentSender, FactorySender, RelmWidgetExt, adw, gtk,
    prelude::{DynamicIndex, FactoryComponent, FactoryVecDeque},
};

use crate::progress::{Failure, Progress};

/// Every row is a set of widgets that stays in memory, and a card that is pulled out can fail thousands of files.
const MAX_FAILURE_ROWS: usize = 100;

pub struct ProgressCard {
    progress: Progress,
    state: State,
    /// The rows for the first failures in `progress`.
    failures: FactoryVecDeque<FailureRow>,
}

#[derive(Debug, PartialEq, Eq)]
enum State {
    Running,
    /// Cancel was clicked, but the files in progress are finished first.
    Stopping,
    Finished,
    Cancelled,
    /// The whole import stopped, for this reason.
    Failed(String),
}

#[derive(Debug)]
pub enum Input {
    /// A new import has started, so everything about the last one goes.
    Started,
    Import(ImportEvent),
    Finished(Result<Summary, ImportError>),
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
    type Init = ();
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
                        set_visible: matches!(model.state, State::Failed(_)),
                        #[watch]
                        set_label: if let State::Failed(reason) = &model.state { reason } else { "" },
                    },

                    gtk::Label {
                        set_xalign: 0.0,
                        add_css_class: "caption",
                        add_css_class: "dim-label",
                        #[watch]
                        set_label: &model.progress.import_counts(),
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
        (): Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = ProgressCard {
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
            Input::Import(event) => {
                let before = self.progress.percent();
                self.progress.apply_import(event);
                let percent = self.progress.percent();
                if percent != before {
                    let _ = sender.output(Output::Percent(percent));
                }
                self.add_failure_rows();
            }
            Input::Finished(result) => self.state = finished_state(result),
            Input::Cancel => {
                // The import may have finished just before the click arrived.
                if self.state == State::Running {
                    self.state = State::Stopping;
                    let _ = sender.output(Output::Cancel);
                }
            }
        }
    }
}

impl ProgressCard {
    /// Whether the import is still running.
    fn is_active(&self) -> bool {
        matches!(self.state, State::Running | State::Stopping)
    }

    fn title(&self) -> &str {
        match self.state {
            State::Running | State::Stopping => &self.progress.status,
            State::Finished => "Import finished",
            State::Cancelled => "Import cancelled",
            State::Failed(_) => "Import stopped",
        }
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

fn finished_state(result: Result<Summary, ImportError>) -> State {
    match result {
        Ok(summary) if summary.is_cancelled => State::Cancelled,
        Ok(_) => State::Finished,
        Err(error) => State::Failed(format!("{:#}", anyhow::Error::from(error))),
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
    fn a_cancelled_import_is_not_shown_as_finished() {
        let summary = Summary::default();
        assert_eq!(finished_state(Ok(summary)), State::Finished);
        let summary = Summary {
            is_cancelled: true,
            ..summary
        };
        assert_eq!(finished_state(Ok(summary)), State::Cancelled);
    }
}
