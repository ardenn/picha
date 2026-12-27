//! The main window.

use std::path::{Path, PathBuf};

use adw::{gio, glib, prelude::*};
use jiff::ZonedDateTime;
use picha_core::{
    CancellationToken, ServerId,
    config::{self, Config, ConfigError},
    connection::{Connection, ConnectionError, find_connection},
    database::{DatabaseError, Source},
    immich::{Client, ImmichError},
    import::{self, ImportError, ImportEvent, import},
    sync::{self, SyncError, SyncEvent, sync},
};
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, RelmWidgetExt,
    Sender, adw, gtk, prelude::FactoryVecDeque,
};
use tokio::sync::mpsc;

use crate::{
    add_source::{self, AddSource},
    folder_chooser::choose_folder,
    library::{self, Library},
    preferences::{self, Preferences, Settings},
    progress::Progress,
    server_form::{self, ServerForm},
    sources::{self, SourceRow},
};

pub struct App {
    /// On the welcome screen, which is shown instead of the rest while there is no server set up.
    welcome_form: Controller<ServerForm>,
    /// The server in use. `None` until one is found, which means looking for the default.
    server_id: Option<ServerId>,
    server: ServerState,
    /// The servers to switch between.
    server_menu: gio::Menu,
    /// Switches to a server from `server_menu`. Its state is the ID of the one in use, which the menu marks.
    server_action: gio::SimpleAction,
    /// The number of the newest lookup. Answers to older ones are ignored, as they may arrive late.
    latest_lookup: usize,
    /// The folders to import from.
    sources: FactoryVecDeque<SourceRow>,
    /// The grid of photos.
    library: Controller<Library>,
    /// The dialog that was opened last. It stops working if this is dropped.
    add_source: Option<Controller<AddSource>>,
    /// As with `add_source`.
    preferences: Option<Controller<Preferences>>,
    /// The menu item that opens the preferences.
    preferences_action: gio::SimpleAction,
    /// The folder to sync. `None` if the settings can't be read.
    import_folder: Option<PathBuf>,
    /// What is running in the background, if anything. There is only ever one job at a time.
    job: Option<Job>,
    /// Tells the job that is running to stop. Each job gets a new one.
    cancel: CancellationToken,
    /// About the job that is running, or the last one.
    progress: Progress,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    /// Importing from the source with this folder.
    Import(PathBuf),
    Sync,
}

/// How far the window has got with finding its server.
enum ServerState {
    /// Still looking for the server and its key.
    LookingUp,
    /// No server has been added yet.
    NotSetUp,
    Ready(Server),
    /// There is a server, but it can't be used. The reason is in the status text.
    Failed,
}

impl ServerState {
    fn name(&self) -> &str {
        match self {
            Self::LookingUp => "Connecting…",
            Self::Ready(server) => &server.name,
            Self::NotSetUp | Self::Failed => "Not connected",
        }
    }

    fn address(&self) -> &str {
        match self {
            Self::Ready(server) => &server.address,
            Self::LookingUp | Self::NotSetUp | Self::Failed => "",
        }
    }
}

/// The server in use.
#[derive(Debug)]
pub struct Server {
    name: String,
    address: String,
    client: Client,
}

impl Server {
    fn new(connection: &Connection) -> Result<Self, ImmichError> {
        Ok(Self {
            name: connection.name.clone(),
            address: connection.address.to_string(),
            client: Client::new(&connection.address, connection.api_key.as_str())?,
        })
    }
}

/// What happens in the window, on the welcome screen or in a dialog.
#[derive(Debug)]
pub enum Input {
    ServerAdded(Connection),
    SwitchServer(ServerId),
    /// The window came to the front, and a card may have been put in or taken out since.
    Focused,
    ChooseSource,
    SourceChosen(PathBuf),
    SourceNamed(Source),
    Import(Source),
    Cancel,
    OpenPreferences,
    PreferencesChanged(preferences::Output),
    Sync,
}

