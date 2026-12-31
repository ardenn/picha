//! The main window.

use std::{
    cell::Cell,
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
};

use adw::{gio, glib, prelude::*};
use jiff::ZonedDateTime;
use picha_core::{
    CancellationToken, ServerId,
    config::{self, Config, ConfigError, UploadConfig},
    connection::{Connection, ConnectionError, find_connection},
    database::{Database, DatabaseError, Source},
    edit::{self, EditError, EditEvent, PlannedEdit},
    exiftool::Exiftool,
    folders,
    immich::{Client, ImmichError},
    import::{self, Compared, ImportError, ImportEvent, import_compared},
    make_video::{self, Made, MakeError, MakeEvent, Order},
    still::{self, Still, StillError},
    sync::{self, Controls, Records, SyncError, SyncEvent, Unlocated, sync},
};
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, RelmWidgetExt,
    Sender, adw, gtk, prelude::FactoryVecDeque,
};
use tokio::sync::mpsc::{self, UnboundedSender};
use tracing::{debug, warn};

use crate::{
    add_source::{self, AddSource},
    compare::{self, Compare},
    details::items,
    file_set::Filter,
    folder_chooser::{choose_folder, mounted_cards},
    geotag::{self, Geotag},
    history::{self, History},
    job_row::{self, JobRow, Outcome},
    library::{self, Library},
    menu,
    preferences::{self, Preferences, Settings},
    progress::{self, Activity, FIRST_STATUS, capitalised},
    server_form::{self, Purpose, ServerForm},
    source_page::{self, After, SourcePage},
    sources::{self, SourceRow},
    toast,
    viewer::{self, Viewer},
    window_size,
};

/// The position of the library's row in `App::pages_list`.
const LIBRARY_ROW: i32 = 0;
/// As with `LIBRARY_ROW`.
const HISTORY_ROW: i32 = 1;
/// Tells the desktop's notification about uploads apart from others.
const UPLOAD_NOTIFICATION: &str = "upload";

pub struct App {
    /// On the welcome screen, which is shown instead of the rest until there is a server and a source.
    welcome_form: Controller<ServerForm>,
    /// The server in use. `None` until one is found, which means looking for the default.
    server_id: Option<ServerId>,
    server: ServerState,
    first_source: FirstSource,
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
    /// The page to add locations, which takes the place of the library while it is open.
    geotag: Option<Controller<Geotag>>,
    /// Takes the place of the page it was opened from, while it is open.
    viewer: Option<Controller<Viewer>>,
    /// Whether the window fills the screen.
    is_fullscreen: bool,
    history: Controller<History>,
    /// Holds the pages.
    pages: gtk::Stack,
    /// The rows for the library and the history. A list of its own, as the sources can be replaced.
    pages_list: gtk::ListBox,
    /// The page that is open.
    page: Page,
    /// What the pages were last told.
    page_state: PageState,
    /// How many files in the library aren't in Immich, as far as is known.
    not_uploaded: usize,
    /// What to do once the import that is running has ended.
    after_import: After,
    /// The dialog that was opened last. It stops working if this is dropped.
    add_source: Option<Controller<AddSource>>,
    /// Looks through a source before an import from it, and becomes a dialog if there is something to ask.
    compare: Option<Controller<Compare>>,
    /// As with `add_source`.
    preferences: Option<Controller<Preferences>>,
    /// The menu item that opens the preferences.
    preferences_action: gio::SimpleAction,
    /// The folder to sync. `None` if the settings can't be read.
    import_folder: Option<PathBuf>,
    /// The jobs with a row in the sidebar, oldest first. Only the last can be running.
    jobs: Vec<JobEntry>,
    /// Holds the rows of `jobs`, newest first.
    jobs_box: gtk::Box,
    /// The ID for the next job.
    next_job: usize,
    /// What is running in the background, if anything. There is only ever one job at a time.
    job: Option<Job>,
    /// Tells the job that is running to stop. Each job gets a new one.
    cancel: CancellationToken,
    /// Steers the last upload that was started.
    commands: Option<UnboundedSender<sync::Command>>,
    /// Whether to keep the computer awake during the upload that is running.
    keep_awake: bool,
    /// Returned by GTK when it was asked to keep the computer awake. It is needed to end that.
    awake_cookie: Option<u32>,
    /// Whether closing the window needs a question first. Shared with the handler that decides that.
    asks_to_close: Rc<Cell<bool>>,
    /// Whether to close the window once the job has stopped.
    closes_after_job: bool,
    /// What the job that is running last said about itself.
    status: String,
    percent: u8,
    /// Where messages are shown that aren't about a job or the server.
    toasts: adw::ToastOverlay,
    /// Why the sources couldn't be read, if the last attempt failed.
    sources_error: Option<String>,
    exiftool: Exiftool,
}

/// What can be opened from the sidebar.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Page {
    Library,
    /// The source with this folder.
    Source(PathBuf),
    /// What was done before.
    History,
}

/// What the pages have to know about the rest of the window.
#[derive(Debug, Default, PartialEq, Eq)]
struct PageState {
    can_sync: bool,
    library_activity: Activity,
    /// The source whose page is open.
    source: Option<SourceRow>,
    source_activity: Activity,
    import_folder: Option<PathBuf>,
    is_busy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Job {
    /// Importing from the source with this folder.
    Import(PathBuf),
    /// Importing only some files from the source with this folder, or leaving them there for good.
    ImportOnly(PathBuf, Box<Compared>),
    /// Uploading to this server.
    Sync {
        server: ServerId,
        unlocated: Unlocated,
        /// All files but these are left out, if given.
        only: Option<Vec<PathBuf>>,
    },
    /// Changing metadata.
    Edit,
    /// Making a video from this one.
    MakeVideo(PathBuf),
}

impl Job {
    /// The folder of the source that this imports from.
    fn source(&self) -> Option<&Path> {
        match self {
            Self::Import(folder) | Self::ImportOnly(folder, _) => Some(folder),
            Self::Sync { .. } | Self::Edit | Self::MakeVideo(_) => None,
        }
    }

    /// Whether this deals with every file that `other` did, and maybe more.
    fn covers(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Sync {
                    server,
                    unlocated,
                    only,
                },
                Self::Sync {
                    server: other_server,
                    unlocated: other_unlocated,
                    only: other_only,
                },
            ) => {
                let has_all = match (only, other_only) {
                    (None, _) => true,
                    (Some(_), None) => false,
                    (Some(files), Some(others)) => others.iter().all(|file| files.contains(file)),
                };
                has_all
                    && server == other_server
                    && (unlocated == other_unlocated || *unlocated == Unlocated::Upload)
            }
            // Two changes needn't be about the same files.
            (Self::Edit | Self::MakeVideo(_), _) => false,
            _ => self == other,
        }
    }
}

/// How to change metadata.
enum EditWork {
    Apply {
        description: String,
        edits: Vec<PlannedEdit>,
    },
    /// Undo the batch with this ID in the history.
    Undo(i64),
}

/// A job with a row in the sidebar.
struct JobEntry {
    /// Tells jobs apart, as the same one can be started again.
    id: usize,
    job: Job,
    row: Controller<JobRow>,
    /// What the row was last told.
    can_retry: bool,
    /// What to do with the row, once the job has ended.
    afterwards: Option<Afterwards>,
}

/// What happens to the row of a job that has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Afterwards {
    /// There is nothing to say about it.
    Remove,
    KeepUntilNext,
    /// The next job is an upload of what was imported, so it stays until that has ended too.
    KeepForUpload,
    /// Something in it needs attention.
    KeepUntilDismissed,
}

impl Afterwards {
    fn keep(has_failures: bool) -> Self {
        if has_failures {
            Self::KeepUntilDismissed
        } else {
            Self::KeepUntilNext
        }
    }
}

