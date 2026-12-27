//! The main window.

use std::path::{Path, PathBuf};

use adw::{gio, glib, prelude::*};
use jiff::ZonedDateTime;
use picha_core::{
    CancellationToken, ServerId,
    config::{self, Config, ConfigError},
    connection::{Connection, ConnectionError, find_connection},
    database::{Database, DatabaseError, Source},
    immich::{Client, ImmichError},
    import::{self, ImportError, ImportEvent, import},
    sync::{self, Records, SyncError, SyncEvent, sync},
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
    server_form::{self, ServerForm},
    source_page::{self, SourcePage},
    sources::{self, SourceRow},
    toast,
    uploads_page::{self, UploadsPage},
};

/// The positions of the rows in `App::pages_list`.
const LIBRARY_ROW: i32 = 0;
const UPLOADS_ROW: i32 = 1;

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
    source_page: Controller<SourcePage>,
    uploads_page: Controller<UploadsPage>,
    /// The rows for the library and the uploads, in that order.
    pages_list: gtk::ListBox,
    /// The page that is open.
    page: Page,
    /// What the pages were last told.
    page_state: PageState,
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
    /// How far the job that is running has got.
    percent: u8,
    /// Where messages are shown that aren't about a job or the server.
    toasts: adw::ToastOverlay,
    /// Why the sources couldn't be read, if the last attempt failed.
    sources_error: Option<String>,
}

/// What can be opened from the sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Page {
    Library,
    Uploads,
    /// The source with this folder.
    Source(PathBuf),
}

/// What the pages have to know about the rest of the window.
#[derive(Debug, Default, PartialEq, Eq)]
struct PageState {
    can_sync: bool,
    /// The name of the server, once it can be used.
    server: Option<String>,
    /// The source whose page is open.
    source: Option<SourceRow>,
    import_folder: Option<PathBuf>,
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
    /// There is a server, but it can't be used, for this reason.
    Failed(String),
}

impl ServerState {
    fn failed(error: impl Into<anyhow::Error>) -> Self {
        Self::Failed(format!("{:#}", error.into()))
    }

    /// How many lines `detail` may take up, where 0 means as many as it needs.
    fn detail_lines(&self) -> i32 {
        match self {
            Self::Failed(_) => 0,
            Self::LookingUp | Self::NotSetUp | Self::Ready(_) => 1,
        }
    }

    fn is_failed(&self) -> bool {
        matches!(self, Self::Failed(_))
    }

    fn name(&self) -> &str {
        match self {
            Self::LookingUp => "Connecting…",
            Self::Ready(server) => &server.name,
            Self::NotSetUp | Self::Failed(_) => "Not connected",
        }
    }