/// What the work in the background sends back.
#[derive(Debug)]
pub enum CommandOutput {
    /// The server to use, and its key. Immich hasn't been contacted yet.
    ServerLookup {
        number: usize,
        result: Result<Connection, ConnectionError>,
    },
    Sources(Result<Vec<SourceRow>, DatabaseError>),
    /// There was no import folder to sync, because nothing has been imported yet.
    NothingToSync,
    SyncEvent(SyncEvent),
    SyncFinished(Result<sync::Summary, SyncError>),
    ImportEvent(ImportEvent),
    ImportFinished {
        /// The name of the source.
        name: String,
        result: Result<import::Summary, ImportError>,
    },
}

#[relm4::component(pub)]
impl Component for App {
    /// The server to use, instead of the default one.
    type Init = Option<ServerId>;
    type Input = Input;
    type Output = ();
    type CommandOutput = CommandOutput;

    view! {
        adw::ApplicationWindow {
            set_title: Some("Picha"),
            set_default_size: (1100, 720),
            connect_is_active_notify[sender] => move |window| {
                if window.is_active() {
                    sender.input(Input::Focused);
                }
            },

            gtk::Box {
                // Keeps bars fixed at the top or bottom, with the content between them.
                adw::ToolbarView {
                    set_hexpand: true,
                    #[watch]
                    set_visible: model.needs_setup(),

                    // The title bar, with room for buttons at either end.
                    add_top_bar = &adw::HeaderBar {
                        // A button that opens a menu.
                        pack_end = &gtk::MenuButton {
                            set_icon_name: "open-menu-symbolic",
                            set_tooltip_text: Some("Main Menu"),
                            set_menu_model: Some(&menu),
                        },
                    },

                    // A centred title and description that fill the window, with a widget below.
                    adw::StatusPage {
                        set_title: "Welcome to Picha",
                        set_description: Some("Connect to your Immich server to get started."),
                        set_vexpand: true,

                        // Limits how wide its content gets, and centres it when there is more room.
                        adw::Clamp {
                            set_maximum_size: 420,

                            #[local_ref]
                            welcome_form -> gtk::Box {},
                        },
                    },
                },

                // A sidebar with the main content beside it.
                adw::NavigationSplitView {
                    set_hexpand: true,
                    set_min_sidebar_width: 320.0,
                    set_max_sidebar_width: 380.0,
                    #[watch]
                    set_visible: !model.needs_setup(),

                    #[wrap(Some)]
                    set_sidebar = &adw::NavigationPage {
                        set_title: "Picha",

                        #[wrap(Some)]
                        set_child = &adw::ToolbarView {
                            add_top_bar = &adw::HeaderBar {
                                pack_end = &gtk::MenuButton {
                                    set_icon_name: "open-menu-symbolic",
                                    set_tooltip_text: Some("Main Menu"),
                                    set_primary: true,
                                    set_menu_model: Some(&menu),
                                },
                            },

                            // Adds scroll bars when its content is too big. It isn't a window of its own.
                            gtk::ScrolledWindow {
                                set_hscrollbar_policy: gtk::PolicyType::Never,

                                gtk::Box {
                                    set_orientation: gtk::Orientation::Vertical,
                                    set_spacing: 18,
                                    set_margin_all: 12,

                                    // A titled list of rows, drawn as one rounded box.
                                    adw::PreferencesGroup {
                                        set_title: "Server",

                                        // A list row with a title and subtitle, and room for widgets at either end.
                                        adw::ActionRow {
                                            // Otherwise an `&` in a name would be read as markup.
                                            set_use_markup: false,
                                            #[watch]
                                            set_title: model.server.name(),
                                            #[watch]
                                            set_subtitle: model.server.address(),

                                            // A button that opens a menu.
                                            add_suffix = &gtk::MenuButton {
                                                set_label: "Switch",
                                                set_valign: gtk::Align::Center,
                                                set_menu_model: Some(&model.server_menu),
                                                #[watch]
                                                set_visible: model.server_menu.n_items() > 1,
                                                #[watch]
                                                set_sensitive: model.job.is_none(),
                                            },
                                        },
                                    },

                                    #[local_ref]
                                    sources_group -> adw::PreferencesGroup {
                                        set_title: "Import From",
                                        #[watch]
                                        set_description: model.sources_hint(),

                                        #[wrap(Some)]
                                        set_header_suffix = &gtk::Button {
                                            set_valign: gtk::Align::Center,
                                            add_css_class: "flat",
                                            connect_clicked => Input::ChooseSource,

                                            // An icon and a label side by side, for use inside a button.
                                            adw::ButtonContent {
                                                set_icon_name: "list-add-symbolic",
                                                set_label: "Add…",
                                            },
                                        },
                                    },

                                    adw::PreferencesGroup {
                                        set_title: "Import Folder",

                                        adw::ActionRow {
                                            set_use_markup: false,
                                            #[watch]
                                            set_title: &model.folder_name(),
                                            set_subtitle: "Everything here is uploaded to Immich",

                                            add_suffix = &gtk::Button {
                                                set_label: "Sync",
                                                set_valign: gtk::Align::Center,
                                                add_css_class: "suggested-action",
                                                #[watch]
                                                set_sensitive: model.can_sync(),
                                                connect_clicked => Input::Sync,
                                            },
                                        },
                                    },

                                    gtk::Box {
                                        set_spacing: 12,
                                        #[watch]
                                        set_visible: model.job.is_some(),

                                        gtk::ProgressBar {
                                            set_hexpand: true,
                                            set_valign: gtk::Align::Center,
                                            #[watch]
                                            set_fraction: model.progress.fraction(),
                                        },

                                        gtk::Button {
                                            // It can take a while, as an import finishes the files in progress first.
                                            #[watch]
                                            set_label: if model.cancel.is_cancelled() { "Stopping…" } else { "Cancel" },
                                            #[watch]
                                            set_sensitive: !model.cancel.is_cancelled(),
                                            connect_clicked => Input::Cancel,
                                        },
                                    },

                                    gtk::Label {
                                        set_wrap: true,
                                        #[watch]
                                        set_label: &model.progress.status,
                                    },

                                    gtk::Label {
                                        set_wrap: true,
                                        set_wrap_mode: gtk::pango::WrapMode::WordChar,
                                        set_selectable: true,
                                        set_xalign: 0.0,
                                        add_css_class: "error",
                                        #[watch]
                                        set_visible: !model.progress.failures.is_empty(),
                                        #[watch]
                                        set_label: &model.progress.failures.join("\n"),
                                    },
                                },
                            },
                        },
                    },

                    #[wrap(Some)]
                    set_content = &adw::NavigationPage {
                        set_title: "Photos",
                        set_child: Some(model.library.widget()),
                    },
                },
            },
        }
    }

