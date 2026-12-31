//! The preferences dialog. Each change is saved as soon as it is made.

mod geotagging;
mod server_entry;
mod source_entry;

use std::path::{Path, PathBuf};

use adw::prelude::*;
use picha_core::{
    ServerId,
    config::{self, Config, ConfigError, ServerConfig, UploadConfig},
    connection::Connection,
    database::{Database, DatabaseError, Source},
    servers::{ServerError, remove_server, set_default_server},
};
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, RelmWidgetExt,
    adw, gtk, prelude::FactoryVecDeque,
};

use self::{
    geotagging::{Geotagging, save, whole},
    server_entry::{Others, ServerEntry},
    source_entry::SourceEntry,
};
use crate::{
    folder_chooser::choose_folder,
    server_form::{self, Purpose, ServerForm},
    toast,
};

pub struct Preferences {
    import_folder: Option<PathBuf>,
    upload: UploadConfig,
    sources: FactoryVecDeque<SourceEntry>,
    servers: FactoryVecDeque<ServerEntry>,
    /// The last row of the servers.
    add_server_row: adw::ButtonRow,
    default_server: Option<ServerId>,
    /// Two of the tabs. They stop working if this is dropped.
    geotagging: Controller<Geotagging>,
    /// The form that was opened last. It stops working if this is dropped.
    server_form: Option<Controller<ServerForm>>,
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
    AddServer,
    ServerAdded(Connection),
    ServerChanged(Connection),
    Server(server_entry::Output),
    RemoveServer(ServerId),
    /// How many files to upload at once.
    Concurrency(u32),
    KeepAwake(bool),
    /// A change in one of the tabs with a component of their own couldn't be saved.
    NotSaved(ConfigError),
}

#[derive(Debug)]
pub enum CommandOutput {
    SourceRenamed(Result<(), DatabaseError>),
    /// The source with this folder was removed, or couldn't be.
    SourceRemoved {
        folder: PathBuf,
        result: Result<(), DatabaseError>,
    },
    /// The server was removed, or couldn't be.
    ServerRemoved {
        id: ServerId,
        result: Result<(), ServerError>,
    },
}

/// What was changed and saved.
#[derive(Debug)]
pub enum Output {
    ImportFolder(PathBuf),
    Sources,
    /// A server was added or changed, or made the default.
    Servers,
    ServerRemoved(ServerId),
}

#[relm4::component(pub)]
impl Component for Preferences {
    type Init = Settings;
    type Input = Input;
    type Output = Output;
    type CommandOutput = CommandOutput;

