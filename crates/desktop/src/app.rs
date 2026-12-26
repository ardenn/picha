//! The main window.

use std::path::PathBuf;

use adw::prelude::*;
use picha_core::{
    ServerId,
    config::{self, Config, ConfigError},
    connection::{Connection, ConnectionError, find_connection},
    immich::{Client, ImmichError},
    sync::{Summary, SyncEvent, sync},
};
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, RelmWidgetExt,
    Sender, adw, gtk,
};
use tokio::sync::mpsc;

use crate::{progress::Progress, welcome::Welcome};

pub struct App {
    /// Shown instead of the rest while there is no server set up.
    welcome: Controller<Welcome>,
    server: ServerState,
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

/// What the person using the window can do, here or on the welcome screen.
#[derive(Debug)]
pub enum Input {
    ServerAdded(Connection),
    Sync,
}

/// What the work in the background sends back.
#[derive(Debug)]
pub enum TaskMessage {
    Connected(Result<Connection, ConnectionError>),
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
            import_folder,
            is_syncing: false,
            progress,
        };
        // In the background, because the keyring may stop to ask for its password.
        sender.oneshot_command(async move {
            TaskMessage::Connected(find_connection(id.as_ref()).await)
        });
        let welcome_page = model.welcome.widget();
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::ServerAdded(connection) => self.use_server(&connection),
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

/// Reads which folder files are imported into, which is the one to sync.
fn import_folder() -> Result<PathBuf, ConfigError> {
    Config::load(&config::default_path()?)?.import_folder()
}
