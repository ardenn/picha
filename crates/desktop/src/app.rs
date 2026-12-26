//! The main window.

use std::path::PathBuf;

use adw::prelude::*;
use picha_core::{
    ServerId,
    config::{self, Config, ConfigError},
    connection::{Connection, ConnectionError, find_connection},
    database::{DatabaseError, Source},
    immich::{Client, ImmichError},
    sync::{Summary, SyncEvent, sync},
};
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, RelmWidgetExt,
    Sender, adw, gtk, prelude::FactoryVecDeque,
};
use tokio::sync::mpsc;

use crate::{
    add_source::AddSource,
    progress::Progress,
    sources::{self, SourceRow},
    welcome::Welcome,
};

pub struct App {
    /// Shown instead of the rest while there is no server set up.
    welcome: Controller<Welcome>,
    server: ServerState,
    /// The folders to import from.
    sources: FactoryVecDeque<SourceRow>,
    /// The dialog that was opened last. It stops working if this is dropped.
    add_source: Option<Controller<AddSource>>,
    /// The folder to sync. `None` if the settings can't be read.
    import_folder: Option<PathBuf>,
    is_syncing: bool,
    progress: Progress,
}

/// How far the window has got with finding its server.
enum ServerState {
    /// Still looking for the server and its key.
    Connecting,
    /// No server has been added yet.
    NotSetUp,
    Ready(Server),
    /// There is a server, but it can't be used. The reason is in the status text.
    Failed,
}

impl ServerState {
    fn name(&self) -> &str {
        match self {
            Self::Connecting => "Connecting…",
            Self::Ready(server) => &server.name,
            Self::NotSetUp | Self::Failed => "Not connected",
        }
    }

