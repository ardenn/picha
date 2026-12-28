//! The page with the changes to metadata, where each can be undone.

mod entry;

use adw::prelude::*;
use picha_core::database::{Database, DatabaseError, EditBatch};
use relm4::{
    Component, ComponentParts, ComponentSender, RelmWidgetExt, adw, gtk, prelude::FactoryVecDeque,
};

use self::entry::HistoryEntry;
use crate::toast;

/// Every row is a set of widgets that stays in memory.
const MAX_ENTRIES: usize = 100;

pub struct History {
    /// The latest changes, newest first.
    batches: Vec<EditBatch>,
    /// Holds a row for each of `batches`.
    rows: FactoryVecDeque<HistoryEntry>,
    /// Whether a job is running. There is only ever one at a time.
    is_busy: bool,
}

#[derive(Debug)]
pub enum Input {
    /// Something may have been changed, undone or uploaded.
    Reload,
    /// A job has started or ended.
    Busy(bool),
    Undo(EditBatch),
}

#[derive(Debug)]
pub enum Output {
    /// Undo this change to metadata.
    Undo { batch: i64, description: String },
}

#[relm4::component(pub)]
impl Component for History {
    type Init = ();
    type Input = Input;
    type Output = Output;
    type CommandOutput = Result<Vec<EditBatch>, DatabaseError>;

    view! {
        // Keeps bars fixed at the top or bottom, with the content between them.
        adw::ToolbarView {
            add_top_bar = &adw::HeaderBar {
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
                    set_title: "No Changes Yet",
                    set_description: Some(
                        "When you correct the time or location of photos and videos, you can undo it here."
                    ),
                    #[watch]
                    set_visible: model.batches.is_empty(),
                },

                // Adds scroll bars when its content is too big.
                gtk::ScrolledWindow {
                    set_hexpand: true,
                    set_hscrollbar_policy: gtk::PolicyType::Never,
                    #[watch]
                    set_visible: !model.batches.is_empty(),

                    // Limits how wide its content gets, and centres it when there is more room.
                    adw::Clamp {
                        set_margin_horizontal: 12,
                        set_margin_vertical: 24,

                        // A titled list of rows, drawn as one rounded box.
                        #[local_ref]
                        rows -> adw::PreferencesGroup {
                            set_title: "Metadata Changes",
                            set_description: Some(
                                "Undo the newest first if several are about the same files. Once a file is uploaded, \
                                 its changes can't be undone."
                            ),
                            #[watch]
                            set_sensitive: !model.is_busy,
                        },
                    },
                },
            },
        }
    }

    fn init((): (), root: Self::Root, sender: ComponentSender<Self>) -> ComponentParts<Self> {
        let model = History {
            batches: Vec::new(),
            rows: FactoryVecDeque::builder()
                .launch(adw::PreferencesGroup::default())
                .forward(sender.input_sender(), |entry::Output::Undo(batch)| {
                    Input::Undo(batch)
                }),
            is_busy: false,
        };
        let rows = model.rows.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::Reload => sender.spawn_oneshot_command(load),
            Input::Busy(is_busy) => self.is_busy = is_busy,
            Input::Undo(batch) => {
                // Only fails if the window has been closed.
                let _ = sender.output(Output::Undo {
                    batch: batch.id,
                    description: batch.description,
                });
            }
        }
    }

    fn update_cmd(
        &mut self,
        loaded: Self::CommandOutput,
        _sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        match loaded {
            Ok(mut batches) => {
                batches.truncate(MAX_ENTRIES);
                self.show(batches);
            }
            Err(error) => toast::show_error(error),
        }
    }
}

impl History {
    fn show(&mut self, batches: Vec<EditBatch>) {
        // Keeps the rows, and with them how far the page was scrolled.
        if batches == self.batches {
            return;
        }
        self.rows.guard().clear();
        self.rows.extend(batches.iter().cloned());
        self.batches = batches;
    }
}

fn load() -> Result<Vec<EditBatch>, DatabaseError> {
    Database::open_default()?.edit_history()
}

#[cfg(test)]
mod tests {
    use picha_core::database::EditState;
    use relm4::ComponentController;

    use super::*;

    /// Makes the page without opening it.
    #[test]
    #[ignore = "needs a desktop"]
    fn shows_the_latest_state_of_each_change() {
        adw::init().unwrap();
        let page = History::builder().launch(()).detach();
        let batch = |id, state| EditBatch {
            id,
            description: "Geotag".to_owned(),
            created_at: "2026-12-28T10:09:00Z".parse().unwrap(),
            files: 4,
            state,
        };
        let mut parts = page.state().get_mut();
        parts.model.show(vec![batch(1, EditState::InPlace)]);
        assert_eq!(parts.model.rows.len(), 1);
        parts.model.show(vec![
            batch(2, EditState::InPlace),
            batch(1, EditState::Undone),
        ]);
        assert_eq!(parts.model.rows.len(), 2);
        assert_eq!(parts.model.batches[1].state, EditState::Undone);
    }
}
