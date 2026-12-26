//! The preferences dialog. Each change is saved as soon as it is made.

use std::path::{Path, PathBuf};

use adw::prelude::*;
use picha_core::{
    config::{self, Config, ConfigError},
    database::{DatabaseError, Source},
};
use relm4::{
    Component, ComponentParts, ComponentSender, FactorySender, adw, gtk,
    prelude::{DynamicIndex, FactoryComponent, FactoryVecDeque},
};

use crate::{folder_chooser::choose_folder, sources::open_database};

pub struct Preferences {
    import_folder: Option<PathBuf>,
    sources: FactoryVecDeque<SourceEntry>,
}

/// What the dialog shows when it opens.
pub struct Settings {
    /// `None` if the settings can't be read.
    pub import_folder: Option<PathBuf>,
    pub sources: Vec<Source>,
}

#[derive(Debug)]
pub enum Input {
    ChooseFolder,
    FolderChosen(PathBuf),
    Rename(Source),
    AskToRemove(Source),
    Remove(Source),
}

/// What was changed and saved.
#[derive(Debug)]
pub enum Output {
    ImportFolder(PathBuf),
    Sources,
}

#[relm4::component(pub)]
impl Component for Preferences {
    type Init = Settings;
    type Input = Input;
    type Output = Output;
    type CommandOutput = ();

    view! {
        adw::PreferencesDialog {
            set_title: "Preferences",

            add = &adw::PreferencesPage {
                adw::PreferencesGroup {
                    set_title: "Import Folder",
                    set_description: Some(
                        "Sync uploads everything in this folder. If you change it, files that are already imported stay \
                         in the old one."
                    ),

                    adw::ActionRow {
                        // Otherwise an `&` in the folder's name would be read as markup.
                        set_use_markup: false,
                        #[watch]
                        set_title: &model.folder_name(),

                        add_suffix = &gtk::Button {
                            set_label: "Choose…",
                            set_valign: gtk::Align::Center,
                            connect_clicked => Input::ChooseFolder,
                        },
                    },
                },

                #[local_ref]
                sources_group -> adw::PreferencesGroup {
                    set_title: "Import From",
                    #[watch]
                    set_visible: !model.sources.is_empty(),
                },
            },
        }
    }

    fn init(
        settings: Settings,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let mut sources: FactoryVecDeque<SourceEntry> = FactoryVecDeque::builder()
            .launch(adw::PreferencesGroup::default())
            .forward(sender.input_sender(), |output| match output {
                EntryOutput::Rename(source) => Input::Rename(source),
                EntryOutput::Remove(source) => Input::AskToRemove(source),
            });
        sources.extend(settings.sources);
        let model = Preferences {
            import_folder: settings.import_folder,
            sources,
        };
        let sources_group = model.sources.widget();
        let widgets: PreferencesWidgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::ChooseFolder => {
                let window = root.root().and_downcast::<gtk::Window>();
                choose_folder("Choose the Import Folder", window.as_ref(), move |folder| {
                    sender.input(Input::FolderChosen(folder));
                });
            }
            Input::FolderChosen(folder) => {
                let saved =
                    config::default_path().and_then(|path| save_import_folder(&path, &folder));
                if show_error(root, saved) {
                    self.import_folder = Some(folder.clone());
                    // Only fails if the window has been closed.
                    let _ = sender.output(Output::ImportFolder(folder));
                }
            }
            Input::Rename(source) => {
                if show_error(root, rename(&source)) {
                    let _ = sender.output(Output::Sources);
                }
            }
            Input::AskToRemove(source) => ask_to_remove(source, root, sender),
            Input::Remove(source) => {
                if show_error(root, remove(&source)) {
                    self.remove_entry(&source.folder);
                    let _ = sender.output(Output::Sources);
                }
            }
        }
    }
}

impl Preferences {
    fn folder_name(&self) -> String {
        match &self.import_folder {
            Some(folder) => folder.display().to_string(),
            None => "Not available".to_owned(),
        }
    }

