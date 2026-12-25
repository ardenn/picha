//! The main window.

use std::path::PathBuf;

use adw::prelude::*;
use picha_core::{
    ServerName,
    connection::find_connection,
    immich::{Client, ImmichError},
    sync::{Summary, SyncEvent, sync},
};
use relm4::{Component, ComponentParts, ComponentSender, RelmWidgetExt, Sender, adw, gtk};
use tokio::sync::mpsc;

use crate::progress::Progress;

pub struct App {
    /// `None` until the server and its key are found, or if they can't be.
    server: Option<Server>,
    folder: Option<PathBuf>,
    is_syncing: bool,
    progress: Progress,
}

/// The server in use.
#[derive(Debug)]
pub struct Server {
    /// Its name and address.
    label: String,
    client: Client,
}

/// What the person using the window can do.
#[derive(Debug)]
pub enum Input {
    ChooseFolder,
    FolderChosen(PathBuf),
    Sync,
}

/// What the work in the background sends back.
#[derive(Debug)]
pub enum TaskMessage {
    Connected(anyhow::Result<Server>),
    Event(SyncEvent),
    Finished(Result<Summary, ImmichError>),
}

#[relm4::component(pub)]
impl Component for App {
    /// The server to use, instead of the default one.
    type Init = Option<ServerName>;
    type Input = Input;
    type Output = ();
    type CommandOutput = TaskMessage;

    view! {
        adw::ApplicationWindow {
            set_title: Some("Picha"),
            set_default_size: (520, 420),

            adw::ToolbarView {
                add_top_bar = &adw::HeaderBar {},

                adw::Clamp {
                    set_margin_all: 24,

                    gtk::Box {
                        set_orientation: gtk::Orientation::Vertical,
                        set_spacing: 18,

                        adw::PreferencesGroup {
                            adw::ActionRow {
                                set_title: "Server",
                                set_use_markup: false,
                                #[watch]
                                set_subtitle: model.server_label(),
                            },

                            adw::ActionRow {
                                set_title: "Folder",
                                // Otherwise an `&` in a folder's name would be read as markup.
                                set_use_markup: false,
                                #[watch]
                                set_subtitle: &model.folder_name(),

                                add_suffix = &gtk::Button {
                                    set_label: "Choose…",
                                    set_valign: gtk::Align::Center,
                                    #[watch]
                                    set_sensitive: !model.is_syncing,
                                    connect_clicked => Input::ChooseFolder,
                                },
                            },
                        },

                        gtk::Button {
                            set_label: "Sync",
                            set_halign: gtk::Align::Center,
                            add_css_class: "suggested-action",
                            add_css_class: "pill",
                            #[watch]
                            set_sensitive: model.can_sync(),
                            connect_clicked => Input::Sync,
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
        }
    }

    fn init(
        name: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = App {
            server: None,
            folder: None,
            is_syncing: false,
            progress: Progress::default(),
        };
        // In the background, because the keyring may stop to ask for its password.
        sender.oneshot_command(async { TaskMessage::Connected(connect(name).await) });
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::ChooseFolder => choose_folder(root, sender.input_sender().clone()),
            Input::FolderChosen(folder) => self.folder = Some(folder),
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
            TaskMessage::Connected(Ok(server)) => self.server = Some(server),
            TaskMessage::Connected(Err(error)) => self.progress.status = format!("{error:#}"),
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
    fn server_label(&self) -> &str {
        match &self.server {
            Some(server) => &server.label,
            None => "Not connected",
        }
    }

    fn folder_name(&self) -> String {
        match &self.folder {
            Some(folder) => folder.display().to_string(),
            None => "None chosen".to_owned(),
        }
    }

    fn can_sync(&self) -> bool {
        self.server.is_some() && self.folder.is_some() && !self.is_syncing
    }

    /// Runs a sync in the background, which reports back through `update_cmd`.
    fn start_sync(&mut self, sender: &ComponentSender<Self>) {
        let (Some(server), Some(folder)) = (&self.server, self.folder.clone()) else {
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

/// Finds the server to use and its key. The server itself is first contacted by a sync.
async fn connect(name: Option<ServerName>) -> anyhow::Result<Server> {
    let connection = find_connection(name.as_ref()).await?;
    Ok(Server {
        label: format!("{} ({})", connection.name, connection.address),
        client: Client::new(&connection.address, connection.api_key.as_str())?,
    })
}

async fn run_sync(client: Client, folder: PathBuf, output: Sender<TaskMessage>) {
    let (events, mut receiver) = mpsc::channel(100);
    let forward = async {
        while let Some(event) = receiver.recv().await {
            output.emit(TaskMessage::Event(event));
        }
    };
    let (result, ()) = tokio::join!(sync(&client, &folder, events), forward);
    output.emit(TaskMessage::Finished(result));
}

/// Shows the system's folder chooser. Nothing is sent if it is cancelled.
fn choose_folder(window: &adw::ApplicationWindow, sender: Sender<Input>) {
    let dialog = gtk::FileDialog::builder()
        .title("Choose a Folder to Sync")
        .build();
    dialog.select_folder(Some(window), gtk::gio::Cancellable::NONE, move |result| {
        if let Ok(folder) = result
            && let Some(path) = folder.path()
        {
            sender.emit(Input::FolderChosen(path));
        }
    });
}