    /// Its address, or what is wrong.
    fn detail(&self) -> &str {
        match self {
            Self::Ready(server) => &server.address,
            Self::Failed(reason) => reason,
            Self::LookingUp | Self::NotSetUp => "",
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
    ShowLibrary,
    ShowUploads,
    /// Shows the source at this position in the list.
    ShowSource(i32),
    ChooseSource,
    SourceChosen(PathBuf),
    SourceNamed(Source),
    Import(Source),
    /// How far the job has got.
    Percent(u8),
    /// Show a message. Sent by `toast::show` and `toast::show_error`.
    Toast(toast::Message),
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
    SyncEnded(Result<sync::Summary, SyncError>),
    ImportEvent(ImportEvent),
    ImportEnded(Result<import::Summary, ImportError>),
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

            // Shows short messages over its content.
            #[local_ref]
            toasts -> adw::ToastOverlay {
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
                        set_min_sidebar_width: 240.0,
                        set_max_sidebar_width: 280.0,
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

                                        gtk::Label {
                                            set_label: "Sources",
                                            set_xalign: 0.0,
                                            set_margin_top: 6,
                                            set_margin_start: 18,
                                            add_css_class: "caption-heading",
                                            add_css_class: "dim-label",
                                        },

                                        gtk::Label {
                                            #[watch]
                                            set_visible: model.sources.is_empty(),
                                            set_label: "Add a camera card, or any other folder with photos and videos.",
                                            set_wrap: true,
                                            set_xalign: 0.0,
                                            set_margin_top: 6,
                                            set_margin_horizontal: 18,
                                        },

                                        #[local_ref]
                                        sources_list -> gtk::ListBox {
                                            // Draws the rows as places to go to.
                                            add_css_class: "navigation-sidebar",
                                            #[watch]
                                            set_visible: !model.sources.is_empty(),
                                            connect_row_selected[sender] => move |_, row| {
                                                // `None` when the selection moves to the other list.
                                                if let Some(row) = row {
                                                    sender.input(Input::ShowSource(row.index()));
                                                }
                                            },
                                        },

                                        gtk::Button {
                                            set_margin_horizontal: 6,
                                            add_css_class: "flat",
                                            connect_clicked => Input::ChooseSource,

                                            gtk::Box {
                                                set_spacing: 12,
                                                gtk::Image {
                                                    set_icon_name: Some("list-add-symbolic"),
                                                },
                                                gtk::Label {
                                                    set_label: "Add Source…",
                                                    add_css_class: "body",
                                                },
                                            },
                                        },

                                        gtk::Label {
                                            set_label: "Prepare & Upload",
                                            set_xalign: 0.0,
                                            set_margin_top: 18,
                                            set_margin_start: 18,
                                            add_css_class: "caption-heading",
                                            add_css_class: "dim-label",
                                        },

                                        #[local_ref]
                                        pages_list -> gtk::ListBox {
                                            add_css_class: "navigation-sidebar",
                                            connect_row_selected[sender] => move |_, row| {
                                                match row.map(ListBoxRowExt::index) {
                                                    Some(LIBRARY_ROW) => sender.input(Input::ShowLibrary),
                                                    Some(UPLOADS_ROW) => sender.input(Input::ShowUploads),
                                                    // `None` when the selection moves to the other list.
                                                    _ => {}
                                                }
                                            },

                                            gtk::Box {
                                                set_spacing: 12,
                                                gtk::Image {
                                                    set_icon_name: Some("view-grid-symbolic"),
                                                },
                                                gtk::Label {
                                                    set_label: "Library",
                                                },
                                            },

                                            gtk::Box {
                                                set_spacing: 12,
                                                gtk::Image {
                                                    set_icon_name: Some("document-send-symbolic"),
                                                },
                                                gtk::Label {
                                                    set_label: "Uploads",
                                                    set_xalign: 0.0,
                                                    set_hexpand: true,
                                                },
                                                gtk::Label {
                                                    add_css_class: "caption",
                                                    add_css_class: "dim-label",
                                                    add_css_class: "numeric",
                                                    #[watch]
                                                    set_label: &format!("{}%", model.percent),
                                                    #[watch]
                                                    set_visible: model.job == Some(Job::Sync),
                                                },
                                            },
                                        },
                                    },
                                },

                                add_bottom_bar = &gtk::Box {
                                    set_orientation: gtk::Orientation::Vertical,
                                    set_spacing: 12,
                                    set_margin_all: 12,

                                    // A titled list of rows, drawn as one rounded box.
                                    adw::PreferencesGroup {
                                        // A list row with a title and subtitle, and room for widgets at either end.
                                        adw::ActionRow {
                                            // Otherwise an `&` in a name would be read as markup.
                                            set_use_markup: false,
                                            #[watch]
                                            set_title: model.server.name(),
                                            #[watch]
                                            set_subtitle: model.server.detail(),
                                            #[watch]
                                            set_subtitle_lines: model.server.detail_lines(),

                                            add_prefix = &gtk::Image {
                                                #[watch]
                                                set_icon_name: Some(if model.server.is_failed() {
                                                    "dialog-warning-symbolic"
                                                } else {
                                                    "network-server-symbolic"
                                                }),
                                                #[watch]
                                                set_class_active: ("error", model.server.is_failed()),
                                            },

                                            // A button that opens a menu.
                                            add_suffix = &gtk::MenuButton {
                                                set_direction: gtk::ArrowType::Up,
                                                set_tooltip_text: Some("Switch Server"),
                                                set_valign: gtk::Align::Center,
                                                add_css_class: "flat",
                                                set_menu_model: Some(&model.server_menu),
                                                #[watch]
                                                set_visible: model.server_menu.n_items() > 1,
                                                #[watch]
                                                set_sensitive: model.job.is_none(),
                                            },
                                        },
                                    },
                                },
                            },
                        },

                        #[wrap(Some)]
                        set_content = &adw::NavigationPage {
                            #[watch]
                            set_title: &model.page_title(),

                            // Shows one of its children at a time.
                            #[wrap(Some)]
                            set_child = &gtk::Stack {
                                add_named: (model.library.widget(), Some("library")),
                                add_named: (model.source_page.widget(), Some("source")),
                                add_named: (model.uploads_page.widget(), Some("uploads")),
                                #[watch]
                                set_visible_child_name: match model.page {
                                    Page::Library => "library",
                                    Page::Uploads => "uploads",
                                    Page::Source(_) => "source",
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
        // Not in `main`, as GTK has to be running.
        relm4::set_global_css(include_str!("style.css"));
        let welcome_form = ServerForm::builder().launch("Home".to_owned()).forward(
            sender.input_sender(),
            |server_form::Output::Connected(connection)| Input::ServerAdded(connection),
        );
        let import_folder = match import_folder() {
            Ok(folder) => Some(folder),
            Err(error) => {
                toast::show_error(error);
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
                .launch(gtk::ListBox::default())
                .detach(),
            library: Library::builder().launch(()).detach(),
            source_page: SourcePage::builder().launch(()).forward(
                sender.input_sender(),
                |output| match output {
                    source_page::Output::Import(source) => Input::Import(source),
                    source_page::Output::Cancel => Input::Cancel,
                    source_page::Output::Percent(percent) => Input::Percent(percent),
                },
            ),
            uploads_page: UploadsPage::builder().launch(()).forward(
                sender.input_sender(),
                |output| match output {
                    uploads_page::Output::Sync => Input::Sync,
                    uploads_page::Output::Cancel => Input::Cancel,
                    uploads_page::Output::Percent(percent) => Input::Percent(percent),
                },
            ),
            pages_list: gtk::ListBox::default(),
            page: Page::Library,
            page_state: PageState::default(),
            add_source: None,
            preferences: None,
            preferences_action: add_preferences_action(&root, &sender),
            import_folder,
            job: None,
            cancel: CancellationToken::new(),
            percent: 0,
            toasts: adw::ToastOverlay::new(),
            sources_error: None,
        };
        model.look_up_server(&sender);
        load_sources(&sender);
        model.load_library();
        let menu = gio::Menu::new();
        menu.append(Some("Preferences"), Some("win.preferences"));
        let welcome_form = model.welcome_form.widget();
        let sources_list = model.sources.widget();
        let toasts = &model.toasts;
        let pages_list = &model.pages_list;
        let widgets = view_output!();
        model.select_page();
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
                    self.uploads_page.emit(uploads_page::Input::Clear);
                    self.look_up_server(&sender);
                }
            }
            Input::Focused => {
                load_sources(&sender);
                self.load_library();
            }
            Input::PreferencesChanged(preferences::Output::Sources) => load_sources(&sender),
            Input::ShowLibrary => self.show_page(Page::Library),
            Input::ShowUploads => self.show_page(Page::Uploads),
            Input::ShowSource(index) => {
                let row = usize::try_from(index)
                    .ok()
                    .and_then(|index| self.sources.get(index));
                if let Some(row) = row {
                    self.show_page(Page::Source(row.source.folder.clone()));
                }
            }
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
            Input::Toast(message) => self.toasts.add_toast(message.into_toast()),
            Input::Cancel => self.cancel.cancel(),
            Input::Percent(percent) => {
                // The last one can arrive after the job has ended.
                if self.job.is_some() {
                    self.percent = percent;
                    self.sources.broadcast(sources::Input::Percent(percent));
                }
            }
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
        self.update_pages();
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
                Err(error) => self.server = ServerState::failed(error),
            },
            CommandOutput::Sources(Ok(rows)) => {
                self.sources_error = None;
                self.show_sources(rows);
            }
            CommandOutput::Sources(Err(error)) => self.show_sources_error(error),
            CommandOutput::NothingToSync => {
                self.set_job(None);
                self.uploads_page.emit(uploads_page::Input::Clear);
                toast::show("Nothing has been imported yet");
            }
            CommandOutput::ImportEvent(event) => {
                self.source_page
                    .emit(source_page::Input::ImportEvent(event));
            }
            CommandOutput::ImportEnded(result) => {
                self.set_job(None);
                self.load_library();
                self.source_page.emit(source_page::Input::Ended(result));
            }
            CommandOutput::SyncEvent(event) => {
                if let SyncEvent::Uploaded { path }
                | SyncEvent::Skipped {
                    path,
                    reason: sync::SkipReason::AlreadyInImmich,
                } = &event
                {
                    self.library.emit(library::Input::InImmich(path.clone()));
                }
                self.uploads_page
                    .emit(uploads_page::Input::SyncEvent(event));
            }
            CommandOutput::SyncEnded(result) => {
                self.set_job(None);
                // Files can also have been deleted from Immich.
                self.load_library();
                self.uploads_page.emit(uploads_page::Input::Ended(result));
            }
        }
        self.update_pages();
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
            Err(error) => ServerState::failed(error),
        };
        // The badges are about the server.
        self.load_library();
    }

    /// Shows what is in the import folder now.
    fn load_library(&self) {
        if let Some(folder) = &self.import_folder {
            self.library.emit(library::Input::Load {
                folder: folder.clone(),
                server: self.server_id.clone(),
            });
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

    fn show_page(&mut self, page: Page) {
        if self.page != page {
            self.page = page;
            self.select_page();
        }
    }

    /// Selects the row of the page that is open. Goes to the library if its source is gone.
    fn select_page(&mut self) {
        if matches!(self.page, Page::Source(_)) && self.open_source().is_none() {
            self.page = Page::Library;
        }
        let pages = &self.pages_list;
        let sources = self.sources.widget();
        let (list, other_list, index) = match &self.page {
            Page::Library => (pages, sources, Some(LIBRARY_ROW)),
            Page::Uploads => (pages, sources, Some(UPLOADS_ROW)),
            Page::Source(folder) => (sources, pages, self.source_index(folder)),
        };
        other_list.unselect_all();
        let row = index.and_then(|index| list.row_at_index(index));
        list.select_row(row.as_ref());
    }

    /// The position of the source with this folder in the list.
    fn source_index(&self, folder: &Path) -> Option<i32> {
        let index = self
            .sources
            .iter()
            .position(|row| row.source.folder == folder)?;
        i32::try_from(index).ok()
    }

    fn page_title(&self) -> String {
        match &self.page {
            Page::Library => "Library".to_owned(),
            Page::Uploads => "Uploads".to_owned(),
            Page::Source(_) => self
                .open_source()
                .map(|row| row.source.name.clone())
                .unwrap_or_default(),
        }
    }

    /// The source whose page is open.
    fn open_source(&self) -> Option<&SourceRow> {
        let Page::Source(folder) = &self.page else {
            return None;
        };
        self.sources.iter().find(|row| row.source.folder == *folder)
    }

    /// Tells the pages what has changed, if anything.
    fn update_pages(&mut self) {
        let state = PageState {
            can_sync: self.can_sync(),
            server: match &self.server {
                ServerState::Ready(server) => Some(server.name.clone()),
                _ => None,
            },
            // The rows only hear about a new job later.
            source: self.open_source().map(|row| SourceRow {
                job: self.job.clone(),
                percent: self.percent,
                ..row.clone()
            }),
            import_folder: self.import_folder.clone(),
        };
        if state == self.page_state {
            return;
        }
        self.uploads_page.emit(uploads_page::Input::Show {
            can_sync: state.can_sync,
            server: state.server.clone(),
        });
        if let Some(row) = state.source.clone() {
            let import_folder = state.import_folder.clone();
            self.source_page
                .emit(source_page::Input::Show { row, import_folder });
        }
        self.page_state = state;
    }

    fn show_sources(&mut self, mut rows: Vec<SourceRow>) {
        for row in &mut rows {
            row.job.clone_from(&self.job);
            row.percent = self.percent;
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
        // The rows are only there once this is dropped.
        drop(sources);
        self.select_page();
    }

    /// The sources are read each time the window comes to the front, so the same error is only shown once in a row.
    fn show_sources_error(&mut self, error: DatabaseError) {
        let text = Some(error.to_string());
        if self.sources_error != text {
            toast::show_error(error);
            self.sources_error = text;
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
            toast::show(format!(
                "That folder is already added, as {}",
                row.source.name
            ));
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
        self.percent = 0;
    }

    fn start_job(&mut self, job: Job) {
        self.set_job(Some(job));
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
        self.source_page
            .emit(source_page::Input::Started(source.folder.clone()));

        let cancel = self.cancel.clone();
        sender.spawn_command(move |output| {
            let result = run_import(&source.folder, &import_folder, &cancel, &output);
            output.emit(CommandOutput::ImportEnded(result));
        });
    }

    /// Runs a sync in the background, which reports back through `update_cmd`.
    fn start_sync(&mut self, sender: &ComponentSender<Self>) {
        let (ServerState::Ready(server), Some(id), Some(folder)) = (
            &self.server,
            self.server_id.clone(),
            self.import_folder.clone(),
        ) else {
            return;
        };
        let client = server.client.clone();
        self.start_job(Job::Sync);
        self.uploads_page.emit(uploads_page::Input::Started);

        let cancel = self.cancel.clone();
        sender.command(|output, shutdown| {
            shutdown
                .register(run_sync(client, id, folder, cancel, output))
                .drop_on_shutdown()
        });
    }
}

fn run_import(
    source: &Path,
    import_folder: &Path,
    cancel: &CancellationToken,
    output: &Sender<CommandOutput>,
) -> Result<import::Summary, ImportError> {
    let database = Database::open_default()?;
    let now = ZonedDateTime::now();
    import(&database, source, import_folder, &now, cancel, |event| {
        output.emit(CommandOutput::ImportEvent(event));
    })
}

async fn run_sync(
    client: Client,
    server: ServerId,
    folder: PathBuf,
    cancel: CancellationToken,
    output: Sender<CommandOutput>,
) {
    // Any other problem with the folder is reported by the sync.
    if matches!(folder.try_exists(), Ok(false)) {
        output.emit(CommandOutput::NothingToSync);
        return;
    }
    let records = match Database::open_default() {
        Ok(database) => Records { database, server },
        Err(error) => {
            output.emit(CommandOutput::SyncEnded(Err(error.into())));
            return;
        }
    };
    let (events, mut receiver) = mpsc::channel(100);
    let forward = async {
        while let Some(event) = receiver.recv().await {
            output.emit(CommandOutput::SyncEvent(event));
        }
    };
    let (result, ()) = tokio::join!(sync(&client, records, &folder, &cancel, events), forward);
    output.emit(CommandOutput::SyncEnded(result));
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