    view! {
        // A dialog made of `PreferencesPage`s, which can also slide in subpages and show toasts.
        adw::PreferencesDialog {
            set_title: "Preferences",

            // A scrolling page of `PreferencesGroup`s.
            add = &adw::PreferencesPage {
                // Shown as a tab.
                set_title: "General",
                set_icon_name: Some("preferences-system-symbolic"),

                // A titled list of rows, drawn as one rounded box.
                #[local_ref]
                servers_group -> adw::PreferencesGroup {
                    set_title: "Servers",
                    set_description: Some("Picha opens with the default server."),
                },

                adw::PreferencesGroup {
                    set_title: "Uploads",

                    // A row with a number, and buttons to change it.
                    adw::SpinRow::with_range(1.0, f64::from(config::MAX_CONCURRENCY), 1.0) {
                        set_title: "Simultaneous Uploads",
                        set_subtitle: "More can be quicker with many small photos",
                        #[watch]
                        #[block_signal(concurrency_changed)]
                        set_value: f64::from(model.upload.concurrency),
                        connect_value_notify[sender] => move |row| {
                            sender.input(Input::Concurrency(whole(row.value())));
                        } @concurrency_changed,
                    },

                    // A row with a switch.
                    adw::SwitchRow {
                        set_title: "Keep Computer Awake While Uploading",
                        #[watch]
                        #[block_signal(keep_awake_changed)]
                        set_active: model.upload.keep_awake,
                        connect_active_notify[sender] => move |row| {
                            sender.input(Input::KeepAwake(row.is_active()));
                        } @keep_awake_changed,
                    },
                },

                adw::PreferencesGroup {
                    set_title: "Import Folder",
                    set_description: Some(
                        "Sync uploads everything in this folder. If you change it, files that are already imported \
                         stay in the old one."
                    ),

                    // A list row with a title and subtitle, and room for widgets at either end.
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

            add: model.geotagging.widget(),
            add: &cameras_page,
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
                source_entry::Output::Rename(source) => Input::Rename(source),
                source_entry::Output::Remove(source) => Input::AskToRemove(source),
            });
        sources.extend(settings.sources);
        let servers = FactoryVecDeque::builder()
            .launch(adw::PreferencesGroup::default())
            .forward(sender.input_sender(), Input::Server);
        let config = config::default_path().and_then(|path| Config::load(&path));
        let mut model = Preferences {
            import_folder: settings.import_folder,
            upload: config
                .as_ref()
                .map_or_else(|_| UploadConfig::default(), |config| config.upload.clone()),
            sources,
            servers,
            add_server_row: add_row("Add Server…", &sender, || Input::AddServer),
            default_server: None,
            geotagging: Geotagging::builder()
                .launch(config.as_ref().cloned().unwrap_or_default())
                .forward(sender.input_sender(), Input::NotSaved),
            server_form: None,
        };
        match config {
            Ok(config) => model.show_servers(config),
            Err(error) => show_error(&root, error),
        }
        let cameras_page = model.geotagging.model().cameras_page().clone();
        let servers_group = model.servers.widget();
        let sources_group = model.sources.widget();
        let widgets: PreferencesWidgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::ChooseFolder => {
                let window = root.root().and_downcast::<gtk::Window>();
                let start = self.import_folder.as_deref();
                choose_folder(
                    "Choose the Import Folder",
                    window.as_ref(),
                    start,
                    move |folder| {
                        sender.input(Input::FolderChosen(folder));
                    },
                );
            }
            Input::FolderChosen(folder) => {
                let saved =
                    config::default_path().and_then(|path| save_import_folder(&path, &folder));
                match saved {
                    Ok(()) => {
                        self.import_folder = Some(folder.clone());
                        // Only fails if the window has been closed.
                        let _ = sender.output(Output::ImportFolder(folder));
                    }
                    Err(error) => show_error(root, error),
                }
            }
            // Changing the database may have to wait for something else that is writing to it.
            Input::Rename(source) => {
                sender.spawn_oneshot_command(move || CommandOutput::SourceRenamed(rename(&source)));
            }
            Input::AskToRemove(source) => {
                let detail = "Its files stay where they are, and so does everything you have imported from it.";
                let name = source.name.clone();
                ask_to_remove(root, &name, detail, move || {
                    sender.input(Input::Remove(source.clone()));
                });
            }
            Input::Remove(source) => sender.spawn_oneshot_command(move || {
                let result = remove(&source);
                CommandOutput::SourceRemoved {
                    folder: source.folder,
                    result,
                }
            }),
            Input::AddServer => {
                let purpose = Purpose::Add(String::new());
                self.open_form(purpose, Input::ServerAdded, &sender, root);
            }
            Input::ServerChanged(connection) => {
                root.pop_subpage();
                self.show_change(connection);
                let _ = sender.output(Output::Servers);
            }
            Input::ServerAdded(connection) => {
                root.pop_subpage();
                self.add_server(connection);
                let _ = sender.output(Output::Servers);
            }
            Input::Server(output) => self.change_server(output, &sender, root),
            Input::Concurrency(concurrency) => {
                let concurrency = u8::try_from(concurrency).unwrap_or(config::MAX_CONCURRENCY);
                self.change_uploads(root, |upload| upload.concurrency = concurrency);
            }
            Input::KeepAwake(keep_awake) => {
                self.change_uploads(root, |upload| upload.keep_awake = keep_awake);
            }
            Input::NotSaved(error) => show_error(root, error),
            Input::RemoveServer(id) => sender.oneshot_command(async move {
                let result = remove_server(&id).await;
                CommandOutput::ServerRemoved { id, result }
            }),
        }
    }