    fn remove_entry(&mut self, folder: &Path) {
        let index = self
            .sources
            .iter()
            .position(|entry| entry.source.folder == folder);
        if let Some(index) = index {
            self.sources.guard().remove(index);
        }
    }
}

/// A source whose name can be edited.
#[derive(Debug)]
struct SourceEntry {
    source: Source,
}

#[derive(Debug)]
enum EntryOutput {
    /// The source, with its new name.
    Rename(Source),
    Remove(Source),
}

#[relm4::factory]
impl FactoryComponent for SourceEntry {
    type Init = Source;
    type Input = ();
    type Output = EntryOutput;
    type CommandOutput = ();
    type ParentWidget = adw::PreferencesGroup;

    view! {
        adw::EntryRow {
            set_use_markup: false,
            set_title: &self.source.folder.display().to_string(),
            set_text: &self.source.name,
            // Shows a tick after an edit. The name is only saved when that or Enter is pressed.
            set_show_apply_button: true,
            connect_apply[sender, source = self.source.clone()] => move |row| {
                let name = row.text().trim().to_owned();
                if name.is_empty() {
                    row.set_text(&source.name);
                    return;
                }
                let folder = source.folder.clone();
                // Only fails if the dialog has been closed.
                let _ = sender.output(EntryOutput::Rename(Source { name, folder }));
            },

            add_suffix = &gtk::Button {
                set_icon_name: "user-trash-symbolic",
                set_tooltip_text: Some("Remove"),
                set_valign: gtk::Align::Center,
                add_css_class: "flat",
                connect_clicked[sender, source = self.source.clone()] => move |_| {
                    let _ = sender.output(EntryOutput::Remove(source.clone()));
                },
            },
        }
    }

    fn init_model(source: Source, _index: &DynamicIndex, _sender: FactorySender<Self>) -> Self {
        Self { source }
    }
}

fn ask_to_remove(
    source: Source,
    dialog: &adw::PreferencesDialog,
    sender: ComponentSender<Preferences>,
) {
    let question = adw::AlertDialog::new(
        Some(&format!("Remove “{}”?", source.name)),
        Some("Its files stay where they are, and so does everything you have imported from it."),
    );
    question.add_responses(&[("cancel", "Cancel"), ("remove", "Remove")]);
    question.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    question.connect_response(Some("remove"), move |_, _| {
        sender.input(Input::Remove(source.clone()));
    });
    question.present(Some(dialog));
}

/// Returns whether it worked. If it didn't, the dialog shows why.
fn show_error<E: Into<anyhow::Error>>(
    dialog: &adw::PreferencesDialog,
    result: Result<(), E>,
) -> bool {
    let Err(error) = result else {
        return true;
    };
    let toast = adw::Toast::builder()
        .title(format!("{:#}", error.into()))
        .use_markup(false)
        .build();
    dialog.add_toast(toast);
    false
}

/// Reads the settings again first, so that nothing changed since is lost.
fn save_import_folder(config_path: &Path, folder: &Path) -> Result<(), ConfigError> {
    let mut config = Config::load(config_path)?;
    config.import.folder = Some(folder.to_owned());
    config.save(config_path)
}

fn rename(source: &Source) -> Result<(), DatabaseError> {
    open_database()?.rename_source(&source.folder, &source.name)
}

fn remove(source: &Source) -> Result<(), DatabaseError> {
    open_database()?.remove_source(&source.folder)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn saving_the_import_folder_keeps_the_other_settings() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        let text = "default = \"home\"\n[servers.home]\nname = \"Home\"\nurl = \"http://home\"\n";
        fs::write(&path, text).unwrap();
        let mut expected = Config::load(&path).unwrap();
        expected.import.folder = Some("/photos".into());

        save_import_folder(&path, Path::new("/photos")).unwrap();

        assert_eq!(Config::load(&path).unwrap(), expected);
    }

    #[test]
    fn settings_that_cannot_be_read_are_not_replaced() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("config.toml");
        fs::write(&path, "not valid").unwrap();

        assert!(save_import_folder(&path, Path::new("/photos")).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "not valid");
    }
}