    fn init(
        id: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let welcome_form = ServerForm::builder().launch("Home".to_owned()).forward(
            sender.input_sender(),
            |server_form::Output::Connected(connection)| Input::ServerAdded(connection),
        );
        let mut progress = Progress::default();
        let import_folder = match import_folder() {
            Ok(folder) => Some(folder),
            Err(error) => {
                progress.status = format!("{:#}", anyhow::Error::from(error));
                None
            }
        };
        let mut model = App {
            welcome_form,
            server_id: id,
            server: ServerState::LookingUp,
            server_menu: gio::Menu::new(),
            server_action: add_server_action(&root, &sender),
            latest_lookup: 0,
            sources: FactoryVecDeque::builder()
                .launch(adw::PreferencesGroup::default())
                .forward(sender.input_sender(), |sources::Output::Import(source)| {
                    Input::Import(source)
                }),
            library: Library::builder().launch(()).detach(),
            add_source: None,
            preferences: None,
            preferences_action: add_preferences_action(&root, &sender),
            import_folder,
            job: None,
            cancel: CancellationToken::new(),
            progress,
        };
        model.look_up_server(&sender);
        load_sources(&sender);
        model.load_library();
        let menu = gio::Menu::new();
        menu.append(Some("Preferences"), Some("win.preferences"));
        let welcome_form = model.welcome_form.widget();
        let sources_group = model.sources.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::ServerAdded(connection) => {
                self.use_server(&connection);
                self.update_server_menu();
            }
            Input::SwitchServer(id) => {
                if self.server_id.as_ref() != Some(&id) {
                    self.server_id = Some(id);
                    // What it says is about the other server.
                    self.progress = Progress::default();
                    self.look_up_server(&sender);
                }
            }
            Input::Focused => {
                load_sources(&sender);
                self.load_library();
            }
            Input::PreferencesChanged(preferences::Output::Sources) => load_sources(&sender),
            Input::ChooseSource => {
                choose_folder(
                    "Choose a Folder to Import From",
                    Some(root.upcast_ref()),
                    move |folder| {
                        sender.input(Input::SourceChosen(folder));
                    },
                );
            }
            Input::SourceChosen(folder) => self.name_source(folder, &sender, root),
            Input::SourceNamed(source) => {
                sender.spawn_oneshot_command(move || CommandOutput::Sources(sources::add(&source)));
            }
            Input::Cancel => self.cancel.cancel(),
            Input::OpenPreferences => self.open_preferences(&sender, root),
            Input::PreferencesChanged(preferences::Output::ImportFolder(folder)) => {
                self.import_folder = Some(folder);
                self.load_library();
            }
            Input::PreferencesChanged(preferences::Output::Servers) => self.look_up_server(&sender),
            Input::PreferencesChanged(preferences::Output::ServerRemoved(id)) => {
                if self.server_id.as_ref() == Some(&id) {
                    self.server_id = None;
                    self.look_up_server(&sender);
                }
                self.update_server_menu();
            }
            Input::Import(source) => self.start_import(source, &sender),
            Input::Sync => self.start_sync(&sender),
        }
    }

    fn update_cmd(
        &mut self,
        message: CommandOutput,
        _sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        match message {
            CommandOutput::ServerLookup { number, .. } if number != self.latest_lookup => {}
            CommandOutput::ServerLookup { result, .. } => match result {
                Ok(connection) => {
                    self.use_server(&connection);
                    self.update_server_menu();
                }
                Err(ConnectionError::NotSetUp) => self.server = ServerState::NotSetUp,
                Err(error) => {
                    self.server = ServerState::Failed;
                    self.progress.status = format!("{:#}", anyhow::Error::from(error));
                }
            },
            CommandOutput::Sources(Ok(rows)) => self.show_sources(rows),
            CommandOutput::Sources(Err(error)) => {
                self.progress.status = format!("{:#}", anyhow::Error::from(error));
            }
            CommandOutput::NothingToSync => {
                self.set_job(None);
                self.progress.status = "Nothing has been imported yet".into();
            }
            CommandOutput::ImportEvent(event) => self.progress.apply_import(event),
            CommandOutput::ImportFinished { name, result } => {
                self.set_job(None);
                self.load_library();
                self.progress.status = match result {
                    Ok(summary) => format!(
                        "{}{name}: {} imported, {} skipped, {} failed",
                        cancelled_prefix(summary.is_cancelled),
                        summary.imported,
                        summary.skipped,
                        summary.failed
                    ),
                    Err(error) => format!("{:#}", anyhow::Error::from(error)),
                };
            }
            CommandOutput::SyncEvent(event) => self.progress.apply_sync(event),
            CommandOutput::SyncFinished(result) => {
                self.set_job(None);
                self.progress.status = match result {
                    Ok(summary) => format!(
                        "{}{} uploaded, {} skipped, {} failed",
                        cancelled_prefix(summary.is_cancelled),
                        summary.uploaded,
                        summary.skipped,
                        summary.failed
                    ),
                    Err(error) => format!("{:#}", anyhow::Error::from(error)),
                };
            }
        }
    }
}