    fn update_cmd(
        &mut self,
        output: CommandOutput,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match output {
            CommandOutput::SourceRenamed(Ok(())) => {
                let _ = sender.output(Output::Sources);
            }
            CommandOutput::SourceRemoved {
                folder,
                result: Ok(()),
            } => {
                self.remove_entry(&folder);
                let _ = sender.output(Output::Sources);
            }
            CommandOutput::ServerRemoved { id, result: Ok(()) } => {
                self.remove_server_entry(&id);
                let _ = sender.output(Output::ServerRemoved(id));
            }
            CommandOutput::SourceRenamed(Err(error))
            | CommandOutput::SourceRemoved {
                result: Err(error), ..
            } => show_error(root, error),
            CommandOutput::ServerRemoved {
                result: Err(error), ..
            } => show_error(root, error),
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

    /// Changes how files are uploaded, and saves that.
    fn change_uploads(
        &mut self,
        root: &adw::PreferencesDialog,
        change: impl FnOnce(&mut UploadConfig),
    ) {
        let saved = config::default_path()
            .and_then(|path| save(&path, |config| change(&mut config.upload)));
        match saved {
            Ok(config) => self.upload = config.upload,
            Err(error) => show_error(root, error),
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

/// The servers.
impl Preferences {
    fn show_servers(&mut self, config: Config) {
        self.default_server = config.default;
        self.move_add_row_last();
        for (id, server) in config.servers {
            self.push_server(id, server);
        }
        self.update_server_entries();
    }

    fn add_server(&mut self, connection: Connection) {
        // The first server becomes the default.
        if self.servers.is_empty() {
            self.default_server = Some(connection.id.clone());
        }
        let server = server_config(&connection);
        self.push_server(connection.id, server);
        self.update_server_entries();
    }

    /// Replaces the row of a server that was changed.
    fn show_change(&mut self, connection: Connection) {
        let index = self
            .servers
            .iter()
            .position(|entry| entry.id == connection.id);
        if let Some(index) = index {
            let entry = ServerEntry {
                server: server_config(&connection),
                id: connection.id,
                others: self.others(),
            };
            let mut servers = self.servers.guard();
            servers.remove(index);
            servers.insert(index, entry);
            drop(servers);
            self.move_add_row_last();
        }
    }

    /// Opens the page with the form. `done` is what to do with the server once it is saved.
    fn open_form(
        &mut self,
        purpose: Purpose,
        done: fn(Connection) -> Input,
        sender: &ComponentSender<Self>,
        root: &adw::PreferencesDialog,
    ) {
        let title = match purpose {
            Purpose::Add(_) => "Add Server",
            Purpose::Edit(..) => "Edit Server",
        };
        let form = ServerForm::builder().launch(purpose).forward(
            sender.input_sender(),
            move |server_form::Output::Connected(connection)| done(connection),
        );
        root.push_subpage(&server_page(title, form.widget()));
        self.server_form = Some(form);
    }

    fn change_server(
        &mut self,
        change: server_entry::Output,
        sender: &ComponentSender<Self>,
        root: &adw::PreferencesDialog,
    ) {
        let result = match change {
            server_entry::Output::Edit(id, server) => {
                let purpose = Purpose::Edit(id, server);
                self.open_form(purpose, Input::ServerChanged, sender, root);
                return;
            }
            server_entry::Output::MakeDefault(id) => {
                let result = set_default_server(&id);
                if result.is_ok() {
                    self.default_server = Some(id);
                    self.update_server_entries();
                }
                result
            }
            server_entry::Output::Remove { id, name } => {
                let detail =
                    "Its API key is deleted from your keyring. Your photos stay on the server.";
                let sender = sender.clone();
                ask_to_remove(root, &name, detail, move || {
                    sender.input(Input::RemoveServer(id.clone()));
                });
                return;
            }
        };
        match result {
            Ok(()) => {
                let _ = sender.output(Output::Servers);
            }
            Err(error) => show_error(root, error),
        }
    }

    fn push_server(&mut self, id: ServerId, server: ServerConfig) {
        let entry = ServerEntry {
            id,
            server,
            others: self.others(),
        };
        self.servers.guard().push_back(entry);
        self.move_add_row_last();
    }

    fn remove_server_entry(&mut self, id: &ServerId) {
        let index = self.servers.iter().position(|entry| entry.id == *id);
        if let Some(index) = index {
            self.servers.guard().remove(index);
        }
        if self.default_server.as_ref() == Some(id) {
            self.default_server = None;
        }
        self.update_server_entries();
    }

    /// Tells every row which server is the default, and how many there are.
    /// New rows always go to the end of the list.
    fn move_add_row_last(&self) {
        let group = self.servers.widget();
        if self.add_server_row.parent().is_some() {
            group.remove(&self.add_server_row);
        }
        group.add(&self.add_server_row);
    }

    fn update_server_entries(&self) {
        self.servers
            .broadcast(server_entry::Input::OthersChanged(self.others()));
    }

    fn others(&self) -> Others {
        Others {
            default: self.default_server.clone(),
            count: self.servers.len(),
        }
    }
}

/// A row that is a button, to add something to the list it is in.
fn add_row<C: Component>(
    title: &str,
    sender: &ComponentSender<C>,
    input: impl Fn() -> C::Input + 'static,
) -> adw::ButtonRow {
    let row = adw::ButtonRow::builder()
        .title(title)
        .start_icon_name("list-add-symbolic")
        .build();
    let sender = sender.clone();
    row.connect_activated(move |_| sender.input(input()));
    row
}

fn server_config(connection: &Connection) -> ServerConfig {
    ServerConfig {
        name: connection.name.clone(),
        url: connection.address.to_string(),
    }
}

/// The page that slides in to add or change a server.
fn server_page(title: &str, form: &gtk::Box) -> adw::NavigationPage {
    form.set_margin_all(24);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(form));
    // A page with a title, and a back button once it is shown.
    adw::NavigationPage::new(&view, title)
}

fn ask_to_remove(
    dialog: &adw::PreferencesDialog,
    name: &str,
    detail: &str,
    on_remove: impl Fn() + 'static,
) {
    // A short question with a button for each answer.
    let question = adw::AlertDialog::new(Some(&format!("Remove “{name}”?")), Some(detail));
    question.add_responses(&[("cancel", "Cancel"), ("remove", "Remove")]);
    question.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    question.connect_response(Some("remove"), move |_, _| on_remove());
    question.present(Some(dialog));
}

/// Shows an error in the dialog itself, as it covers the toasts of the window.
fn show_error(dialog: &adw::PreferencesDialog, error: impl Into<anyhow::Error>) {
    dialog.add_toast(toast::Message::from_error(error).into_toast());
}

/// Reads the settings again first, so that nothing changed since is lost.
fn save_import_folder(config_path: &Path, folder: &Path) -> Result<(), ConfigError> {
    let mut config = Config::load(config_path)?;
    config.import.folder = Some(folder.to_owned());
    config.save(config_path)
}

fn rename(source: &Source) -> Result<(), DatabaseError> {
    Database::open_default()?.rename_source(&source.folder, &source.name)
}

fn remove(source: &Source) -> Result<(), DatabaseError> {
    Database::open_default()?.remove_source(&source.folder)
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

    /// Makes the dialog without opening it.
    #[test]
    #[ignore = "needs a desktop, and reads the settings and the database"]
    fn has_the_tabs_about_geotagging() {
        adw::init().unwrap();
        let dialog = Preferences::builder()
            .launch(Settings {
                import_folder: None,
                sources: Vec::new(),
            })
            .detach();
        let model = dialog.model();
        let geotagging = &model.geotagging;
        for page in [geotagging.widget(), geotagging.model().cameras_page()] {
            dialog.widget().set_visible_page(page);
            assert_eq!(dialog.widget().visible_page().as_ref(), Some(page));
        }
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
