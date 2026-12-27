//! The page for uploading the import folder to Immich.

use adw::prelude::*;
use picha_core::sync::{Summary, SyncError, SyncEvent};
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, RelmWidgetExt,
    adw, gtk,
};

use crate::progress_card::{self, ProgressCard};

pub struct UploadsPage {
    /// The name of the server to upload to. `None` while there is none that can be used.
    server: Option<String>,
    can_sync: bool,
    /// About the sync that is running, or the last one.
    card: Controller<ProgressCard>,
    /// Whether there is a sync for the card to show.
    shows_card: bool,
}

#[derive(Debug)]
pub enum Input {
    Show {
        /// Whether a sync could be started now.
        can_sync: bool,
        server: Option<String>,
    },
    /// A sync has started.
    Started,
    SyncEvent(SyncEvent),
    Ended(Result<Summary, SyncError>),
    /// Forget about the last sync.
    Clear,
    Card(progress_card::Output),
}

#[derive(Debug)]
pub enum Output {
    Sync,
    /// Stop the sync that is running.
    Cancel,
    /// How far the sync has got.
    Percent(u8),
}

#[relm4::component(pub)]
impl Component for UploadsPage {
    type Init = ();
    type Input = Input;
    type Output = Output;
    type CommandOutput = ();

    view! {
        // Keeps bars fixed at the top or bottom, with the content between them.
        adw::ToolbarView {
            // The title bar, with room for buttons at either end.
            add_top_bar = &adw::HeaderBar {
                // A title with a smaller line below it.
                #[wrap(Some)]
                set_title_widget = &adw::WindowTitle {
                    set_title: "Uploads",
                    #[watch]
                    set_subtitle: model.server.as_deref().unwrap_or_default(),
                },

                pack_end = &gtk::Button {
                    set_label: "Sync",
                    set_tooltip_text: Some("Upload what Immich doesn't have yet"),
                    add_css_class: "suggested-action",
                    #[watch]
                    set_sensitive: model.can_sync,
                    connect_clicked[sender] => move |_| {
                        // Only fails if the window has been closed.
                        let _ = sender.output(Output::Sync);
                    },
                },
            },

            // The bars leave room for a single widget, so both ways to fill the page go in a box.
            gtk::Box {
                // A centred icon, title and description that fill the page.
                adw::StatusPage {
                    set_hexpand: true,
                    #[watch]
                    set_visible: !model.shows_card,
                    set_icon_name: Some("document-send-symbolic"),
                    #[watch]
                    set_title: if model.server.is_some() { "Ready to Sync" } else { "Not Connected" },
                    #[watch]
                    set_description: Some(if model.server.is_some() {
                        "Photos and videos that Immich doesn't have yet are uploaded. Nothing is changed or deleted."
                    } else {
                        "There is no server to upload to at the moment."
                    }),
                },

                // Adds scroll bars when its content is too big.
                gtk::ScrolledWindow {
                    set_hscrollbar_policy: gtk::PolicyType::Never,
                    set_hexpand: true,
                    #[watch]
                    set_visible: model.shows_card,

                    // Limits how wide its content gets, and centres it when there is more room.
                    adw::Clamp {
                        set_maximum_size: 720,

                        #[local_ref]
                        card -> gtk::Box {
                            set_margin_all: 24,
                        },
                    },
                },
            },
        }
    }

    fn init(
        (): Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = UploadsPage {
            server: None,
            can_sync: false,
            card: ProgressCard::builder()
                .launch(progress_card::Kind::Sync)
                .forward(sender.input_sender(), Input::Card),
            shows_card: false,
        };
        let card = model.card.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::Show { can_sync, server } => {
                self.can_sync = can_sync;
                self.server = server;
            }
            Input::Started => {
                self.shows_card = true;
                self.card.emit(progress_card::Input::Started);
            }
            Input::SyncEvent(event) => self.card.emit(progress_card::Input::Sync(event)),
            Input::Ended(result) => self.card.emit(progress_card::Input::Ended(result.into())),
            Input::Clear | Input::Card(progress_card::Output::Close) => self.shows_card = false,
            Input::Card(progress_card::Output::Cancel) => {
                // Only fails if the window has been closed.
                let _ = sender.output(Output::Cancel);
            }
            Input::Card(progress_card::Output::Percent(percent)) => {
                let _ = sender.output(Output::Percent(percent));
            }
        }
    }
}