impl App {
    /// Looks up the server to use, and its key.
    fn look_up_server(&mut self, sender: &ComponentSender<Self>) {
        self.server = ServerState::LookingUp;
        self.latest_lookup += 1;
        let number = self.latest_lookup;
        self.update_server_menu();
        let id = self.server_id.clone();
        // In the background, because the keyring may stop to ask for its password.
        sender.oneshot_command(async move {
            let result = find_connection(id.as_ref()).await;
            CommandOutput::ServerLookup { number, result }
        });
    }

    fn use_server(&mut self, connection: &Connection) {
        self.server_id = Some(connection.id.clone());
        self.server = match Server::new(connection) {
            Ok(server) => ServerState::Ready(server),
            Err(error) => {
                self.progress.status = format!("{:#}", anyhow::Error::from(error));
                ServerState::Failed
            }
        };
    }

    /// Shows what is in the import folder now.
    fn load_library(&self) {
        if let Some(folder) = &self.import_folder {
            self.library.emit(library::Input::Load(folder.clone()));
        }
    }

    fn update_server_menu(&self) {
        // A problem with the settings is reported when the server is looked up.
        let Ok(config) = config::default_path().and_then(|path| Config::load(&path)) else {
            return;
        };
        self.server_menu.remove_all();
        for (id, server) in config.servers {
            // In a menu, a single `_` would underline the letter after it.
            let label = server.name.replace('_', "__");
            let item = gio::MenuItem::new(Some(&label), None);
            item.set_action_and_target_value(
                Some("win.server"),
                Some(&id.to_string().to_variant()),
            );
            self.server_menu.append_item(&item);
        }
        let in_use = self.server_id.as_ref().map(ToString::to_string);
        self.server_action
            .set_state(&in_use.unwrap_or_default().to_variant());
    }

