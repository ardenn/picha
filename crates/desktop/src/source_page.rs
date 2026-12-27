//! The page of a folder to import from.

use std::path::{Path, PathBuf};

use adw::{glib, prelude::*};
use picha_core::{
    database::Source,
    import::{ImportError, ImportEvent, Summary},
};
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, RelmWidgetExt,
    adw, gtk,
};

use crate::{
    progress_card::{self, ProgressCard},
    sources::SourceRow,
};

pub struct SourcePage {
    /// `None` until a source is chosen.
    row: Option<SourceRow>,
    /// Where files are imported to. `None` if the settings can't be read.
    import_folder: Option<PathBuf>,
    /// About the import that is running, or the last one.
    card: Controller<ProgressCard>,
    /// The folder of the source that the card is about. `None` if there is nothing to show.
    card_folder: Option<PathBuf>,
}

#[derive(Debug)]
pub enum Input {
    Show {
        row: SourceRow,
        import_folder: Option<PathBuf>,
    },
    /// The button was clicked.
    Import,
    /// An import from the source with this folder has started.
    Started(PathBuf),
    ImportEvent(ImportEvent),
    Ended(Result<Summary, ImportError>),
    Card(progress_card::Output),
}

#[derive(Debug)]
pub enum Output {
    /// Import from this source.
    Import(Source),
    /// Stop the import that is running.
    Cancel,
    /// How far the import has got.
    Percent(u8),
}

#[relm4::component(pub)]
impl Component for SourcePage {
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
                    #[watch]
                    set_title: model.name(),
                    #[watch]
                    set_subtitle: &model.folder(),
                },

                pack_end = &gtk::Button {
                    set_label: "Import",
                    add_css_class: "suggested-action",
                    #[watch]
                    set_sensitive: model.can_import(),
                    connect_clicked => Input::Import,
                },
            },

            // The bars leave room for a single widget, so both ways to fill the page go in a box.
            gtk::Box {
                // A centred icon, title and description that fill the page.
                adw::StatusPage {
                    set_hexpand: true,
                    #[watch]
                    set_visible: !model.shows_card(),
                    #[watch]
                    set_icon_name: Some(model.icon()),
                    #[watch]
                    set_title: model.state(),
                    #[watch]
                    set_description: Some(&model.description()),
                },

                // Adds scroll bars when its content is too big.
                gtk::ScrolledWindow {
                    set_hscrollbar_policy: gtk::PolicyType::Never,
                    set_hexpand: true,
                    #[watch]
                    set_visible: model.shows_card(),

                    // Limits how wide its content gets, and centres it when there is more room.
                    adw::Clamp {
                        set_maximum_size: 720,

                        gtk::Box {
                            set_orientation: gtk::Orientation::Vertical,
                            set_spacing: 24,
                            set_margin_all: 24,

                            #[local_ref]
                            card -> gtk::Box {},

                            // A titled list of rows, drawn as one rounded box.
                            adw::PreferencesGroup {
                                set_title: "Goes To",

                                // A list row with a title and subtitle, and room for widgets at either end.
                                adw::ActionRow {
                                    set_use_markup: false,
                                    #[watch]
                                    set_title: &model.destination(),
                                    add_prefix = &gtk::Image {
                                        set_icon_name: Some("folder-symbolic"),
                                    },
                                },
                            },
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
        let model = SourcePage {
            row: None,
            import_folder: None,
            card: ProgressCard::builder()
                .launch(progress_card::Kind::Import)
                .forward(sender.input_sender(), Input::Card),
            card_folder: None,
        };
        let card = model.card.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::Show { row, import_folder } => {
                self.row = Some(row);
                self.import_folder = import_folder;
            }
            Input::Import => {
                if let Some(row) = &self.row {
                    // Only fails if the window has been closed.
                    let _ = sender.output(Output::Import(row.source.clone()));
                }
            }
            Input::Started(folder) => {
                self.card_folder = Some(folder);
                self.card.emit(progress_card::Input::Started);
            }
            Input::ImportEvent(event) => self.card.emit(progress_card::Input::Import(event)),
            Input::Ended(result) => self.card.emit(progress_card::Input::Ended(result.into())),
            Input::Card(progress_card::Output::Cancel) => {
                let _ = sender.output(Output::Cancel);
            }
            Input::Card(progress_card::Output::Percent(percent)) => {
                let _ = sender.output(Output::Percent(percent));
            }
            Input::Card(progress_card::Output::Close) => self.card_folder = None,
        }
    }
}

impl SourcePage {
    fn name(&self) -> &str {
        self.row.as_ref().map_or("", |row| &row.source.name)
    }

    fn folder(&self) -> String {
        self.row
            .as_ref()
            .map(|row| short_path(&row.source.folder, &glib::home_dir()))
            .unwrap_or_default()
    }

    fn is_available(&self) -> bool {
        self.row.as_ref().is_some_and(|row| row.is_available)
    }

    /// Whether the card is about the source that is shown.
    fn shows_card(&self) -> bool {
        let folder = self.row.as_ref().map(|row| &row.source.folder);
        folder.is_some() && folder == self.card_folder.as_ref()
    }

    fn destination(&self) -> String {
        self.import_folder
            .as_ref()
            .map(|folder| short_path(folder, &glib::home_dir()))
            .unwrap_or_default()
    }

    fn can_import(&self) -> bool {
        self.import_folder.is_some() && self.row.as_ref().is_some_and(is_ready)
    }

    fn icon(&self) -> &'static str {
        if self.is_available() {
            "folder-download-symbolic"
        } else {
            "folder-symbolic"
        }
    }

    fn state(&self) -> &'static str {
        if self.is_available() {
            "Ready to Import"
        } else {
            "Not Connected"
        }
    }

    fn description(&self) -> String {
        if !self.is_available() {
            return "Connect it to import from it.".to_owned();
        }
        if self.import_folder.is_none() {
            return "There is no folder to import to. Choose one in the preferences.".to_owned();
        }
        // The description can have markup, so an `&` in the folder's name has to be escaped.
        let import_folder = glib::markup_escape_text(&self.destination());
        format!(
            "New photos and videos are copied to {import_folder}. The originals stay as they are."
        )
    }
}

/// Whether the source is there, and nothing else is running.
fn is_ready(row: &SourceRow) -> bool {
    row.is_available && row.job.is_none()
}

/// Writes a path as people do, with `~` for the home folder.
fn short_path(path: &Path, home: &Path) -> String {
    match path.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_paths_in_the_home_folder() {
        let short = |path| short_path(Path::new(path), Path::new("/home/me"));
        assert_eq!(short("/home/me/Pictures"), "~/Pictures");
        assert_eq!(short("/home/me"), "~");
        assert_eq!(short("/home/meg/Pictures"), "/home/meg/Pictures");
        assert_eq!(short("/run/media/me/disk"), "/run/media/me/disk");
    }

    #[test]
    fn only_imports_from_a_source_that_is_there_while_idle() {
        let row = SourceRow {
            source: Source::from_folder("/card".into()),
            is_available: true,
            job: None,
            percent: 0,
        };
        assert!(is_ready(&row));
        let missing = SourceRow {
            is_available: false,
            ..row.clone()
        };
        assert!(!is_ready(&missing));
        let busy = SourceRow {
            job: Some(crate::app::Job::Sync),
            ..row
        };
        assert!(!is_ready(&busy));
    }
}