    fn address(&self) -> &str {
        match self {
            Self::Ready(server) => &server.address,
            Self::Connecting | Self::NotSetUp | Self::Failed => "",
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
    /// The window came to the front, and a card may have been put in or taken out since.
    Focused,
    ChooseSource,
    SourceChosen(PathBuf),
    SourceNamed(Source),
    Sync,
}

/// What the work in the background sends back.
#[derive(Debug)]
pub enum TaskMessage {
    Connected(Result<Connection, ConnectionError>),
    Sources(Result<Vec<SourceRow>, DatabaseError>),
    /// There was no import folder to sync, because nothing has been imported yet.
    NothingToSync,
    Event(SyncEvent),
    Finished(Result<Summary, ImmichError>),
}

#[relm4::component(pub)]
impl Component for App {
    /// The server to use, instead of the default one.
    type Init = Option<ServerId>;
    type Input = Input;
    type Output = ();
    type CommandOutput = TaskMessage;

    view! {
        adw::ApplicationWindow {
            set_title: Some("Picha"),
            set_default_size: (620, 640),
            connect_is_active_notify[sender] => move |window| {
                if window.is_active() {
                    sender.input(Input::Focused);
                }
            },

            adw::ToolbarView {
                add_top_bar = &adw::HeaderBar {},

                gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,

                    #[local_ref]
                    welcome_page -> adw::StatusPage {
                        #[watch]
                        set_visible: model.needs_setup(),
                        set_vexpand: true,
                    },

                    adw::Clamp {
                        #[watch]
                        set_visible: !model.needs_setup(),
                        set_margin_all: 24,

                        gtk::Box {
                            set_orientation: gtk::Orientation::Vertical,
                            set_spacing: 18,

                            adw::PreferencesGroup {
                                set_title: "Server",

                                adw::ActionRow {
                                    // Otherwise an `&` in a name would be read as markup.
                                    set_use_markup: false,
                                    #[watch]
                                    set_title: model.server.name(),
                                    #[watch]
                                    set_subtitle: model.server.address(),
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

                            gtk::ProgressBar {
                                #[watch]
                                set_visible: model.is_syncing,
                                #[watch]
                                set_fraction: model.progress.fraction(),
                            },

                            gtk::Label {
                                set_wrap: true,
                                #[watch]
                                set_label: &model.progress.status,
                            },

                            gtk::ScrolledWindow {
                                set_vexpand: true,
                                #[watch]
                                set_visible: !model.progress.failures.is_empty(),

                                gtk::Label {
                                    set_wrap: true,
                                    set_selectable: true,
                                    set_xalign: 0.0,
                                    set_valign: gtk::Align::Start,
                                    add_css_class: "error",
                                    #[watch]
                                    set_label: &model.progress.failures.join("\n"),
                                },
                            },
                        },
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
        let welcome = Welcome::builder()
            .launch(())
            .forward(sender.input_sender(), Input::ServerAdded);
        let mut progress = Progress::default();
        let import_folder = match import_folder() {
            Ok(folder) => Some(folder),
            Err(error) => {
                progress.status = format!("{:#}", anyhow::Error::from(error));
                None
            }
        };
        let model = App {
            welcome,
            server: ServerState::Connecting,
            sources: FactoryVecDeque::builder()
                .launch(adw::PreferencesGroup::default())
                .detach(),
            add_source: None,
            import_folder,
            is_syncing: false,
            progress,
        };
        // In the background, because the keyring may stop to ask for its password.
        sender.oneshot_command(async move {
            TaskMessage::Connected(find_connection(id.as_ref()).await)
        });
        load_sources(&sender);
        let welcome_page = model.welcome.widget();
        let sources_group = model.sources.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::ServerAdded(connection) => self.use_server(&connection),
            Input::Focused => load_sources(&sender),
            Input::ChooseSource => choose_folder(root, sender.input_sender().clone()),
            Input::SourceChosen(folder) => self.name_source(folder, &sender, root),
            Input::SourceNamed(source) => {
                sender.spawn_oneshot_command(move || TaskMessage::Sources(sources::add(&source)));
            }
            Input::Sync => self.start_sync(&sender),
        }
    }

    fn update_cmd(
        &mut self,
        message: TaskMessage,
        _sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        match message {
            TaskMessage::Connected(Ok(connection)) => self.use_server(&connection),
            TaskMessage::Connected(Err(ConnectionError::NotSetUp)) => {
                self.server = ServerState::NotSetUp;
            }
            TaskMessage::Connected(Err(error)) => {
                self.server = ServerState::Failed;
                self.progress.status = format!("{:#}", anyhow::Error::from(error));
            }
            TaskMessage::Sources(Ok(rows)) => self.show_sources(rows),
            TaskMessage::Sources(Err(error)) => {
                self.progress.status = format!("{:#}", anyhow::Error::from(error));
            }
            TaskMessage::NothingToSync => {
                self.is_syncing = false;
                self.progress.status = "Nothing has been imported yet".into();
            }
            TaskMessage::Event(event) => self.progress.apply(event),
            TaskMessage::Finished(result) => {
                self.is_syncing = false;
                self.progress.status = match result {
                    Ok(summary) => format!(
                        "{} uploaded, {} skipped, {} failed",
                        summary.uploaded, summary.skipped, summary.failed
                    ),
                    Err(error) => format!("{:#}", anyhow::Error::from(error)),
                };
            }
        }
    }
}

impl App {
    fn use_server(&mut self, connection: &Connection) {
        self.server = match Server::new(connection) {
            Ok(server) => ServerState::Ready(server),
            Err(error) => {
                self.progress.status = format!("{:#}", anyhow::Error::from(error));
                ServerState::Failed
            }
        };
    }

    fn needs_setup(&self) -> bool {
        matches!(self.server, ServerState::NotSetUp)
    }

    fn sources_hint(&self) -> Option<&'static str> {
        self.sources
            .is_empty()
            .then_some("Add a camera card, or any other folder with photos")
    }

    fn show_sources(&mut self, rows: Vec<SourceRow>) {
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
            .forward(sender.input_sender(), Input::SourceNamed);
        dialog.widget().present(Some(window));
        self.add_source = Some(dialog);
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
            && !self.is_syncing
    }

    /// Runs a sync in the background, which reports back through `update_cmd`.
    fn start_sync(&mut self, sender: &ComponentSender<Self>) {
        let (ServerState::Ready(server), Some(folder)) = (&self.server, self.import_folder.clone())
        else {
            return;
        };
        let client = server.client.clone();
        self.is_syncing = true;
        self.progress = Progress::default();

        sender.command(|output, shutdown| {
            shutdown
                .register(run_sync(client, folder, output))
                .drop_on_shutdown()
        });
    }
}

async fn run_sync(client: Client, folder: PathBuf, output: Sender<TaskMessage>) {
    // Any other problem with the folder is reported by the sync.
    if matches!(folder.try_exists(), Ok(false)) {
        output.emit(TaskMessage::NothingToSync);
        return;
    }
    let (events, mut receiver) = mpsc::channel(100);
    let forward = async {
        while let Some(event) = receiver.recv().await {
            output.emit(TaskMessage::Event(event));
        }
    };
    let (result, ()) = tokio::join!(sync(&client, &folder, events), forward);
    output.emit(TaskMessage::Finished(result));
}

fn load_sources(sender: &ComponentSender<App>) {
    sender.spawn_oneshot_command(|| TaskMessage::Sources(sources::load()));
}

/// Shows the system's folder chooser. Nothing is sent if it is cancelled.
fn choose_folder(window: &adw::ApplicationWindow, sender: Sender<Input>) {
    let dialog = gtk::FileDialog::builder()
        .title("Choose a Folder to Import From")
        .build();
    dialog.select_folder(Some(window), gtk::gio::Cancellable::NONE, move |result| {
        if let Ok(folder) = result
            && let Some(path) = folder.path()
        {
            sender.emit(Input::SourceChosen(path));
        }
    });
}

/// Reads which folder files are imported into, which is the one to sync.
fn import_folder() -> Result<PathBuf, ConfigError> {
    Config::load(&config::default_path()?)?.import_folder()
}