    fn needs_setup(&self) -> bool {
        matches!(self.server, ServerState::NotSetUp)
    }

    fn sources_hint(&self) -> Option<&'static str> {
        self.sources
            .is_empty()
            .then_some("Add a camera card, or any other folder with photos and videos")
    }

    fn show_sources(&mut self, mut rows: Vec<SourceRow>) {
        for row in &mut rows {
            row.job.clone_from(&self.job);
        }
        // Replacing the rows would lose the keyboard focus, so it is only done after a change.
        if self.sources.iter().eq(&rows) {
            return;
        }
        let mut sources = self.sources.guard();
        sources.clear();
        for row in rows {
            sources.push_back(row);
        }
    }

    /// Asks what to call a folder, unless it is already in the list.
    fn name_source(
        &mut self,
        folder: PathBuf,
        sender: &ComponentSender<Self>,
        window: &adw::ApplicationWindow,
    ) {
        if let Some(row) = self.sources.iter().find(|row| row.source.folder == folder) {
            self.progress.status = format!("That folder is already added, as {}", row.source.name);
            return;
        }
        let dialog = AddSource::builder()
            .launch(Source::from_folder(folder))
            .forward(sender.input_sender(), |add_source::Output::Add(source)| {
                Input::SourceNamed(source)
            });
        dialog.widget().present(Some(window));
        self.add_source = Some(dialog);
    }

    fn open_preferences(
        &mut self,
        sender: &ComponentSender<Self>,
        window: &adw::ApplicationWindow,
    ) {
        let settings = Settings {
            import_folder: self.import_folder.clone(),
            sources: self.sources.iter().map(|row| row.source.clone()).collect(),
        };
        let dialog = Preferences::builder()
            .launch(settings)
            .forward(sender.input_sender(), Input::PreferencesChanged);
        dialog.widget().present(Some(window));
        self.preferences = Some(dialog);
    }

    fn folder_name(&self) -> String {
        match &self.import_folder {
            Some(folder) => folder.display().to_string(),
            None => "Not available".to_owned(),
        }
    }

    fn can_sync(&self) -> bool {
        matches!(self.server, ServerState::Ready(_))
            && self.import_folder.is_some()
            && self.job.is_none()
    }

    /// Records what is running, and tells the rows, which disable their buttons in the meantime.
    fn set_job(&mut self, job: Option<Job>) {
        self.sources
            .broadcast(sources::Input::JobChanged(job.clone()));
        // Otherwise the import folder or server could be changed while it is in use.
        self.preferences_action.set_enabled(job.is_none());
        self.server_action.set_enabled(job.is_none());
        self.job = job;
    }

    fn start_job(&mut self, job: Job) {
        self.set_job(Some(job));
        self.progress = Progress::default();
        self.cancel = CancellationToken::new();
    }

    /// Runs an import in the background, which reports back through `update_cmd`.
    fn start_import(&mut self, source: Source, sender: &ComponentSender<Self>) {
        // A second click can arrive before the buttons are disabled.
        if self.job.is_some() {
            return;
        }
        let Some(import_folder) = self.import_folder.clone() else {
            return;
        };
        self.start_job(Job::Import(source.folder.clone()));

        let cancel = self.cancel.clone();
        sender.spawn_command(move |output| {
            let result = run_import(&source.folder, &import_folder, &cancel, &output);
            let name = source.name;
            output.emit(CommandOutput::ImportFinished { name, result });
        });
    }

    /// Runs a sync in the background, which reports back through `update_cmd`.
    fn start_sync(&mut self, sender: &ComponentSender<Self>) {
        let (ServerState::Ready(server), Some(folder)) = (&self.server, self.import_folder.clone())
        else {
            return;
        };
        let client = server.client.clone();
        self.start_job(Job::Sync);

        let cancel = self.cancel.clone();
        sender.command(|output, shutdown| {
            shutdown
                .register(run_sync(client, folder, cancel, output))
                .drop_on_shutdown()
        });
    }
}