/// Whether the welcome screen still has to ask for a source, once there is a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FirstSource {
    Needed,
    /// There is one, or something was imported before the last one was removed.
    NotNeeded,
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
        let reason = format!("{:#}", error.into());
        warn!("no server: {reason}");
        Self::Failed(reason)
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
/// What the window starts with.
pub struct Start {
    /// The server to use, instead of the default one.
    pub server: Option<ServerId>,
    /// GPX files to open.
    pub tracks: Vec<PathBuf>,
}

#[derive(Debug)]
pub enum Input {
    ServerAdded(Connection),
    SwitchServer(ServerId),
    /// The window came to the front, and a card may have been put in or taken out since.
    Focused,
    /// The window is to be closed while files are being uploaded.
    AskToClose,
    /// Close the window, whatever is running.
    Close,
    /// The row at this position in `App::pages_list` was selected.
    ShowPage(i32),
    /// Shows what is new in the library.
    Review,
    /// Shows what is new, as this many photos have no location and so nothing was uploaded.
    NeedsReview(usize),
    /// How many files in the library aren't in Immich.
    NotUploaded(usize),
    /// Shows the source at this position in the list.
    ShowSource(i32),
    ChooseSource,
    SourceChosen(PathBuf),
    SourceNamed(Source),
    Import(Source, After),
    /// What the page of a source asks for.
    SourcePage(source_page::Output),
    /// The comparison is over, and an import may follow.
    Compared(compare::Output),
    /// Sent by the row of the job with this ID.
    JobRow(usize, job_row::Output),
    /// Show a message. Sent by `toast::show` and `toast::show_error`.
    Toast(toast::Message),
    Cancel,
    OpenPreferences,
    PreferencesChanged(preferences::Output),
    Sync {
        unlocated: Unlocated,
        /// All files but these are left out, if given.
        only: Option<Vec<PathBuf>>,
    },
    /// Change metadata. The user has reviewed this.
    Edit {
        description: String,
        edits: Vec<PlannedEdit>,
    },
    /// Add locations to photos in the library.
    Geotag(library::Geotag),
    /// Use these GPX files or videos to add locations to photos.
    OpenTracks(Vec<PathBuf>),
    CloseGeotag,
    /// Open the viewer.
    View(viewer::Init),
    CloseViewer,
    /// Save a frame of a video in the library.
    SaveStill(Still),
    /// Make a video from another, in the library.
    MakeVideo(Order),
    /// Move these photos, which were saved from videos, to the trash.
    TrashFrames(Vec<PathBuf>),
    /// Whether the window fills the screen has changed.
    Fullscreen(bool),
    /// Undo a change to metadata. The description is that of the change.
    Undo {
        batch: i64,
        description: String,
    },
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
    /// There is no source, and nothing was ever imported.
    NeedsFirstSource,
    /// How many files in the source with this folder haven't been imported.
    NewFiles {
        folder: PathBuf,
        count: usize,
    },
    /// There was no import folder to sync, because nothing has been imported yet.
    NothingToSync,
    SyncEvent(SyncEvent),
    SyncEnded(Result<sync::Summary, SyncError>),
    ImportEvent(ImportEvent),
    ImportEnded(Result<import::Summary, ImportError>),
    EditEvent(EditEvent),
    EditEnded {
        result: Result<edit::Summary, EditError>,
        /// What was done, if it wasn't itself to undo something.
        description: Option<String>,
    },
    MakeEvent(MakeEvent),
    /// A video was made, and those that it replaces are in the trash.
    MakeEnded(Result<Made, MakeError>),
    /// These photos are in the trash now.
    FramesTrashed(Vec<PathBuf>),
    /// A frame of a video was saved as this photo.
    StillSaved(Result<PathBuf, StillError>),
}

#[relm4::component(pub)]
impl Component for App {
    /// The server to use, instead of the default one.
    type Init = Start;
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
            connect_fullscreened_notify[sender] => move |window| {
                sender.input(Input::Fullscreen(window.is_fullscreen()));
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
                            #[watch]
                            set_title: if model.needs_server() {
                                "Welcome to Picha"
                            } else {
                                "Add Your First Source"
                            },
                            #[watch]
                            set_description: Some(if model.needs_server() {
                                "Connect to your Immich server to get started."
                            } else {
                                "Choose a camera card, or any other folder to import photos and videos from. You can add \
                                 more later."
                            }),
                            set_vexpand: true,

                            // Limits how wide its content gets, and centres it when there is more room.
                            adw::Clamp {
                                set_maximum_size: 420,

                                gtk::Box {
                                    set_orientation: gtk::Orientation::Vertical,

                                    #[local_ref]
                                    welcome_form -> gtk::Box {
                                        #[watch]
                                        set_visible: model.needs_server(),
                                    },

                                    gtk::Button {
                                        set_label: "Choose Folder…",
                                        set_halign: gtk::Align::Center,
                                        add_css_class: "suggested-action",
                                        add_css_class: "pill",
                                        #[watch]
                                        set_visible: !model.needs_server(),
                                        connect_clicked => Input::ChooseSource,
                                    },
                                },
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
                        // Shows only the content, for as long as the viewer fills the screen.
                        #[watch]
                        set_collapsed: model.is_fullscreen && model.viewer.is_some(),
                        set_show_content: true,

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
                                            // Selecting the row of the page that is open already does nothing.
                                            connect_row_activated[sender] => move |_, _| sender.input(Input::CloseViewer),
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

                                        #[local_ref]
                                        pages_list -> gtk::ListBox {
                                            set_margin_top: 12,
                                            add_css_class: "navigation-sidebar",
                                            connect_row_selected[sender] => move |_, row| {
                                                // `None` when the selection moves to the other list.
                                                if let Some(row) = row {
                                                    sender.input(Input::ShowPage(row.index()));
                                                }
                                            },
                                            // Selecting the row of the page that is open already does nothing.
                                            connect_row_activated[sender] => move |_, _| sender.input(Input::CloseViewer),

                                            gtk::Box {
                                                set_spacing: 12,
                                                gtk::Image {
                                                    set_icon_name: Some("view-grid-symbolic"),
                                                },
                                                gtk::Label {
                                                    set_label: "Library",
                                                    set_xalign: 0.0,
                                                    set_hexpand: true,
                                                },
                                                gtk::Box {
                                                    set_spacing: 4,
                                                    add_css_class: "dim-label",
                                                    #[watch]
                                                    set_tooltip_text: Some(&format!("{} ready to upload", model.not_uploaded)),
                                                    #[watch]
                                                    set_visible: model.not_uploaded > 0,

                                                    gtk::Image {
                                                        set_icon_name: Some("document-send-symbolic"),
                                                        set_pixel_size: 12,
                                                    },
                                                    gtk::Label {
                                                        add_css_class: "caption",
                                                        add_css_class: "numeric",
                                                        #[watch]
                                                        set_label: &model.not_uploaded.to_string(),
                                                    },
                                                },
                                            },

                                            gtk::Box {
                                                set_spacing: 12,
                                                gtk::Image {
                                                    set_icon_name: Some("document-open-recent-symbolic"),
                                                },
                                                gtk::Label {
                                                    set_label: "History",
                                                    set_xalign: 0.0,
                                                },
                                            },
                                        },
                                    },
                                },

