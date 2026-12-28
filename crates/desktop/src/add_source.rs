//! The dialog that names a new folder to import from.

use std::path::PathBuf;

use adw::prelude::*;
use picha_core::{
    database::Source,
    source::{self, Concern},
};
use relm4::{Component, ComponentParts, ComponentSender, RelmWidgetExt, adw, gtk};

pub struct AddSource {
    source: Source,
    concern: Option<Concern>,
}

pub struct Init {
    /// The folder that was chosen, with a suggested name.
    pub source: Source,
    /// `None` if it isn't known.
    pub import_folder: Option<PathBuf>,
}

#[derive(Debug)]
pub enum Input {
    NameChanged(String),
    Add,
}

#[derive(Debug)]
pub enum Output {
    /// Add this source. Nothing is sent if the dialog is cancelled.
    Add(Source),
}

#[relm4::component(pub)]
impl Component for AddSource {
    type Init = Init;
    type Input = Input;
    type Output = Output;
    type CommandOutput = ();

    view! {
        // A dialog drawn inside the window that opened it.
        adw::Dialog {
            set_title: "Add Source",
            set_content_width: 440,

            // Keeps bars fixed at the top or bottom, with the content between them.
            #[wrap(Some)]
            set_child = &adw::ToolbarView {
                // The title bar, with room for buttons at either end.
                add_top_bar = &adw::HeaderBar {
                    set_show_start_title_buttons: false,
                    set_show_end_title_buttons: false,

                    pack_start = &gtk::Button {
                        set_label: "Cancel",
                        connect_clicked[root] => move |_| {
                            root.close();
                        },
                    },

                    pack_end = &gtk::Button {
                        set_label: if model.concern.is_some() { "Add Anyway" } else { "Add" },
                        set_class_active: ("suggested-action", model.concern.is_none()),
                        #[watch]
                        set_sensitive: model.can_add(),
                        connect_clicked => Input::Add,
                    },
                },

                // A titled list of rows, drawn as one rounded box.
                adw::PreferencesGroup {
                    set_margin_all: 24,

                    // A list row with a title and subtitle, and room for widgets at either end.
                    adw::ActionRow {
                        // Otherwise an `&` in the folder's name would be read as markup.
                        set_use_markup: false,
                        set_title: "Folder",
                        set_subtitle: &model.source.folder.display().to_string(),
                    },

                    adw::ActionRow {
                        set_title: model.concern.map_or("", concern_title),
                        set_subtitle: model.concern.map_or("", concern_text),
                        set_visible: model.concern.is_some(),

                        add_prefix = &gtk::Image {
                            set_icon_name: Some("dialog-warning-symbolic"),
                            add_css_class: "warning",
                        },
                    },

                    // A list row that is a text field, with its title as the label.
                    adw::EntryRow {
                        set_title: "Name",
                        set_text: &model.source.name,
                        connect_changed[sender] => move |row| {
                            sender.input(Input::NameChanged(row.text().into()));
                        },
                        connect_entry_activated => Input::Add,
                    },
                },
            },
        }
    }

    fn init(
        Init {
            source,
            import_folder,
        }: Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let concern = source::find_concern(&source.folder, import_folder.as_deref());
        let model = AddSource { source, concern };
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::NameChanged(name) => self.source.name = name,
            // Pressing Enter gets here even while the button is disabled.
            Input::Add if self.can_add() => {
                let source = Source {
                    name: self.source.name.trim().to_owned(),
                    folder: self.source.folder.clone(),
                };
                // Only fails if the window has been closed.
                let _ = sender.output(Output::Add(source));
                root.close();
            }
            Input::Add => {}
        }
    }
}

fn concern_title(concern: Concern) -> &'static str {
    match concern {
        Concern::Overlap => "Can’t Be Imported From",
        Concern::Shared => "Not Just for Photos",
    }
}

fn concern_text(concern: Concern) -> &'static str {
    match concern {
        Concern::Overlap => {
            "Picha can’t import from a folder that contains the import folder, or is inside it. Choose another one, or \
             change the import folder in the preferences."
        }
        Concern::Shared => {
            "Picha would import every photo and video in it and in its folders, including those from other apps. A folder \
             with only what you want to import is better."
        }
    }
}

impl AddSource {
    fn can_add(&self) -> bool {
        !self.source.name.trim().is_empty()
    }
}