fn cancelled_prefix(is_cancelled: bool) -> &'static str {
    if is_cancelled { "Cancelled. " } else { "" }
}

fn run_import(
    source: &Path,
    import_folder: &Path,
    cancel: &CancellationToken,
    output: &Sender<CommandOutput>,
) -> Result<import::Summary, ImportError> {
    let database = sources::open_database()?;
    let now = ZonedDateTime::now();
    import(&database, source, import_folder, &now, cancel, |event| {
        output.emit(CommandOutput::ImportEvent(event));
    })
}

async fn run_sync(
    client: Client,
    folder: PathBuf,
    cancel: CancellationToken,
    output: Sender<CommandOutput>,
) {
    // Any other problem with the folder is reported by the sync.
    if matches!(folder.try_exists(), Ok(false)) {
        output.emit(CommandOutput::NothingToSync);
        return;
    }
    let (events, mut receiver) = mpsc::channel(100);
    let forward = async {
        while let Some(event) = receiver.recv().await {
            output.emit(CommandOutput::SyncEvent(event));
        }
    };
    let (result, ()) = tokio::join!(sync(&client, &folder, &cancel, events), forward);
    output.emit(CommandOutput::SyncFinished(result));
}

/// Lets the menu and Ctrl+, open the preferences.
fn add_preferences_action(
    window: &adw::ApplicationWindow,
    sender: &ComponentSender<App>,
) -> gio::SimpleAction {
    let action = gio::SimpleAction::new("preferences", None);
    let sender = sender.clone();
    action.connect_activate(move |_, _| sender.input(Input::OpenPreferences));
    window.add_action(&action);
    relm4::main_application().set_accels_for_action("win.preferences", &["<Ctrl>comma"]);
    action
}

/// Lets the menu of servers switch to one. Each item sends the ID of its server.
fn add_server_action(
    window: &adw::ApplicationWindow,
    sender: &ComponentSender<App>,
) -> gio::SimpleAction {
    let none = "".to_variant();
    let action = gio::SimpleAction::new_stateful("server", Some(glib::VariantTy::STRING), &none);
    let sender = sender.clone();
    action.connect_activate(move |_, id| {
        let id = id.and_then(glib::Variant::str);
        if let Some(id) = id.and_then(|id| id.parse().ok()) {
            sender.input(Input::SwitchServer(id));
        }
    });
    window.add_action(&action);
    action
}

fn load_sources(sender: &ComponentSender<App>) {
    sender.spawn_oneshot_command(|| CommandOutput::Sources(sources::load()));
}

/// Reads which folder files are imported into, which is the one to sync.
fn import_folder() -> Result<PathBuf, ConfigError> {
    Config::load(&config::default_path()?)?.import_folder()
}