                                add_bottom_bar = &gtk::Box {
                                    set_orientation: gtk::Orientation::Vertical,
                                    set_spacing: 12,
                                    set_margin_all: 12,

                                    #[local_ref]
                                    jobs_box -> gtk::Box {
                                        set_orientation: gtk::Orientation::Vertical,
                                        set_spacing: 6,
                                        #[watch]
                                        set_visible: !model.jobs.is_empty(),
                                    },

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
                            #[local_ref]
                            set_child = pages -> gtk::Stack {
                                add_named: (model.library.widget(), Some("library")),
                                add_named: (model.source_page.widget(), Some("source")),
                                add_named: (model.history.widget(), Some("history")),
                                #[watch]
                                set_visible_child_name: match model.page {
                                    _ if model.viewer.is_some() => "viewer",
                                    Page::Library if model.geotag.is_some() => "geotag",
                                    Page::Library => "library",
                                    Page::Source(_) => "source",
                                    Page::History => "history",
                                },
                            },
                        },
                    },
                },
            },
        }
    }

    fn init(
        Start { server: id, tracks }: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        // Not in `main`, as GTK has to be running.
        relm4::set_global_css(include_str!("style.css"));
        let welcome_form = ServerForm::builder()
            .launch(Purpose::Add("Home".to_owned()))
            .forward(
                sender.input_sender(),
                |server_form::Output::Connected(connection)| Input::ServerAdded(connection),
            );
        let import_folder = import_folder().map_err(toast::show_error).ok();
        let (exiftool, serve_exiftool) = Exiftool::new();
        relm4::spawn(serve_exiftool);
        let mut model = App {
            welcome_form,
            server_id: id,
            server: ServerState::LookingUp,
            first_source: FirstSource::NotNeeded,
            server_menu: gio::Menu::new(),
            server_action: add_server_action(&root, &sender),
            latest_lookup: 0,
            sources: FactoryVecDeque::builder()
                .launch(gtk::ListBox::default())
                .detach(),
            library: Library::builder().launch(exiftool.clone()).forward(
                sender.input_sender(),
                |output| match output {
                    library::Output::Sync { unlocated, only } => Input::Sync { unlocated, only },
                    library::Output::Edit { description, edits } => {
                        Input::Edit { description, edits }
                    }
                    library::Output::Geotag(photos) => Input::Geotag(photos),
                    library::Output::View(files) => Input::View(files),
                    library::Output::TrashFrames(photos) => Input::TrashFrames(photos),
                    library::Output::Cancel => Input::Cancel,
                    library::Output::NeedsReview(photos) => Input::NeedsReview(photos),
                    library::Output::NotUploaded(count) => Input::NotUploaded(count),
                },
            ),
            source_page: SourcePage::builder()
                .launch(exiftool.clone())
                .forward(sender.input_sender(), Input::SourcePage),
            geotag: None,
            viewer: None,
            is_fullscreen: false,
            history: History::builder().launch(()).forward(
                sender.input_sender(),
                |history::Output::Undo { batch, description }| Input::Undo { batch, description },
            ),
            pages: gtk::Stack::default(),
            pages_list: gtk::ListBox::default(),
            page: Page::Library,
            page_state: PageState::default(),
            not_uploaded: 0,
            after_import: After::Nothing,
            add_source: None,
            compare: None,
            preferences: None,
            preferences_action: add_preferences_action(&root, &sender),
            import_folder,
            jobs: Vec::new(),
            jobs_box: gtk::Box::default(),
            next_job: 0,
            job: None,
            cancel: CancellationToken::new(),
            commands: None,
            keep_awake: false,
            awake_cookie: None,
            asks_to_close: Rc::default(),
            closes_after_job: false,
            status: String::new(),
            percent: 0,
            toasts: adw::ToastOverlay::new(),
            sources_error: None,
            exiftool,
        };
        hold_closing(&root, &sender, Rc::clone(&model.asks_to_close));
        model.look_up_server(&sender);
        load_sources(&sender);
        model.load_library();
        model.open_tracks(tracks);
        menu::add_actions(&root);
        // Stripes the title bar, to tell a debug build from an installed Picha.
        root.set_class_active("devel", folders::IS_DEV);
        let menu = menu::main_menu();
        let welcome_form = model.welcome_form.widget();
        let sources_list = model.sources.widget();
        let toasts = &model.toasts;
        let pages = &model.pages;
        let pages_list = &model.pages_list;
        let jobs_box = &model.jobs_box;
        let widgets = view_output!();
        // Not any earlier, as that sets the size it has at first.
        window_size::restore(&root);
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
                    self.look_up_server(&sender);
                }
            }
            Input::AskToClose => {
                // Once that is answered, the window only waits for the job to stop.
                if let Some(job) = self.job.as_ref().filter(|_| !self.closes_after_job) {
                    ask_to_close(job, &sender, root);
                }
            }
            Input::Close => self.close(root),
            Input::Focused => {
                relm4::main_application().withdraw_notification(UPLOAD_NOTIFICATION);
                load_sources(&sender);
                self.load_library();
                self.source_page.emit(source_page::Input::Reload);
            }
            Input::PreferencesChanged(preferences::Output::Sources) => load_sources(&sender),
            Input::ShowPage(HISTORY_ROW) => self.show_page(Page::History),
            Input::ShowPage(_) => self.show_page(Page::Library),
            Input::Review => self.show_new_files(),
            Input::NeedsReview(photos) => {
                self.show_new_files();
                toast::show(match photos {
                    1 => "Not uploaded yet · 1 photo has no location".to_owned(),
                    _ => format!("Not uploaded yet · {photos} photos have no location"),
                });
            }
            Input::NotUploaded(count) => self.not_uploaded = count,
            Input::ShowSource(index) => {
                let row = usize::try_from(index)
                    .ok()
                    .and_then(|index| self.sources.get(index));
                if let Some(row) = row {
                    self.show_page(Page::Source(row.source.folder.clone()));
                }
            }
            Input::ChooseSource => {
                let on_chosen = move |folder| sender.input(Input::SourceChosen(folder));
                let title = "Choose a Folder to Import From";
                let start = mounted_cards();
                choose_folder(title, Some(root.upcast_ref()), start.as_deref(), on_chosen);
            }
            Input::SourceChosen(folder) => self.name_source(folder, &sender, root),
            Input::SourceNamed(source) => {
                sender.spawn_oneshot_command(move || CommandOutput::Sources(sources::add(&source)));
            }
            Input::Toast(message) => self.toasts.add_toast(message.into_toast()),
            Input::Cancel => self.stop_job(),
            Input::JobRow(id, output) => self.follow_row(id, output, &sender),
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
            Input::Import(source, after) => {
                self.compare(source, after, false, None, &sender, root);
            }
            Input::SourcePage(output) => self.follow_source_page(output, &sender, root),
            Input::Compared(output) => self.compared(output, &sender),
            Input::Sync { unlocated, only } => self.start_sync(unlocated, only, &sender),
            Input::Edit { description, edits } => {
                // Otherwise it isn't started, and can be tried again from there.
                if self.job.is_none() {
                    self.close_geotag();
                }
                let work = EditWork::Apply {
                    description: description.clone(),
                    edits,
                };
                self.start_edit(work, description, &sender);
            }
            Input::Geotag(photos) => self.open_geotag(photos, &sender),
            Input::OpenTracks(tracks) => self.open_tracks(tracks),
            Input::CloseGeotag => self.close_geotag(),
            Input::View(files) => self.open_viewer(files, &sender),
            Input::SaveStill(still) => self.save_still(still, &sender),
            Input::MakeVideo(order) => self.start_making(order, &sender),
            Input::TrashFrames(photos) => self.trash_frames(photos, &sender),
            Input::CloseViewer => self.go_back_from_viewer(),
            Input::Fullscreen(is_fullscreen) => self.set_fullscreen(is_fullscreen),
            Input::Undo { batch, description } => {
                let title = edit::undo_description(&description);
                self.start_edit(EditWork::Undo(batch), title, &sender);
            }
        }
        self.update_pages();
    }

    fn update_cmd(
        &mut self,
        message: CommandOutput,
        sender: ComponentSender<Self>,
        root: &Self::Root,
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
                if !rows.is_empty() {
                    self.first_source = FirstSource::NotNeeded;
                }
                self.show_sources(rows);
                self.count_new_files(&sender);
            }
            CommandOutput::NewFiles { folder, count } => {
                if let Some(index) = self
                    .sources
                    .iter()
                    .position(|row| row.source.folder == folder)
                {
                    self.sources.send(index, sources::Input::NewFiles(count));
                }
            }
            CommandOutput::Sources(Err(error)) => self.show_sources_error(error),
            CommandOutput::NeedsFirstSource => self.first_source = FirstSource::Needed,
            CommandOutput::NothingToSync => {
                self.end_job(Outcome::Completed, Afterwards::Remove);
                toast::show("Nothing has been imported yet");
            }
            CommandOutput::ImportEvent(event) => self.follow_import(event),
            CommandOutput::ImportEnded(result) => {
                self.import_ended(result, &sender);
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
                self.tell_running_job(job_row::Input::Sync(event));
            }
            CommandOutput::SyncEnded(result) => {
                // Files can also have been deleted from Immich.
                self.load_library();
                self.sync_ended(result, root);
            }
            CommandOutput::FramesTrashed(photos) if photos.is_empty() => {}
            CommandOutput::FramesTrashed(photos) => {
                toast::show(trashed_message(&photos));
                self.load_library();
            }
            CommandOutput::StillSaved(Ok(path)) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                toast::show_saved_frame(format!("Saved {name} to the library"), path.clone());
                self.load_library();
            }
            CommandOutput::StillSaved(Err(StillError::Exists(_))) => {
                toast::show("This frame is already in the library");
            }
            CommandOutput::StillSaved(Err(error)) => toast::show_error(error),
            CommandOutput::MakeEvent(event) => {
                self.tell_running_job(job_row::Input::Make(event));
            }
            CommandOutput::MakeEnded(result) => {
                if let Ok(made) = &result {
                    toast::show(made_message(made));
                    self.load_library();
                }
                let has_failed = !matches!(result, Ok(_) | Err(MakeError::Cancelled));
                let outcome = Outcome::from(result.map(|_| ()));
                self.end_job(outcome, Afterwards::keep(has_failed));
            }
            CommandOutput::EditEvent(event) => self.tell_running_job(job_row::Input::Edit(event)),
            CommandOutput::EditEnded {
                result,
                description,
            } => {
                self.edit_ended(result, description, &sender);
            }
        }
        if self.closes_after_job {
            self.close(root);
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
        debug!(
            "using the server {} at {}",
            connection.id, connection.address
        );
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

    /// Whether to show the welcome screen.
    fn needs_setup(&self) -> bool {
        self.needs_server()
            // Until the server is looked up, it isn't known which step comes first.
            || self.first_source == FirstSource::Needed && !matches!(self.server, ServerState::LookingUp)
    }

    fn needs_server(&self) -> bool {
        matches!(self.server, ServerState::NotSetUp)
    }

    fn show_new_files(&mut self) {
        self.show_page(Page::Library);
        self.library.emit(library::Input::ShowNew);
    }

    fn show_page(&mut self, page: Page) {
        self.close_viewer();
        if self.page != page {
            match page {
                Page::Library => self.library.emit(library::Input::Opening),
                Page::Source(_) => self.source_page.emit(source_page::Input::Opening),
                Page::History => self.history.emit(history::Input::Reload),
            }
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
            Page::Source(folder) => (sources, pages, self.source_index(folder)),
            Page::History => (pages, sources, Some(HISTORY_ROW)),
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
            Page::Source(_) => self
                .open_source()
                .map_or_default(|row| row.source.name.clone()),
            Page::History => "History".to_owned(),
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
        self.update_retries();
        let state = PageState {
            can_sync: self.can_sync(),
            library_activity: self.activity(|job| matches!(job, Job::Sync { .. } | Job::Edit)),
            source: self.open_source().cloned(),
            source_activity: self.activity(|job| {
                matches!((job.source(), &self.page), (Some(from), Page::Source(open)) if from == open)
            }),
            import_folder: self.import_folder.clone(),
            is_busy: self.job.is_some(),
        };
        if state == self.page_state {
            return;
        }
        self.library.emit(library::Input::Show {
            can_sync: state.can_sync,
            activity: state.library_activity.clone(),
        });
        if let Some(row) = state.source.clone() {
            self.source_page.emit(source_page::Input::Show {
                row,
                import_folder: state.import_folder.clone(),
                can_sync: state.can_sync,
                activity: state.source_activity.clone(),
            });
        }
        self.history.emit(history::Input::Busy(state.is_busy));
        self.page_state = state;
    }

    fn show_sources(&mut self, mut rows: Vec<SourceRow>) {
        for row in &mut rows {
            // They are counted again afterwards, and the old number is better than none until then.
            if let Some(old) = self.sources.iter().find(|old| old.source == row.source) {
                row.new_files = old.new_files;
            }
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

    /// Counts the new files of each source in the background, as looking through a card can take a while.
    fn count_new_files(&self, sender: &ComponentSender<Self>) {
        let folders: Vec<PathBuf> = self
            .sources
            .iter()
            .filter(|row| row.is_available)
            .map(|row| row.source.folder.clone())
            .collect();
        sender.spawn_command(move |output| {
            let result = sources::count_new(&folders, |folder, count| {
                output.emit(CommandOutput::NewFiles { folder, count });
            });
            if let Err(error) = result {
                warn!("could not count the new files: {error:#}");
            }
        });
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
            .launch(add_source::Init {
                source: Source::from_folder(folder),
                import_folder: self.import_folder.clone(),
            })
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

    fn open_geotag(&mut self, photos: library::Geotag, sender: &ComponentSender<Self>) {
        let Some(folder) = self.import_folder.clone() else {
            return;
        };
        self.close_geotag();
        let page = Geotag::builder()
            .launch(geotag::Init {
                folder,
                exiftool: self.exiftool.clone(),
                thumbnails: photos.thumbnails,
                files: photos.files,
                paired: photos.paired,
            })
            .forward(sender.input_sender(), |output| match output {
                geotag::Output::Close => Input::CloseGeotag,
                geotag::Output::Write { description, edits } => Input::Edit { description, edits },
            });
        if !photos.tracks.is_empty() {
            page.emit(geotag::Input::TracksChosen(photos.tracks));
        }
        self.pages.add_named(page.widget(), Some("geotag"));
        self.geotag = Some(page);
        self.show_page(Page::Library);
    }

    /// Adds the tracks to the page for adding locations, which is opened first if it isn't yet.
    fn open_tracks(&mut self, tracks: Vec<PathBuf>) {
        if tracks.is_empty() {
            return;
        }
        match &self.geotag {
            Some(page) => {
                page.emit(geotag::Input::TracksChosen(tracks));
                self.show_page(Page::Library);
            }
            None => self.library.emit(library::Input::OpenTracks(tracks)),
        }
    }

    fn close_geotag(&mut self) {
        if let Some(page) = self.geotag.take() {
            // Otherwise nothing would be shown once the page is gone.
            self.pages.set_visible_child_name("library");
            self.pages.remove(page.widget());
        }
    }

    fn open_viewer(&mut self, files: viewer::Init, sender: &ComponentSender<Self>) {
        self.close_viewer();
        let viewer = Viewer::builder()
            .launch(files.with_import_folder(self.import_folder.clone()))
            .forward(sender.input_sender(), |output| match output {
                viewer::Output::Close => Input::CloseViewer,
                viewer::Output::Save(still) => Input::SaveStill(still),
                viewer::Output::MakeVideo(order) => Input::MakeVideo(order),
                viewer::Output::UseTrack(video) => Input::OpenTracks(vec![video]),
            });
        viewer.emit(viewer::Input::Fullscreen(self.is_fullscreen));
        self.pages.add_named(viewer.widget(), Some("viewer"));
        self.viewer = Some(viewer);
    }

    fn save_still(&self, still: Still, sender: &ComponentSender<Self>) {
        let Some(folder) = self.import_folder.clone() else {
            toast::show("The import folder isn’t known, so nothing was saved");
            return;
        };
        let exiftool = self.exiftool.clone();
        sender.oneshot_command(async move {
            let save = async {
                let database = Database::open_default()?;
                still::save(&exiftool, database, &folder, still).await
            };
            CommandOutput::StillSaved(save.await)
        });
    }

    /// Moves photos that were saved from videos to the trash. Leaves anything else alone.
    fn trash_frames(&self, mut photos: Vec<PathBuf>, sender: &ComponentSender<Self>) {
        // It could be uploading them, or changing their metadata.
        if self.job.is_some() {
            toast::show("Wait until the other job is done, then try again");
            return;
        }
        photos.retain(|photo| still::is_still(photo));
        sender.spawn_oneshot_command(move || {
            photos.retain(|photo| move_to_trash(photo));
            CommandOutput::FramesTrashed(photos)
        });
    }

    fn set_fullscreen(&mut self, is_fullscreen: bool) {
        self.is_fullscreen = is_fullscreen;
        if let Some(viewer) = &self.viewer {
            viewer.emit(viewer::Input::Fullscreen(is_fullscreen));
        }
    }

    /// Closes the viewer, and shows the file it had open on the page below.
    fn go_back_from_viewer(&mut self) {
        let Some(viewer) = &self.viewer else {
            return;
        };
        let path = viewer.model().file().path.clone();
        self.close_viewer();
        match self.page {
            Page::Library => self.library.emit(library::Input::Reveal(path)),
            Page::Source(_) => self.source_page.emit(source_page::Input::Reveal(path)),
            Page::History => {}
        }
    }

    fn close_viewer(&mut self) {
        if let Some(viewer) = self.viewer.take() {
            // The next page has no button to leave the full screen.
            if let Some(window) = self.pages.root().and_downcast::<gtk::Window>() {
                window.unfullscreen();
            }
            self.pages.remove(viewer.widget());
        }
    }

    fn can_sync(&self) -> bool {
        matches!(self.server, ServerState::Ready(_))
            && self.import_folder.is_some()
            && self.job.is_none()
    }

    /// What to show about the job that is running on the page it belongs to, if `is_here` says it is that page.
    fn activity(&self, is_here: impl FnOnce(&Job) -> bool) -> Activity {
        match &self.job {
            None => Activity::Idle,
            Some(job) if is_here(job) => Activity::Here {
                status: self.status.clone(),
                percent: self.percent,
                is_stopping: self.cancel.is_cancelled(),
            },
            Some(_) => Activity::Elsewhere,
        }
    }

    fn set_job(&mut self, job: Option<Job>) {
        // Otherwise the import folder or server could be changed while it is in use.
        self.preferences_action.set_enabled(job.is_none());
        self.server_action.set_enabled(job.is_none());
        let is_upload = matches!(job, Some(Job::Sync { .. }));
        let is_making = matches!(job, Some(Job::MakeVideo(_)));
        self.asks_to_close.set(job.is_some());
        self.stay_awake(is_making || (is_upload && self.keep_awake));
        self.job = job;
        self.percent = 0;
        FIRST_STATUS.clone_into(&mut self.status);
    }

    /// Records what is running, and adds a row for it.
    fn start_job(&mut self, job: Job, kind: job_row::Kind, sender: &ComponentSender<Self>) {
        self.remove_jobs(|entry| entry.afterwards == Some(Afterwards::KeepUntilNext));
        let id = self.next_job;
        self.next_job += 1;
        let row = JobRow::builder()
            .launch(kind)
            .forward(sender.input_sender(), move |output| {
                Input::JobRow(id, output)
            });
        self.jobs_box.prepend(row.widget());
        self.jobs.push(JobEntry {
            id,
            job: job.clone(),
            row,
            can_retry: false,
            afterwards: None,
        });
        self.set_job(Some(job));
        self.cancel = CancellationToken::new();
    }

    /// Keeps the computer from going to sleep by itself, or no longer does.
    fn stay_awake(&mut self, is_needed: bool) {
        let application = relm4::main_application();
        if is_needed && self.awake_cookie.is_none() {
            let cookie = application.inhibit(
                application.active_window().as_ref(),
                gtk::ApplicationInhibitFlags::SUSPEND,
                Some("Uploading or exporting"),
            );
            // 0 means that the desktop can't do this.
            self.awake_cookie = (cookie != 0).then_some(cookie);
        } else if !is_needed && let Some(cookie) = self.awake_cookie.take() {
            application.uninhibit(cookie);
        }
    }

    /// Stops what is running and closes the window, at once or after the last file.
    fn close(&mut self, window: &adw::ApplicationWindow) {
        self.stop_job();
        self.closes_after_job = match self.job {
            // They finish the file they are at, and an unfinished video is deleted, which can be huge.
            Some(Job::Import(_) | Job::ImportOnly(..) | Job::Edit | Job::MakeVideo(_)) => true,
            Some(Job::Sync { .. }) | None => false,
        };
        if !self.closes_after_job {
            self.asks_to_close.set(false);
            window.close();
        }
    }

    fn stop_job(&self) {
        self.cancel.cancel();
        self.tell_running_job(job_row::Input::Stopping);
    }

    /// Does what the row of the job with this ID asks for.
    fn follow_row(&mut self, id: usize, output: job_row::Output, sender: &ComponentSender<Self>) {
        match output {
            job_row::Output::Cancel => self.stop_job(),
            job_row::Output::Progress { status, percent } => {
                // The last one can arrive after the job has ended.
                if self.job.is_some() && self.jobs.last().is_some_and(|entry| entry.id == id) {
                    self.status = status;
                    self.percent = percent;
                }
            }
            job_row::Output::Dismiss => self.remove_jobs(|entry| entry.id == id),
            job_row::Output::Retry => self.retry(id, sender),
            job_row::Output::RetryFile(file) => self.retry_file(id, file, sender),
            job_row::Output::Steer(command) => {
                match command {
                    // It may stay paused for days.
                    sync::Command::Pause => self.stay_awake(false),
                    sync::Command::Resume => self.stay_awake(self.keep_awake),
                    sync::Command::Retry(_) | sync::Command::TryServer => {}
                }
                if let Some(commands) = &self.commands {
                    // Fails if the upload has just ended.
                    let _ = commands.send(command);
                }
            }
        }
    }

    fn tell_running_job(&self, input: job_row::Input) {
        if self.job.is_some()
            && let Some(entry) = self.jobs.last()
        {
            entry.row.emit(input);
        }
    }

    fn follow_import(&self, event: ImportEvent) {
        if let ImportEvent::Imported { from: path, .. }
        | ImportEvent::Skipped {
            path,
            reason:
                import::SkipReason::AlreadyImported
                | import::SkipReason::Duplicate
                | import::SkipReason::InImmich,
        } = &event
        {
            self.source_page
                .emit(source_page::Input::Imported(path.clone()));
        }
        self.tell_running_job(job_row::Input::Import(event));
    }

    fn import_ended(
        &mut self,
        result: Result<import::Summary, ImportError>,
        sender: &ComponentSender<Self>,
    ) {
        self.load_library();
        self.source_page.emit(source_page::Input::Reload);
        self.count_new_files(sender);
        let is_open = matches!(
            (self.job.as_ref().and_then(Job::source), &self.page),
            (Some(from), Page::Source(open)) if from == open
        );
        let has_failures = !matches!(&result, Ok(summary) if summary.failed == 0);
        let imported = result.as_ref().map_or(0, |summary| summary.imported);
        let declined = result.as_ref().map_or(0, |summary| summary.declined);
        let for_upload = result.as_ref().map_or(0, |summary| summary.for_upload);
        let left_out = result.as_ref().map_or(0, |summary| summary.left_out);
        self.tell_running_job(job_row::Input::ForUpload {
            ready: for_upload,
            left_out,
        });
        let is_decline =
            matches!(&self.job, Some(Job::ImportOnly(_, compared)) if compared.only_declines());
        if is_open {
            let filter = if imported == 0 && declined > 0 {
                Filter::LeftOut
            } else {
                Filter::Done
            };
            self.source_page
                .emit(source_page::Input::Ended { for_upload, filter });
        }
        let uploads_next = self.after_import == After::Upload
            && matches!(&result, Ok(summary) if !summary.is_cancelled);
        let outcome = Outcome::from(result);
        if !has_failures {
            let text = match (&outcome, imported) {
                (Outcome::Cancelled, _) if is_decline => {
                    format!("Cancelled · {declined} won’t be imported")
                }
                (_, 0) if declined > 0 => format!("{} won’t be imported", items(declined)),
                (Outcome::Cancelled, _) => {
                    format!("Import cancelled · {imported} imported")
                }
                (_, 0) => "Nothing new to import".to_owned(),
                _ if for_upload == 0 => format!("{imported} imported, none to upload"),
                _ => format!("{imported} imported"),
            };
            // The library shows the new files, and the page of the source has its own button for them.
            if for_upload > 0 && self.page != Page::Library && !is_open && !uploads_next {
                toast::show_with_review(text);
            } else {
                toast::show(text);
            }
        }
        let afterwards = if uploads_next {
            Afterwards::KeepForUpload
        } else {
            Afterwards::keep(has_failures)
        };
        self.end_job(outcome, afterwards);
        if uploads_next {
            self.library.emit(library::Input::UploadWhenLocated);
        }
    }

    fn sync_ended(
        &mut self,
        result: Result<sync::Summary, SyncError>,
        window: &adw::ApplicationWindow,
    ) {
        if !window.is_active() {
            notify_of_upload(&result);
        }
        let has_failures = !matches!(&result, Ok(summary) if summary.failed == 0);
        if let Ok(summary) = &result
            && !has_failures
        {
            toast::show(upload_message(summary));
        }
        self.end_job(Outcome::from(result), Afterwards::keep(has_failures));
    }

    fn edit_ended(
        &mut self,
        result: Result<edit::Summary, EditError>,
        description: Option<String>,
        sender: &ComponentSender<Self>,
    ) {
        self.load_library();
        // An original that is linked to an imported file was changed too.
        self.source_page.emit(source_page::Input::Reload);
        self.count_new_files(sender);
        let has_failures = !matches!(&result, Ok(summary) if summary.failed == 0);
        if let Ok(summary) = &result
            && !has_failures
        {
            let text = edit_message(summary);
            match (summary.batch, description) {
                (Some(batch), Some(description)) if summary.changed > 0 => {
                    toast::show_with_undo(text, batch, description);
                }
                _ => toast::show(text),
            }
        }
        self.end_job(Outcome::from(result), Afterwards::keep(has_failures));
    }

    /// Ends the job that was running. Its row stays, along with its details.
    fn end_job(&mut self, outcome: Outcome, afterwards: Afterwards) {
        let is_cancelled = outcome == Outcome::Cancelled;
        self.tell_running_job(job_row::Input::Ended(outcome));
        // Changes to files that were uploaded can't be undone any more either.
        self.history.emit(history::Input::Reload);
        self.set_job(None);
        let Some(ended) = self.jobs.last() else {
            return;
        };
        let (id, job) = (ended.id, ended.job.clone());
        self.remove_jobs(|entry| {
            if entry.id == id {
                afterwards == Afterwards::Remove
            } else {
                // The new one went over the same files again, unless it was cancelled.
                job.covers(&entry.job) && !is_cancelled
            }
        });
        for entry in &mut self.jobs {
            if entry.id == id {
                entry.afterwards = Some(afterwards);
            } else if entry.afterwards == Some(Afterwards::KeepForUpload) {
                entry.afterwards = Some(Afterwards::KeepUntilNext);
            }
        }
    }

    fn remove_jobs(&mut self, should_remove: impl Fn(&JobEntry) -> bool) {
        for entry in self.jobs.extract_if(.., |entry| should_remove(entry)) {
            self.jobs_box.remove(entry.row.widget());
        }
    }

    /// Tells the rows whether their jobs can be started again, if that has changed.
    fn update_retries(&mut self) {
        let can_retry: Vec<bool> = self
            .jobs
            .iter()
            .map(|entry| self.can_start(&entry.job))
            .collect();
        for (entry, can_retry) in self.jobs.iter_mut().zip(can_retry) {
            if entry.can_retry != can_retry {
                entry.can_retry = can_retry;
                entry.row.emit(job_row::Input::CanRetry(can_retry));
            }
        }
    }

    fn can_start(&self, job: &Job) -> bool {
        match job {
            Job::Import(folder) | Job::ImportOnly(folder, _) => {
                self.job.is_none()
                    && self.import_folder.is_some()
                    && self
                        .sources
                        .iter()
                        .any(|row| row.is_available && row.source.folder == *folder)
            }
            Job::Sync { server, .. } => self.can_sync() && self.server_id.as_ref() == Some(server),
            Job::Edit | Job::MakeVideo(_) => false,
        }
    }

    /// Starts a job again, with a new row instead of the old one.
    fn retry(&mut self, id: usize, sender: &ComponentSender<Self>) {
        let Some(entry) = self.jobs.iter().find(|entry| entry.id == id) else {
            return;
        };
        let job = entry.job.clone();
        if !self.can_start(&job) {
            return;
        }
        self.remove_jobs(|entry| entry.id == id);
        match job {
            Job::Import(folder) => {
                let row = self.sources.iter().find(|row| row.source.folder == folder);
                if let Some(source) = row.map(|row| row.source.clone()) {
                    sender.input(Input::Import(source, After::Nothing));
                }
            }
            Job::ImportOnly(folder, compared) => {
                let row = self.sources.iter().find(|row| row.source.folder == folder);
                if let Some(source) = row.map(|row| row.source.clone()) {
                    self.start_import(source, After::Nothing, *compared, sender);
                }
            }
            Job::Sync {
                unlocated, only, ..
            } => self.start_sync(unlocated, only, sender),
            Job::Edit | Job::MakeVideo(_) => {}
        }
    }

    /// Starts an upload of a file that failed in the job with this ID, which has ended.
    fn retry_file(&mut self, id: usize, file: PathBuf, sender: &ComponentSender<Self>) {
        let Some(entry) = self.jobs.iter().find(|entry| entry.id == id) else {
            return;
        };
        if let Job::Sync { unlocated, .. } = entry.job
            && self.can_start(&entry.job)
        {
            self.start_sync(unlocated, Some(vec![file]), sender);
        }
    }

    /// Does what the page of a source asks for.
    fn follow_source_page(
        &mut self,
        output: source_page::Output,
        sender: &ComponentSender<Self>,
        window: &adw::ApplicationWindow,
    ) {
        match output {
            source_page::Output::Import(source, after) => {
                self.compare(source, after, false, None, sender, window);
            }
            source_page::Output::Compare(source) => {
                self.compare(source, After::Nothing, true, None, sender, window);
            }
            source_page::Output::ImportRejected(source, path) => {
                self.import_rejected(source, path, sender);
            }
            source_page::Output::Decline(source, files) => {
                let compared = Compared {
                    declined: files.clone(),
                    only: Some(files),
                    ..Compared::default()
                };
                self.start_import(source, After::Nothing, compared, sender);
            }
            source_page::Output::ImportDeclined(source, files) => {
                self.compare(source, After::Nothing, false, Some(files), sender, window);
            }
            source_page::Output::Cancel => self.stop_job(),
            source_page::Output::Review => sender.input(Input::Review),
            source_page::Output::View(files) => self.open_viewer(files, sender),
        }
    }

    /// Finds out which files of a source are in Immich already. Unless there is something to ask, an import follows.
    fn compare(
        &mut self,
        source: Source,
        after: After,
        is_asked_for: bool,
        only: Option<HashSet<PathBuf>>,
        sender: &ComponentSender<Self>,
        window: &adw::ApplicationWindow,
    ) {
        // A second click can arrive while it is still looking.
        if self.job.is_some() || self.compare.is_some() {
            return;
        }
        let server = match (&self.server, &self.server_id) {
            (ServerState::Ready(server), Some(id)) => Some((id.clone(), server.client.clone())),
            _ => None,
        };
        let dialog = Compare::builder()
            .launch(compare::Init {
                source,
                after,
                is_asked_for,
                only,
                server,
                window: window.clone(),
            })
            .forward(sender.input_sender(), Input::Compared);
        self.compare = Some(dialog);
    }

    fn compared(&mut self, output: compare::Output, sender: &ComponentSender<Self>) {
        self.compare = None;
        if let compare::Output::Import(source, after, compared) = output {
            self.start_import(source, after, *compared, sender);
        }
    }

    fn import_rejected(&mut self, source: Source, path: PathBuf, sender: &ComponentSender<Self>) {
        if self.job.is_some() {
            self.count_new_files(sender);
            toast::show("Marked as new, to import once the current job is done");
            return;
        }
        let compared = Compared {
            only: Some(HashSet::from([path])),
            ..Compared::default()
        };
        self.start_import(source, After::Nothing, compared, sender);
    }

    /// Runs an import in the background, which reports back through `update_cmd`.
    fn start_import(
        &mut self,
        source: Source,
        after: After,
        compared: Compared,
        sender: &ComponentSender<Self>,
    ) {
        // A second click can arrive before the buttons are disabled.
        if self.job.is_some() {
            return;
        }
        let Some(import_folder) = self.import_folder.clone() else {
            return;
        };
        self.after_import = after;
        let (folder, name) = (source.folder.clone(), source.name.clone());
        let job = if compared.only.is_some() {
            Job::ImportOnly(folder, Box::new(compared.clone()))
        } else {
            Job::Import(folder)
        };
        let kind = if compared.only_declines() {
            job_row::Kind::Decline(name)
        } else {
            job_row::Kind::Import(name)
        };
        self.start_job(job, kind, sender);

        let cancel = self.cancel.clone();
        sender.spawn_command(move |output| {
            let result = run_import(&compared, &source.folder, &import_folder, &cancel, &output);
            output.emit(CommandOutput::ImportEnded(result));
        });
    }

    /// Runs a sync in the background, which reports back through `update_cmd`.
    fn start_sync(
        &mut self,
        unlocated: Unlocated,
        only: Option<Vec<PathBuf>>,
        sender: &ComponentSender<Self>,
    ) {
        // A second click can arrive before the buttons are disabled.
        if self.job.is_some() {
            return;
        }
        let (ServerState::Ready(server), Some(id), Some(folder)) = (
            &self.server,
            self.server_id.clone(),
            self.import_folder.clone(),
        ) else {
            return;
        };
        let client = server.client.clone();
        let kind = job_row::Kind::Sync(server.name.clone());
        let job = Job::Sync {
            server: id.clone(),
            unlocated,
            only: only.clone(),
        };
        let config = upload_config();
        self.keep_awake = config.keep_awake;
        let options = sync::Options {
            unlocated,
            concurrency: config.concurrency(),
            only,
        };
        self.start_job(job, kind, sender);

        let (commands_sender, commands) = mpsc::unbounded_channel();
        self.commands = Some(commands_sender);
        let controls = Controls {
            cancel: self.cancel.clone(),
            commands,
        };
        sender.command(move |output, shutdown| {
            shutdown
                .register(run_sync(client, id, folder, options, controls, output))
                .drop_on_shutdown()
        });
    }

    /// Makes a video in the background, which reports back through `update_cmd`.
    fn start_making(&mut self, order: Order, sender: &ComponentSender<Self>) {
        if self.job.is_some() {
            toast::show("Wait until the other job is done, then try again");
            return;
        }
        let Some(folder) = self.import_folder.clone() else {
            toast::show("The import folder isn’t known, so nothing was made");
            return;
        };
        let original = order.original.path.clone();
        let kind = job_row::Kind::Make(progress::name(&original));
        self.start_job(Job::MakeVideo(original), kind, sender);

        let (exiftool, cancel) = (self.exiftool.clone(), self.cancel.clone());
        sender.command(move |output, _| async move {
            let events = output.clone();
            let on_event = move |event| events.emit(CommandOutput::MakeEvent(event));
            let make = async {
                let database = Database::open_default()?;
                make_video::make_for_library(&exiftool, database, &folder, order, on_event, cancel)
                    .await
            };
            let result = make.await;
            if let Ok(made) = &result {
                for video in &made.replaced {
                    move_to_trash(video);
                }
            }
            output.emit(CommandOutput::MakeEnded(result));
        });
    }

    /// Changes metadata in the background, which reports back through `update_cmd`.
    fn start_edit(&mut self, work: EditWork, title: String, sender: &ComponentSender<Self>) {
        if self.job.is_some() {
            toast::show("Wait until the other job is done, then try again");
            return;
        }
        let Some(folder) = self.import_folder.clone() else {
            return;
        };
        self.start_job(Job::Edit, job_row::Kind::Edit(title), sender);

        let (exiftool, cancel) = (self.exiftool.clone(), self.cancel.clone());
        sender.command(move |output, shutdown| {
            shutdown
                .register(run_edit(exiftool, folder, work, cancel, output))
                .drop_on_shutdown()
        });
    }
}

fn run_import(
    compared: &Compared,
    source: &Path,
    import_folder: &Path,
    cancel: &CancellationToken,
    output: &Sender<CommandOutput>,
) -> Result<import::Summary, ImportError> {
    let database = Database::open_default()?;
    let now = ZonedDateTime::now();
    let on_event = |event| output.emit(CommandOutput::ImportEvent(event));
    import_compared(
        compared,
        &database,
        source,
        import_folder,
        &now,
        cancel,
        on_event,
    )
}

async fn run_sync(
    client: Client,
    server: ServerId,
    folder: PathBuf,
    options: sync::Options,
    controls: Controls,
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
    let (result, ()) = tokio::join!(
        sync(&client, records, &folder, &options, controls, events),
        forward
    );
    output.emit(CommandOutput::SyncEnded(result));
}

async fn run_edit(
    exiftool: Exiftool,
    folder: PathBuf,
    work: EditWork,
    cancel: CancellationToken,
    output: Sender<CommandOutput>,
) {
    let (events, mut receiver) = mpsc::channel(100);
    let forward = async {
        while let Some(event) = receiver.recv().await {
            output.emit(CommandOutput::EditEvent(event));
        }
    };
    let (result, description) = match (Database::open_default(), work) {
        (Err(error), _) => (Err(error.into()), None),
        (Ok(database), EditWork::Apply { description, edits }) => {
            let apply = edit::apply(
                &exiftool,
                database,
                &folder,
                &description,
                edits,
                &cancel,
                events,
            );
            let (result, ()) = tokio::join!(apply, forward);
            (result, Some(description))
        }
        (Ok(database), EditWork::Undo(batch)) => {
            let undo = edit::undo(&exiftool, database, &folder, batch, &cancel, events);
            let (result, ()) = tokio::join!(undo, forward);
            (result, None)
        }
    };
    output.emit(CommandOutput::EditEnded {
        result,
        description,
    });
}

/// Says how a change to metadata went in which nothing failed.
fn edit_message(summary: &edit::Summary) -> String {
    let changed = items(summary.changed);
    if summary.is_cancelled {
        format!("Cancelled · {changed} changed")
    } else {
        format!("{changed} changed")
    }
}

/// Sends `Input::AskToClose` instead of closing the window, while `asks_to_close` says so. Saves its size when it closes.
fn hold_closing(
    window: &adw::ApplicationWindow,
    sender: &ComponentSender<App>,
    asks_to_close: Rc<Cell<bool>>,
) {
    let sender = sender.clone();
    window.connect_close_request(move |window| {
        if asks_to_close.get() {
            sender.input(Input::AskToClose);
            // Leaves the window open.
            glib::Propagation::Stop
        } else {
            window_size::save(window);
            glib::Propagation::Proceed
        }
    });
}

/// Asks whether to close the window while this job is running.
fn ask_to_close(job: &Job, sender: &ComponentSender<App>, window: &adw::ApplicationWindow) {
    let (title, text, stay) = match job {
        Job::ImportOnly(_, compared) if compared.only_declines() => (
            "Stop Leaving Files Out?",
            "Picha hasn’t read all of them yet. The rest still count as new.",
            "Keep Going",
        ),
        Job::Import(_) | Job::ImportOnly(..) => (
            "Stop Importing?",
            "Picha closes after the file it is copying. The rest can be imported next time.",
            "Keep Importing",
        ),
        Job::Sync { .. } => (
            "Stop Uploading?",
            "Files that aren't finished will be uploaded from the start next time.",
            "Keep Uploading",
        ),
        Job::Edit => (
            "Stop Changing Metadata?",
            "Picha closes after the file it is changing. The rest stay as they are.",
            "Keep Changing",
        ),
        Job::MakeVideo(_) => (
            "Stop Making the Video?",
            "The video isn't finished, and what there is of it will be deleted.",
            "Keep Going",
        ),
    };
    // A short question with a button for each answer.
    let question = adw::AlertDialog::new(Some(title), Some(text));
    question.add_responses(&[("stay", stay), ("close", "Stop and Quit")]);
    question.set_response_appearance("close", adw::ResponseAppearance::Destructive);
    question.set_default_response(Some("stay"));
    question.set_close_response("stay");
    let sender = sender.clone();
    question.connect_response(Some("close"), move |_, _| sender.input(Input::Close));
    question.present(Some(window));
}

/// Shows a notification of the desktop about an upload that ended, unless the user stopped it.
fn notify_of_upload(result: &Result<sync::Summary, SyncError>) {
    let Some((title, body)) = upload_notification(result) else {
        return;
    };
    let notification = gio::Notification::new(title);
    notification.set_body(Some(&body));
    // Takes the place of an earlier one with the same ID. A click on it brings the window to the front.
    relm4::main_application().send_notification(Some(UPLOAD_NOTIFICATION), &notification);
}

/// The title and text of that notification.
fn upload_notification(
    result: &Result<sync::Summary, SyncError>,
) -> Option<(&'static str, String)> {
    match result {
        Ok(summary) if summary.is_cancelled => None,
        Ok(summary) if summary.failed > 0 => {
            let (uploaded, failed) = (summary.uploaded, summary.failed);
            Some((
                "Upload Finished",
                format!("{uploaded} uploaded, {failed} failed"),
            ))
        }
        Ok(summary) => Some(("Upload Finished", upload_message(summary))),
        Err(error) => Some(("Upload Stopped", capitalised(&error.to_string()))),
    }
}

/// Says how an upload went in which nothing failed.
fn upload_message(summary: &sync::Summary) -> String {
    let uploaded = summary.uploaded;
    if summary.is_cancelled {
        return format!("Upload cancelled · {uploaded} uploaded");
    }
    let mut parts = vec![if uploaded == 0 && summary.held_back == 0 {
        "Nothing new to upload".to_owned()
    } else if uploaded == 0 {
        "Nothing uploaded".to_owned()
    } else {
        format!("{uploaded} uploaded")
    }];
    for (count, what) in [
        (summary.held_back, "without a location held back"),
        (summary.changed, "changed after upload"),
        (summary.deleted, "deleted from Immich"),
    ] {
        if count > 0 {
            parts.push(format!("{count} {what}"));
        }
    }
    parts.join(" · ")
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
    sender.spawn_command(|output| {
        output.emit(CommandOutput::Sources(sources::load()));
        // An error has just been reported.
        if let Ok(true) = sources::needs_first() {
            output.emit(CommandOutput::NeedsFirstSource);
        }
    });
}

/// Reads how to upload files. If the settings can't be read, which is reported elsewhere, these are the defaults.
fn upload_config() -> UploadConfig {
    config::default_path()
        .and_then(|path| Config::load(&path))
        .map_or_default(|config| config.upload)
}

/// Reads which folder files are imported into, which is the one to sync.
fn import_folder() -> Result<PathBuf, ConfigError> {
    Config::load(&config::default_path()?)?.import_folder()
}
/// Moves a file to the trash, and returns whether that worked. Shows an error if it didn't.
fn move_to_trash(file: &Path) -> bool {
    match gio::File::for_path(file).trash(gio::Cancellable::NONE) {
        Ok(()) => true,
        Err(error) => {
            let problem = format!("could not move {} to the trash", file.display());
            toast::show_error(anyhow::Error::from(error).context(problem));
            false
        }
    }
}

fn made_message(made: &Made) -> String {
    let name = progress::name(&made.video);
    match made.replaced.as_slice() {
        [] => format!("Saved {name} to the library"),
        [earlier] => format!("Saved {name} instead of {}", progress::name(earlier)),
        earlier => format!("Saved {name} instead of {} videos", earlier.len()),
    }
}

fn trashed_message(photos: &[PathBuf]) -> String {
    match photos {
        [photo] => {
            let name = photo.file_name().unwrap_or_default();
            format!("Moved {} to the trash", name.to_string_lossy())
        }
        _ => format!("Moved {} frames to the trash", photos.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notification_says_how_an_upload_went() {
        let summary = sync::Summary {
            uploaded: 3,
            ..sync::Summary::default()
        };
        let body = |result| upload_notification(&result).map(|(_, body)| body);
        assert_eq!(body(Ok(summary)).as_deref(), Some("3 uploaded"));
        let withheld = sync::Summary {
            deleted: 2,
            changed: 1,
            ..sync::Summary::default()
        };
        assert_eq!(
            body(Ok(withheld)).as_deref(),
            Some("Nothing new to upload · 1 changed after upload · 2 deleted from Immich")
        );
        let failed = sync::Summary {
            failed: 1,
            ..summary
        };
        assert_eq!(body(Ok(failed)).as_deref(), Some("3 uploaded, 1 failed"));
        let cancelled = sync::Summary {
            is_cancelled: true,
            ..summary
        };
        assert_eq!(body(Ok(cancelled)), None);
    }

    #[test]
    fn an_upload_of_some_files_does_not_replace_one_of_others() {
        let upload = |only: Option<&[&str]>| Job::Sync {
            server: "home".parse().unwrap(),
            unlocated: Unlocated::HoldBack,
            only: only.map(|files| files.iter().map(PathBuf::from).collect()),
        };
        let (all, a, both) = (
            upload(None),
            upload(Some(&["a"])),
            upload(Some(&["b", "a"])),
        );
        assert!(all.covers(&a) && both.covers(&a) && a.covers(&a));
        assert!(!a.covers(&all) && !a.covers(&both));
    }
}
