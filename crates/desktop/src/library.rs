//! The grid of photos in the import folder.

use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
};

use adw::{gdk, glib, prelude::*};
use jiff::{
    ZonedDateTime,
    civil::{Date, DateTime},
    tz::TimeZone,
};
use picha_core::{
    CancellationToken, ServerId,
    database::{Database, DatabaseError, Withheld},
    edit::PlannedEdit,
    exiftool::Exiftool,
    hash::Checksum,
    library,
    local_time::{self, LocalTimeError},
    location::{self, LocationError},
    media::MediaKind,
    related::{self, Relatives},
    scan::MediaFile,
    still,
    sync::Unlocated,
};
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, RelmWidgetExt,
    adw,
    binding::BoolBinding,
    gtk,
    typed_view::grid::{RelmGridItem, TypedGridView},
};
use tracing::{debug, warn};

use crate::{
    details::{self, Details, Labels, Locked, Selected, items},
    file_set::{FileSet, Filter, Listed, Marks, newest_first},
    filter_menu::{self, FilterMenu},
    kinds::Kinds,
    progress::Activity,
    relatives,
    shift_time::{self, ShiftTime},
    source_page::After,
    sources,
    specials::{self, Labelled},
    thumbnails::Thumbnails,
    toast, viewer,
};

/// The least width and height of a photo, in pixels before any scaling of the screen. They grow to fill the row.
const TILE_SIZE: i32 = 140;

/// The filters of the grid, in the order they are added.
const STATE_FILTER: usize = 0;
const KINDS_FILTER: usize = 1;

#[expect(clippy::struct_excessive_bools)]
pub struct Library {
    /// The folder that is shown, or is being read. `None` until the first one is given.
    folder: Option<PathBuf>,
    /// The server that the badges are about.
    server: Option<ServerId>,
    /// The files, where done means that they are in Immich.
    files: FileSet,
    /// Shared with the function that GTK calls for each tile, to ask whether to show it.
    kinds: Rc<Cell<Kinds>>,
    filter_menu: FilterMenu,
    /// Whether the tiles say why their files are left out.
    shows_reasons: BoolBinding,
    /// Whether a folder has been read.
    is_loaded: bool,
    grid: TypedGridView<Tile, gtk::MultiSelection>,
    thumbnails: Thumbnails,
    /// The panel about the selected files.
    details: Controller<Details>,
    exiftool: Exiftool,
    /// The selected files, as the panel was last told.
    shown: Vec<MediaFile>,
    /// Files that any server has, and so can't be changed any more.
    uploaded: HashSet<PathBuf>,
    /// What belongs to each file. Those that stand alone aren't in it.
    relatives: HashMap<PathBuf, Relatives>,
    /// The dialog that was opened last. It stops working if this is dropped.
    shift_time: Option<Controller<ShiftTime>>,
    /// New photos of which it isn't known whether they have a location.
    to_locate: Vec<MediaFile>,
    /// Photos that were looked at, so that one that can't be read isn't tried over and over.
    located: HashSet<MediaFile>,
    is_locating: bool,
    /// Whether the files to upload are being looked at.
    is_preparing_upload: bool,
    /// Stops the search for special videos that was started last.
    labelling: CancellationToken,
    /// What to do as soon as it is known which photos have no location.
    after_locating: After,
    /// GPX files that Picha was asked to open, until it is known which photos have no location.
    opened_tracks: Vec<PathBuf>,
    /// Whether a sync could be started now.
    can_sync: bool,
    activity: Activity,
}

#[derive(Debug)]
pub enum Input {
    /// What the window is doing has changed.
    Show { can_sync: bool, activity: Activity },
    /// Show what is in this folder now, and which of it this server has.
    Load {
        folder: PathBuf,
        server: Option<ServerId>,
    },
    /// The server turns out to have this file.
    InImmich(PathBuf),
    /// The page is about to be opened.
    Opening,
    /// Other files may be selected.
    Selected,
    /// Correct when the selected files were taken.
    ShiftTime,
    /// Say where the selected files were taken.
    LocateSelected,
    /// Add locations to the photos without one.
    AddLocations,
    /// Add locations to the photos without one, from these GPX files.
    OpenTracks(Vec<PathBuf>),
    /// Open the file at this position in the grid in the viewer.
    View(u32),
    /// Open the selected file in the viewer.
    ViewSelected,
    /// The same, with the map and charts of a video.
    ViewMap,
    /// Select this file and scroll to it, as the viewer showed it last.
    Reveal(PathBuf),
    /// The same, but for a file that the filters may hide.
    GoTo(PathBuf),
    /// Move the selected files to the trash, if they were all saved from videos.
    Trash,
    /// Close the details.
    Unselect,
    /// A filter was chosen.
    Filter(Filter),
    /// Show the new photos without a location.
    ShowUnlocated,
    /// Show the only part of the filter that is in the menu, or all of the filter again.
    TogglePart,
    /// Undo what was chosen in the menu.
    ClearMenu,
    /// Other kinds of file were chosen.
    Kinds(Kinds),
    /// Show everything that is new.
    ShowNew,
    /// The button to upload was clicked.
    Sync,
    /// Upload only the selected files.
    UploadSelected,
    /// What the selected files were matched with in Immich are other photos.
    RejectMatches,
    /// Don't upload the selected files with the rest.
    LeaveOut,
    /// Upload the selected files with the rest from now on.
    IncludeInUploads,
    /// Upload what is new once the folder has been read, or ask for a review if that includes photos without a location.
    /// Comes after `Load`.
    UploadWhenLocated,
}

#[derive(Debug)]
pub enum Output {
    /// Upload what isn't in Immich yet.
    Sync {
        unlocated: Unlocated,
        /// Leaves out all files but these, if given.
        only: Option<Vec<PathBuf>>,
    },
    /// Change metadata. The user has reviewed this.
    Edit {
        description: String,
        edits: Vec<PlannedEdit>,
    },
    /// Open the page to add locations to these photos.
    Geotag(Geotag),
    /// Open the viewer.
    View(viewer::Init),
    /// Move these photos, which were saved from videos, to the trash.
    TrashFrames(Vec<PathBuf>),
    /// Stop the job that is running.
    Cancel,
    /// This many photos have no location, so nothing was uploaded.
    NeedsReview(usize),
    /// How many files aren't in Immich has changed.
    NotUploaded(usize),
}

impl Output {
    /// Uploads files, except for photos that turn out to have no location.
    fn hold_back(only: Option<Vec<PathBuf>>) -> Self {
        let unlocated = Unlocated::HoldBack;
        Self::Sync { unlocated, only }
    }
}

/// Which photos to add locations to.
#[derive(Debug)]
pub struct Geotag {
    pub files: Vec<MediaFile>,
    /// The other halves of pairs of a raw photo and a JPEG.
    pub paired: Vec<MediaFile>,
    pub thumbnails: Thumbnails,
    /// GPX files to use, besides those from the folders in the settings.
    pub tracks: Vec<PathBuf>,
}

#[derive(Debug)]
pub enum CommandOutput {
    /// What was found in a folder.
    Loaded {
        folder: PathBuf,
        server: Option<ServerId>,
        contents: Contents,
    },
    /// These photos in a folder have no location.
    Unlocated {
        folder: PathBuf,
        photos: Vec<PathBuf>,
    },
    /// What to write on these videos.
    Labelled(Labelled),
    /// When these files were taken, in local time.
    Timed(Vec<(PathBuf, DateTime)>),
    /// All files that say when they were taken have been read.
    AllTimed,
    /// The records about some files were changed, or not.
    Overridden(anyhow::Result<()>),
    /// There are no more photos to look at for now.
    Located(Result<(), LocationError>),
    /// These files are to be uploaded, once the user has been asked about this many without a location.
    ReadyToUpload {
        files: Vec<PathBuf>,
        unlocated: usize,
    },
}

/// What was found in a folder.
#[derive(Debug)]
pub struct Contents {
    files: Vec<Listed>,
    /// New photos of which it isn't known whether they have a location.
    to_locate: Vec<MediaFile>,
    /// Those that any server has.
    uploaded: HashSet<PathBuf>,
    relatives: HashMap<PathBuf, Relatives>,
}

#[relm4::component(pub)]
impl Component for Library {
    type Init = Exiftool;
    type Input = Input;
    type Output = Output;
    type CommandOutput = CommandOutput;

    view! {
        adw::ToolbarView {
            add_top_bar = &adw::HeaderBar {
                // A title with a smaller line below it.
                #[wrap(Some)]
                set_title_widget = &adw::WindowTitle {
                    set_title: "Library",
                    #[watch]
                    set_subtitle: &model.subtitle(),
                },

                // A row of buttons of which one is always chosen.
                #[name = "filters"]
                pack_start = &adw::ToggleGroup {
                    add_css_class: "filters",
                    #[watch]
                    set_visible: !model.files.is_empty(),
                    add = adw::Toggle {
                        set_name: Some(Filter::All.name()),
                        set_label: Some("All"),
                    },
                    add = adw::Toggle {
                        set_name: Some(Filter::New.name()),
                        set_label: Some("New"),
                    },
                    add = adw::Toggle {
                        set_name: Some(Filter::Done.name()),
                        set_label: Some("Uploaded"),
                    },
                    // Without this, showing the filter would count as choosing it.
                    #[watch]
                    #[block_signal(filter_chosen)]
                    set_active_name: Some(model.files.filter().group().name()),
                    connect_active_name_notify[sender] => move |group| {
                        choose_filter(group, &sender);
                    } @filter_chosen,
                },

                pack_end = &gtk::Button {
                    #[watch]
                    set_label: &model.sync_label(),
                    set_tooltip_text: Some("Upload what Immich doesn't have yet"),
                    // With nothing to upload, a sync only checks what Immich still has. Photos without a location are
                    // better not uploaded yet.
                    #[watch]
                    set_class_active: ("suggested-action", model.is_upload_suggested()),
                    #[watch]
                    set_visible: !model.activity.is_here(),
                    #[watch]
                    set_sensitive: model.can_sync,
                    connect_clicked => Input::Sync,
                },

                pack_end = &gtk::Button {
                    set_label: "Add Locations",
                    add_css_class: "suggested-action",
                    #[watch]
                    set_visible: model.files.unlocated_files() > 0 && model.activity == Activity::Idle,
                    connect_clicked => Input::AddLocations,
                },

                pack_end = &gtk::Button {
                    set_label: "Cancel",
                    #[watch]
                    set_visible: model.activity.is_here(),
                    #[watch]
                    set_sensitive: model.activity.can_cancel(),
                    connect_clicked[sender] => move |_| {
                        let _ = sender.output(Output::Cancel);
                    },
                },
            },

            gtk::Box {
                set_orientation: gtk::Orientation::Vertical,

                // These aren't top bars, as the header bar gets lower if there is more than one.
                gtk::ProgressBar {
                    // Makes it thin, without rounded ends.
                    add_css_class: "osd",
                    #[watch]
                    set_visible: model.activity.is_here(),
                    #[watch]
                    set_fraction: model.activity.fraction(),
                },

                // A line of text across the page.
                adw::Banner {
                    add_css_class: "warning",
                    #[watch]
                    set_title: &unlocated_message(model.files.unlocated_files()),
                    #[watch]
                    set_revealed: model.files.unlocated_files() > 0,
                    #[watch]
                    set_button_label: (model.files.filter() != Filter::NoLocation).then_some("Show"),
                    connect_button_clicked => Input::ShowUnlocated,
                },

                // Tells its breakpoints how wide it is.
                #[name = "bin"]
                adw::BreakpointBin {
                    set_vexpand: true,
                    // Has to be given, as the breakpoints decide what fits in it.
                    set_size_request: (320, 240),

                    // Content with a panel at one side, which can be hidden.
                    #[wrap(Some)]
                    #[name = "split"]
                    set_child = &adw::OverlaySplitView {
                        set_sidebar_position: gtk::PackType::End,
                        set_min_sidebar_width: 280.0,
                        set_max_sidebar_width: 340.0,
                        set_sidebar: Some(model.details.widget()),
                        // The panel is there for as long as anything is selected.
                        #[watch]
                        set_show_sidebar: model.has_selection(),
                        // On top of the files, it can also be hidden by clicking beside it.
                        connect_show_sidebar_notify[sender] => move |split| {
                            if !split.shows_sidebar() {
                                sender.input(Input::Unselect);
                            }
                        },

                        #[wrap(Some)]
                        set_content = &gtk::Box {
                            set_orientation: gtk::Orientation::Vertical,

                            // Has a widget at either end.
                            gtk::CenterBox {
                                set_margin_top: 12,
                                set_margin_start: 18,
                                set_margin_end: 12,
                            set_margin_bottom: 6,
                                #[watch]
                                set_visible: !model.files.is_empty(),

                                // The day of the photos at the top of the grid. Changed as it scrolls.
                                #[wrap(Some)]
                                #[name = "day_label"]
                                set_start_widget = &gtk::Label {
                                    add_css_class: "heading",
                                    #[watch]
                                    set_visible: !model.shows_nothing(),
                                },

                                #[wrap(Some)]
                                set_end_widget = &gtk::Box {
                                    gtk::MenuButton {
                                        add_css_class: "flat",
                                        #[watch]
                                        set_label: &filter_menu::label(model.files.filter(), model.kinds.get()),
                                        set_tooltip_text: Some("Narrow down what is shown"),
                                        set_menu_model: Some(&model.filter_menu.menu),
                                    },
                                    gtk::Button {
                                        add_css_class: "flat",
                                        add_css_class: "circular",
                                        set_icon_name: "window-close-symbolic",
                                        set_tooltip_text: Some("Clear the Filter"),
                                        #[watch]
                                        set_visible: model.is_narrowed(),
                                        connect_clicked => Input::ClearMenu,
                                    },
                                },
                            },

                            adw::StatusPage {
                                set_hexpand: true,
                                set_vexpand: true,
                                #[watch]
                                set_visible: model.shows_nothing(),
                                #[watch]
                                set_icon_name: Some(model.message().icon),
                                #[watch]
                                set_title: model.message().title,
                                #[watch]
                                set_description: Some(model.message().text),
                            },

                            #[name = "scroller"]
                            gtk::ScrolledWindow {
                                set_hexpand: true,
                                set_vexpand: true,
                                #[watch]
                                set_visible: !model.shows_nothing(),

                                // Only has widgets for the items on screen and just outside it, and reuses them when scrolling.
                                #[local_ref]
                                grid -> gtk::GridView {
                                    set_margin_all: 6,
                                    // As many as fit, up to this many. GTK prepares about 30 rows of this length, however many
                                    // fit, so a higher limit uses more memory.
                                    set_max_columns: 14,
                                    // Makes the rows as high as the tiles want to be, rather than as low as they can be.
                                    set_vscroll_policy: gtk::ScrollablePolicy::Natural,
                                },
                            },
                        },
                    },
                },
            },
        }
    }

    /// Runs at the end of each update of the widgets. The last filter is only there while it is of use, as there is little
    /// room beside the title.
    fn post_view() {
        model.filter_menu.update(&model.files, model.kinds.get());
        let name = Filter::LeftOut.name();
        let is_chosen = model.files.filter().group() == Filter::LeftOut;
        let is_needed = is_chosen || model.files.withheld_files() > 0;
        match widgets.filters.toggle_by_name(name) {
            Some(toggle) if !is_needed => widgets.filters.remove(&toggle),
            None if is_needed => {
                let toggle = adw::Toggle::builder()
                    .name(name)
                    .label("Left Out")
                    .tooltip("Files that aren’t uploaded unless you select them")
                    .build();
                widgets.filters.add(toggle);
            }
            _ => {}
        }
    }

    fn init(
        exiftool: Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let files = FileSet::new();
        let mut grid = TypedGridView::<Tile, gtk::MultiSelection>::new();
        let shows = files.predicate();
        grid.add_filter(move |tile| shows(&tile.marks));
        let kinds = Rc::new(Cell::new(Kinds::All));
        grid.add_filter({
            let kinds = Rc::clone(&kinds);
            move |tile| kinds.get().shows(&tile.file)
        });
        // Sent by a double click or Enter.
        grid.view.connect_activate({
            let sender = sender.clone();
            move |_, position| sender.input(Input::View(position))
        });
        follow_grid(&grid, &sender);
        let labels = Labels {
            title: "Immich",
            done: "Uploaded",
            matched: "Matched with another version",
            not_done: "Not uploaded yet",
            can_edit: true,
        };
        let details = Details::builder()
            .launch((labels, exiftool.clone()))
            .forward(sender.input_sender(), |output| match output {
                // It has no buttons for the last two.
                details::Output::Close
                | details::Output::Decline
                | details::Output::ImportDeclined => Input::Unselect,
                details::Output::ShiftTime => Input::ShiftTime,
                details::Output::Geotag => Input::LocateSelected,
                details::Output::View => Input::ViewSelected,
                details::Output::ViewMap => Input::ViewMap,
                details::Output::Upload => Input::UploadSelected,
                details::Output::GoTo(path) => Input::GoTo(path),
                details::Output::RejectMatch => Input::RejectMatches,
                details::Output::LeaveOut => Input::LeaveOut,
                details::Output::IncludeInUploads => Input::IncludeInUploads,
                details::Output::Trash => Input::Trash,
            });
        let model = Library {
            folder: None,
            server: None,
            files,
            kinds,
            filter_menu: FilterMenu::new(&sender),
            shows_reasons: BoolBinding::default(),
            is_loaded: false,
            grid,
            thumbnails: Thumbnails::new(),
            exiftool,
            details,
            shown: Vec::new(),
            uploaded: HashSet::new(),
            relatives: HashMap::new(),
            shift_time: None,
            to_locate: Vec::new(),
            located: HashSet::new(),
            is_locating: false,
            is_preparing_upload: false,
            labelling: CancellationToken::new(),
            after_locating: After::Nothing,
            opened_tracks: Vec::new(),
            can_sync: false,
            activity: Activity::Idle,
        };
        let grid = &model.grid.view;
        // Lets the items of the menu find their actions.
        root.insert_action_group(filter_menu::GROUP, Some(&model.filter_menu.actions));
        let widgets = view_output!();
        details::overlay_when_narrow(&widgets.bin, &widgets.split);
        // How far the grid is scrolled.
        let adjustment = widgets.scroller.vadjustment();
        let thumbnails = model.thumbnails.clone();
        let items = model.grid.selection_model.clone();
        adjustment.connect_value_changed(move |adjustment| {
            let middle = adjustment.value() + adjustment.page_size() / 2.0;
            let position = position_at(middle / adjustment.upper(), items.n_items());
            thumbnails.set_middle(position);
        });

        let items = model.grid.selection_model.clone();
        let show_day = {
            let adjustment = adjustment.clone();
            let label = widgets.day_label.clone();
            move |items: &gtk::MultiSelection| {
                let top = adjustment.value() / adjustment.upper();
                if let Some(time) = time_at(items, position_at(top, items.n_items())) {
                    label.set_label(&day(time.date(), ZonedDateTime::now().date()));
                }
            }
        };
        // After a filter is chosen, the grid can have other photos at the top without being scrolled.
        items.connect_items_changed({
            let show_day = show_day.clone();
            move |items, _, _, _| show_day(items)
        });
        adjustment.connect_value_changed(move |_| show_day(&items));
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::Show { can_sync, activity } => {
                self.can_sync = can_sync;
                self.activity = activity;
                self.update_locked();
            }
            Input::Load { folder, server } => {
                self.folder = Some(folder.clone());
                self.server.clone_from(&server);
                sender.spawn_oneshot_command(move || {
                    let contents = list(&folder, server.as_ref());
                    CommandOutput::Loaded {
                        folder,
                        server,
                        contents,
                    }
                });
            }
            Input::InImmich(path) => {
                self.files.mark_done(&path);
                self.uploaded.insert(path);
                self.update_locked();
                self.details.emit(details::Input::Refresh);
                self.report_not_uploaded(&sender);
            }
            // Moves out the files that have been labelled since the filter was chosen.
            Input::Opening => self.set_filter(self.files.filter()),
            Input::Filter(filter) => self.set_filter(filter),
            Input::Kinds(kinds) => self.set_kinds(kinds),
            Input::ShowUnlocated => {
                self.set_kinds(Kinds::All);
                self.set_filter(Filter::NoLocation);
            }
            Input::TogglePart => self.set_filter(match self.files.filter() {
                Filter::New => Filter::NoLocation,
                Filter::Done => Filter::Matched,
                other => other.group(),
            }),
            Input::ClearMenu => {
                self.set_kinds(Kinds::All);
                self.set_filter(self.files.filter().group());
            }
            Input::ShowNew => {
                self.set_kinds(Kinds::All);
                self.set_filter(Filter::New);
            }
            Input::Sync if self.files.unlocated_files() > 0 => {
                let unlocated = self.files.unlocated_files();
                let others = self.files.new_files() - unlocated;
                ask_about_unlocated(unlocated, others, None, &sender, root);
            }
            Input::UploadSelected => self.upload_selected(&sender),
            Input::RejectMatches => self.override_selected(Database::reject_match, &sender),
            Input::LeaveOut => self.leave_out(&sender),
            Input::IncludeInUploads => {
                self.override_selected(Database::include, &sender);
            }
            Input::UploadWhenLocated => self.after_locating = After::Upload,
            // Some may not have been looked at yet, and the sync then holds back those without a location.
            Input::Sync => _ = sender.output(Output::hold_back(None)),
            Input::Selected => self.show_selected(),
            Input::ShiftTime => self.open_shift_time(&sender, root),
            Input::LocateSelected => self.geotag(&self.shown, Vec::new(), &sender),
            Input::AddLocations => self.geotag(&self.unlocated(), Vec::new(), &sender),
            Input::OpenTracks(tracks) => {
                self.opened_tracks.extend(tracks);
                if self.is_loaded && !self.is_locating {
                    self.use_opened_tracks(&sender);
                }
            }
            Input::View(position) => {
                if let Some(tile) = self.grid.get_visible(position) {
                    self.view(&tile.borrow().file.path, false, &sender);
                }
            }
            Input::ViewSelected | Input::ViewMap => {
                if let Some(file) = self.shown.first() {
                    let wants_map = matches!(input, Input::ViewMap);
                    self.view(&file.path, wants_map, &sender);
                }
            }
            Input::Reveal(path) => {
                self.grid.selection_model.unselect_all();
                self.select(&HashSet::from([path]));
                self.grid.view.grab_focus();
            }
            Input::GoTo(path) => {
                if !self.shows(&path) {
                    self.set_kinds(Kinds::All);
                    self.set_filter(Filter::All);
                }
                sender.input(Input::Reveal(path));
            }
            Input::Trash if self.shown.is_empty() => {}
            Input::Trash if self.are_frames_selected() => {
                let photos = self.shown.iter().map(|file| file.path.clone()).collect();
                let _ = sender.output(Output::TrashFrames(photos));
            }
            Input::Trash => toast::show("Only frames saved from videos can be moved to the trash"),
            Input::Unselect => _ = self.grid.selection_model.unselect_all(),
        }
    }

    fn update_cmd(
        &mut self,
        output: CommandOutput,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match output {
            // It can be about a folder or server that has been replaced since.
            CommandOutput::Loaded {
                folder,
                server,
                contents,
            } if self.folder.as_ref() == Some(&folder) && self.server == server => {
                self.uploaded = contents.uploaded;
                self.show(&folder, contents.files);
                self.relatives = contents.relatives;
                self.files.set_relatives(|path| {
                    let relatives = self.relatives.get(path)?;
                    Some(relatives::summary(relatives))
                });
                self.show_related();
                self.update_locked();
                self.to_locate = contents.to_locate;
                self.locate(&sender);
                self.describe(&folder, &sender);
                self.details.emit(details::Input::Refresh);
                self.report_not_uploaded(&sender);
            }
            CommandOutput::Loaded { .. } => {}
            CommandOutput::Unlocated { folder, photos } => {
                if self.folder.as_ref() == Some(&folder) {
                    for photo in photos {
                        self.files.mark_unlocated(&photo);
                    }
                }
            }
            CommandOutput::Labelled(labelled) => {
                for (path, label) in labelled {
                    self.files.set_label(&path, label);
                }
            }
            CommandOutput::Timed(times) => {
                for (path, taken) in times {
                    self.files.set_taken(&path, taken);
                }
                // The day at the top is worked out again when the grid scrolls, so this pretends that it did.
                if let Some(adjustment) = self.grid.view.vadjustment() {
                    adjustment.emit_by_name::<()>("value-changed", &[]);
                }
            }
            CommandOutput::AllTimed => {
                if self.files.sort()
                    && let Some(folder) = self.folder.clone()
                {
                    self.fill_grid(&folder);
                }
            }
            CommandOutput::Overridden(result) => {
                if let Err(error) = result {
                    toast::show_error(error);
                }
                if let Some(folder) = self.folder.clone() {
                    let server = self.server.clone();
                    sender.input(Input::Load { folder, server });
                }
            }
            CommandOutput::ReadyToUpload { files, unlocated } => {
                self.is_preparing_upload = false;
                if unlocated == 0 {
                    // Only fails if the window has been closed.
                    let _ = sender.output(Output::hold_back(Some(files)));
                } else {
                    let others = files.len() - unlocated;
                    ask_about_unlocated(unlocated, others, Some(files), &sender, root);
                }
            }
            CommandOutput::Located(result) => {
                self.is_locating = false;
                if let Err(error) = result {
                    warn!(
                        "could not look for locations: {:#}",
                        anyhow::Error::from(error)
                    );
                }
                // They weren't there yet when it was chosen.
                if self.files.filter() == Filter::NoLocation {
                    self.set_filter(Filter::NoLocation);
                }
                self.locate(&sender);
            }
        }
    }
}

impl Library {
    fn show(&mut self, folder: &Path, listed: Vec<Listed>) {
        self.is_loaded = true;
        // Replacing the tiles would scroll back to the top, so it is only done after a change.
        if !self.files.replace(listed) {
            return;
        }
        debug!("showing {} files in {}", self.files.len(), folder.display());
        self.fill_grid(folder);
    }

    /// Makes the tiles again, in the order of the files. Keeps the selection.
    fn fill_grid(&mut self, folder: &Path) {
        let selected: HashSet<PathBuf> = self
            .selected()
            .into_iter()
            .map(|selected| selected.file.path)
            .collect();
        self.grid.clear();
        let folder: Rc<Path> = folder.into();
        self.grid
            .extend_from_iter(self.files.iter().map(|(file, marks)| Tile {
                file: file.clone(),
                folder: Rc::clone(&folder),
                marks: marks.clone(),
                shows_reason: self.shows_reasons.clone(),
                thumbnails: self.thumbnails.clone(),
            }));
        self.select(&selected);
    }

    /// Selects the files with these paths again, and scrolls to the first.
    fn select(&self, paths: &HashSet<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        let selection = &self.grid.selection_model;
        let positions = (0..selection.n_items()).filter(|position| {
            let tile = self.grid.get_visible(*position);
            tile.is_some_and(|tile| paths.contains(&tile.borrow().file.path))
        });
        let mut is_first = true;
        for position in positions {
            selection.select_item(position, false);
            if std::mem::take(&mut is_first) {
                self.grid
                    .view
                    .scroll_to(position, gtk::ListScrollFlags::NONE, None);
            }
        }
    }

    /// Looks for photos without a location in the background, unless that is going on already.
    fn locate(&mut self, sender: &ComponentSender<Self>) {
        let Some(folder) = self.folder.clone().filter(|_| !self.is_locating) else {
            return;
        };
        let mut photos = std::mem::take(&mut self.to_locate);
        photos.retain(|photo| self.located.insert(photo.clone()));
        if photos.is_empty() {
            self.upload_if_asked(sender);
            self.use_opened_tracks(sender);
            return;
        }
        debug!("looking for the locations of {} photos", photos.len());
        self.is_locating = true;
        sender.spawn_command(move |output| {
            let result = Database::open_default()
                .map_err(LocationError::from)
                .and_then(|database| {
                    location::find_missing(&database, &folder, &photos, |photos| {
                        let folder = folder.clone();
                        // Fails if the window has been closed.
                        output
                            .send(CommandOutput::Unlocated { folder, photos })
                            .is_ok()
                    })
                });
            output.emit(CommandOutput::Located(result));
        });
    }

    /// Finds out in the background when the files were taken, and what to write on the videos.
    fn describe(&mut self, folder: &Path, sender: &ComponentSender<Self>) {
        self.labelling.cancel();
        self.labelling = CancellationToken::new();
        let cancel = self.labelling.clone();
        let folder = folder.to_owned();
        let files: Vec<_> = self.files.iter().map(|(file, _)| file.clone()).collect();
        sender.spawn_command(move |output| {
            let result = Database::open_default()
                .map_err(LocalTimeError::from)
                .and_then(|database| {
                    local_time::find(&database, &folder, &files, &TimeZone::system(), |times| {
                        !cancel.is_cancelled() && output.send(CommandOutput::Timed(times)).is_ok()
                    })
                });
            if let Err(error) = result {
                warn!(
                    "could not look for when files were taken: {:#}",
                    anyhow::Error::from(error)
                );
            }
            if !cancel.is_cancelled() {
                output.emit(CommandOutput::AllTimed);
            }
            specials::find_labels(&folder, &files, &cancel, |labelled| {
                output.send(CommandOutput::Labelled(labelled)).is_ok()
            });
        });
    }

    /// Deals with [`Input::UploadWhenLocated`], now that every photo has been looked at.
    fn upload_if_asked(&mut self, sender: &ComponentSender<Self>) {
        if std::mem::replace(&mut self.after_locating, After::Nothing) == After::Nothing {
            return;
        }
        let output = match self.files.unlocated_files() {
            0 => Output::hold_back(None),
            unlocated => Output::NeedsReview(unlocated),
        };
        // Only fails if the window has been closed.
        let _ = sender.output(output);
    }

    /// Deals with [`Input::OpenTracks`], now that every photo has been looked at.
    fn use_opened_tracks(&mut self, sender: &ComponentSender<Self>) {
        let tracks = std::mem::take(&mut self.opened_tracks);
        if tracks.is_empty() {
            return;
        }
        let photos = self.unlocated();
        if photos.is_empty() {
            toast::show("Everything in the library has a location already");
        } else {
            self.geotag(&photos, tracks, sender);
        }
    }

    fn unlocated(&self) -> Vec<MediaFile> {
        let files = self.files.iter();
        let unlocated = files.filter(|(_, marks)| marks.is_unlocated.value());
        unlocated.map(|(file, _)| file.clone()).collect()
    }

    /// The selected files that can be uploaded to this server. Withheld ones only count if there are no new ones among
    /// them, so that selecting everything doesn't bring back what was deleted from Immich.
    fn selected_to_upload(&self) -> Vec<(&MediaFile, &Marks)> {
        let selected: HashSet<&PathBuf> = self.shown.iter().map(|file| &file.path).collect();
        let (withheld, new): (Vec<_>, Vec<_>) = self
            .files
            .iter()
            .filter(|(file, marks)| !marks.is_done.value() && selected.contains(&file.path))
            .partition(|(_, marks)| marks.is_withheld());
        if new.is_empty() { withheld } else { new }
    }

    /// Changes what is remembered about the selected files.
    fn override_selected(
        &self,
        change: fn(&Database, &Checksum) -> Result<(), DatabaseError>,
        sender: &ComponentSender<Self>,
    ) {
        let Some(folder) = self.folder.clone() else {
            return;
        };
        let files = self.shown.clone();
        sender.spawn_oneshot_command(move || {
            let result = sources::override_records(&folder, &files, change);
            CommandOutput::Overridden(result.map_err(Into::into))
        });
    }

    /// The selected files that are neither uploaded nor left out.
    fn selected_new(&self) -> impl Iterator<Item = &MediaFile> {
        let selected: HashSet<&PathBuf> = self.shown.iter().map(|file| &file.path).collect();
        let new = self
            .files
            .iter()
            .filter(|(_, marks)| !marks.is_done.value() && !marks.is_withheld());
        new.map(|(file, _)| file)
            .filter(move |file| selected.contains(&file.path))
    }

    /// Leaves the selected files out of uploads from now on.
    fn leave_out(&self, sender: &ComponentSender<Self>) {
        let Some(folder) = self.folder.clone() else {
            return;
        };
        let files: Vec<_> = self.selected_new().cloned().collect();
        sender.spawn_oneshot_command(move || {
            let result = sources::leave_out(&folder, &files);
            if result.is_ok() {
                toast::show(format!("{} left out of uploads", items(files.len())));
            }
            CommandOutput::Overridden(result)
        });
    }

    /// Uploads the selected files, after a question if some are photos without a location.
    fn upload_selected(&mut self, sender: &ComponentSender<Self>) {
        let Some(folder) = self.folder.clone().filter(|_| !self.is_preparing_upload) else {
            return;
        };
        let selected: Vec<_> = self
            .selected_to_upload()
            .into_iter()
            .map(|(file, _)| file.clone())
            .collect();
        if selected.is_empty() {
            return;
        }
        self.is_preparing_upload = true;
        // The marks only say it of new files, and not before those have been looked at.
        sender.spawn_oneshot_command(move || {
            let count = Database::open_default()
                .map_err(LocationError::from)
                .and_then(|database| count_unlocated(&database, &folder, &selected));
            let unlocated = count.unwrap_or_else(|error| {
                let error = anyhow::Error::from(error);
                warn!("could not look for locations: {error:#}");
                0
            });
            CommandOutput::ReadyToUpload {
                files: selected.into_iter().map(|file| file.path).collect(),
                unlocated,
            }
        });
    }

    fn is_upload_suggested(&self) -> bool {
        self.files.new_files() > 0 && self.files.unlocated_files() == 0
    }

    /// Whether something was chosen in the menu.
    fn is_narrowed(&self) -> bool {
        let filter = self.files.filter();
        filter != filter.group() || self.kinds.get() != Kinds::All
    }

    fn set_filter(&mut self, filter: Filter) {
        self.files.set_filter(filter);
        self.shows_reasons
            .set_value(filter.group() == Filter::LeftOut);
        self.grid.notify_filter_changed(STATE_FILTER);
    }

    fn set_kinds(&mut self, kinds: Kinds) {
        self.kinds.set(kinds);
        self.grid.notify_filter_changed(KINDS_FILTER);
    }

    /// Whether files are selected that were all saved from videos.
    fn are_frames_selected(&self) -> bool {
        !self.shown.is_empty() && self.shown.iter().all(|file| still::is_still(&file.path))
    }

    fn has_selection(&self) -> bool {
        !self.grid.selection_model.selection().is_empty()
    }

    fn selected(&self) -> Vec<Selected> {
        let positions = self.grid.selection_model.selection();
        // The number of positions, which always fits as each is a `u32`.
        let count = u32::try_from(positions.size()).unwrap_or(u32::MAX);
        (0..count)
            .filter_map(|index| {
                let tile = self.grid.get_visible(positions.nth(index))?;
                let tile = tile.borrow();
                Some(Selected {
                    file: tile.file.clone(),
                    is_done: tile.marks.is_done.clone(),
                    is_matched: tile.marks.is_matched.clone(),
                    withheld: tile.marks.withheld.clone(),
                })
            })
            .collect()
    }

    /// Tells the panel which files are selected, if that has changed.
    fn show_selected(&mut self) {
        let mut selected = self.selected();
        let files: Vec<_> = selected.iter().map(|one| one.file.clone()).collect();
        if files == self.shown {
            return;
        }
        self.details.emit(if selected.len() > 1 {
            let size = files.iter().map(|file| file.size).sum();
            details::Input::ShowSeveral(files.len(), size)
        } else {
            details::Input::Show(selected.pop())
        });
        if let (Some(folder), [file]) = (&self.folder, files.as_slice()) {
            let position = self.grid.selection_model.selection().minimum();
            let thumbnail = self.thumbnails.request(folder, file, position);
            self.details.emit(details::Input::AwaitThumbnail(thumbnail));
        }
        self.shown = files;
        self.show_related();
        self.update_locked();
    }

    /// Tells the panel what belongs to the selected file. Several don't have a list, as it wouldn't say which of them
    /// each belongs to.
    fn show_related(&self) {
        let related = match self.shown.as_slice() {
            [file] => self.relatives.get(&file.path),
            _ => None,
        };
        let others = related.map(|relatives| relatives.others.clone());
        self.details
            .emit(details::Input::Related(others.unwrap_or_default()));
    }

    /// Whether the filters let this file through.
    fn shows(&self, path: &Path) -> bool {
        let count = self.grid.selection_model.n_items();
        let mut tiles = (0..count).filter_map(|position| self.grid.get_visible(position));
        tiles.any(|tile| tile.borrow().file.path == path)
    }

    /// Tells the panel whether the selected files can be changed.
    fn update_locked(&self) {
        let is_uploaded = |file: &&MediaFile| self.uploaded.contains(&file.path);
        let selected: HashSet<&PathBuf> = self.shown.iter().map(|file| &file.path).collect();
        let marks = || {
            let files = self.files.iter();
            files.filter_map(|(file, marks)| selected.contains(&file.path).then_some(marks))
        };
        let is_left_out = |marks: &&Marks| {
            let reason = marks.reason.get();
            matches!(reason, Some(Withheld::PassedOver | Withheld::ByUser))
        };
        let to_upload = self.selected_to_upload();
        let first_reason = to_upload.first().and_then(|(_, marks)| marks.reason.get());
        let is_same = to_upload
            .iter()
            .all(|(_, marks)| marks.reason.get() == first_reason);
        self.details.emit(details::Input::Locked(Locked {
            uploaded: self.shown.iter().filter(is_uploaded).count(),
            can_upload: if self.can_sync { to_upload.len() } else { 0 },
            withheld: first_reason.filter(|_| is_same),
            matched: marks().filter(|marks| marks.is_matched.value()).count(),
            left_out: marks().filter(is_left_out).count(),
            // Without a server, there are no uploads to leave it out of.
            can_leave_out: self
                .server
                .as_ref()
                .map_or(0, |_| self.selected_new().count()),
            can_decline: 0,
            declined: 0,
            is_busy: self.activity != Activity::Idle,
            are_frames: self.are_frames_selected(),
        }));
    }

    fn open_shift_time(&mut self, sender: &ComponentSender<Self>, root: &adw::ToolbarView) {
        let Some(folder) = self.folder.clone() else {
            return;
        };
        let can_change = |file: &&MediaFile| !self.uploaded.contains(&file.path);
        let all: Vec<_> = self.files.iter().map(|(file, _)| file).collect();
        let paired = other_halves(&self.shown, &all);
        let dialog = ShiftTime::builder()
            .launch(shift_time::Init {
                folder,
                exiftool: self.exiftool.clone(),
                thumbnails: self.thumbnails.clone(),
                files: self.shown.iter().filter(can_change).cloned().collect(),
                paired: paired.into_iter().filter(can_change).cloned().collect(),
            })
            .forward(
                sender.output_sender(),
                |shift_time::Output::Write { description, edits }| Output::Edit {
                    description,
                    edits,
                },
            );
        dialog.widget().present(Some(root));
        self.shift_time = Some(dialog);
    }

    /// Opens the page to add locations to those of these files that can have one.
    fn geotag(&self, files: &[MediaFile], tracks: Vec<PathBuf>, sender: &ComponentSender<Self>) {
        let can_change = |file: &&MediaFile| {
            location::is_expected(file.kind) && !self.uploaded.contains(&file.path)
        };
        let all: Vec<_> = self.files.iter().map(|(file, _)| file).collect();
        let paired = other_halves(files, &all);
        // Only fails if the window has been closed.
        let _ = sender.output(Output::Geotag(Geotag {
            files: files.iter().filter(can_change).cloned().collect(),
            paired: paired.into_iter().filter(can_change).cloned().collect(),
            thumbnails: self.thumbnails.clone(),
            tracks,
        }));
    }

    /// Opens the viewer at this file. It goes through the files that the filter lets through.
    fn view(&self, path: &Path, wants_map: bool, sender: &ComponentSender<Self>) {
        let files = (0..self.grid.selection_model.n_items())
            .filter_map(|position| self.grid.get_visible(position))
            .map(|tile| tile.borrow().file.clone());
        let times = self.files.iter().filter_map(|(file, marks)| {
            let taken = marks.taken.get()?;
            Some((file.path.clone(), taken))
        });
        if let Some(files) = viewer::Init::new(files, path) {
            let mut files = files.with_times(times.collect());
            if wants_map {
                files = files.with_map();
            }
            // Only fails if the window has been closed.
            let _ = sender.output(Output::View(files));
        }
    }

    fn report_not_uploaded(&self, sender: &ComponentSender<Self>) {
        // Only fails if the window has been closed.
        let _ = sender.output(Output::NotUploaded(self.files.new_files()));
    }

    /// Whether there is no file to show. While the folder is still being read, this is `false`.
    fn shows_nothing(&self) -> bool {
        self.is_loaded && self.grid.selection_model.n_items() == 0
    }

    /// What to say when there are no files to show.
    fn message(&self) -> Message {
        if self.files.is_empty() {
            return Message {
                icon: "image-x-generic-symbolic",
                title: "Nothing Here Yet",
                text: "Photos and videos appear here once you have imported them.",
            };
        }
        if self.kinds.get() != Kinds::All {
            return Message {
                icon: "edit-find-symbolic",
                title: match self.kinds.get() {
                    Kinds::Videos => "No Videos",
                    Kinds::Frames => "No Saved Frames",
                    Kinds::Photos | Kinds::All => "No Photos",
                },
                text: "None match the filters above.",
            };
        }
        match self.files.filter() {
            Filter::NoLocation => Message {
                icon: "object-select-symbolic",
                title: "Nothing Without a Location",
                text: "Every photo that isn't uploaded yet has one.",
            },
            Filter::Matched => Message {
                icon: "object-select-symbolic",
                title: "Nothing Matched",
                text: "Files get here if you import photos that Immich has another version of.",
            },
            Filter::Done => Message {
                icon: "document-send-symbolic",
                title: "Nothing Uploaded Yet",
                text: "Files get here once they are in Immich.",
            },
            Filter::New | Filter::All if self.files.withheld_files() > 0 => Message {
                icon: "object-select-symbolic",
                title: "Nothing New to Upload",
                text: "Some files are left out of uploads. They are under Left Out.",
            },
            Filter::LeftOut | Filter::Withheld(_) => Message {
                icon: "object-select-symbolic",
                title: "Nothing Left Out",
                text: "No file is left out of uploads for this reason.",
            },
            Filter::New | Filter::All => Message {
                icon: "object-select-symbolic",
                title: "Everything Is in Immich",
                text: "As of the last sync.",
            },
        }
    }

    /// What the sync is doing, or else how many files there are.
    fn subtitle(&self) -> String {
        if let Some(status) = self.activity.status() {
            return status.to_owned();
        }
        if self.files.is_empty() {
            return String::new();
        }
        counts(
            self.files.len(),
            self.files.new_files(),
            self.files.unlocated_files(),
            self.files.withheld_files(),
        )
    }

    fn sync_label(&self) -> String {
        match self.files.new_files() {
            0 => "Sync".to_owned(),
            // Asks something first.
            _ if self.files.unlocated_files() > 0 => "Upload…".to_owned(),
            new => format!("Upload {new}"),
        }
    }
}

/// Goes by the button that was chosen in a row of filters.
fn choose_filter(group: &adw::ToggleGroup, sender: &ComponentSender<Library>) {
    let name = group.active_name();
    if let Some(filter) = name.and_then(|name| Filter::from_name(&name)) {
        sender.input(Input::Filter(filter));
    }
}

/// Finds the files that are a pair with one of `selected`, a raw photo and a JPEG with the same name, but aren't
/// selected themselves.
fn other_halves<'a>(selected: &[MediaFile], all: &[&'a MediaFile]) -> Vec<&'a MediaFile> {
    let other_kind = |kind| match kind {
        MediaKind::Raw => Some(MediaKind::Photo),
        MediaKind::Photo => Some(MediaKind::Raw),
        MediaKind::Video | MediaKind::Sidecar => None,
    };
    let wanted: HashSet<_> = selected
        .iter()
        .filter_map(|file| Some((file.path.with_extension(""), other_kind(file.kind)?)))
        .collect();
    let selected: HashSet<_> = selected.iter().map(|file| &file.path).collect();
    all.iter()
        .filter(|file| wanted.contains(&(file.path.with_extension(""), file.kind)))
        .filter(|file| !selected.contains(&file.path))
        .copied()
        .collect()
}

struct Message {
    icon: &'static str,
    title: &'static str,
    text: &'static str,
}

/// Has the grid report changes of the selection and the Delete key.
fn follow_grid(grid: &TypedGridView<Tile, gtk::MultiSelection>, sender: &ComponentSender<Library>) {
    let keys = gtk::EventControllerKey::new();
    keys.connect_key_pressed({
        let sender = sender.clone();
        move |_, key, _, _| {
            if matches!(key, gdk::Key::Delete | gdk::Key::KP_Delete) {
                sender.input(Input::Trash);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }
    });
    grid.view.add_controller(keys);
    // Drag from a gap between the photos to select those in a rectangle.
    grid.view.set_enable_rubberband(true);
    grid.selection_model.connect_selection_changed({
        let sender = sender.clone();
        move |_, _, _| sender.input(Input::Selected)
    });
    // A selected photo can also go away, which doesn't count as a change of the selection.
    grid.selection_model.connect_items_changed({
        let sender = sender.clone();
        move |_, _, _, _| sender.input(Input::Selected)
    });
}

/// Asks what to do with the photos that have no location, and then uploads the rest or everything. If `only` is given,
/// this is about those files, which are the selected ones.
fn ask_about_unlocated(
    unlocated: usize,
    others: usize,
    only: Option<Vec<PathBuf>>,
    sender: &ComponentSender<Library>,
    root: &adw::ToolbarView,
) {
    let (heading, body) = unlocated_question(unlocated);
    let question = adw::AlertDialog::new(Some(&heading), Some(body));
    question.add_response("cancel", "Cancel");
    question.add_response("all", upload_all_label(unlocated, others));
    if others > 0 {
        let label = match others {
            1 => "Upload the Other File".to_owned(),
            _ => format!("Upload the Other {others}"),
        };
        question.add_response("others", &label);
    }
    question.add_response("locate", "Add Locations");
    question.set_response_appearance("locate", adw::ResponseAppearance::Suggested);
    question.set_default_response(Some("locate"));
    question.set_close_response("cancel");
    let sender = sender.clone();
    question.connect_response(None, move |_, response| {
        let unlocated = match response {
            "others" => Unlocated::HoldBack,
            "all" => Unlocated::Upload,
            "locate" => {
                sender.input(if only.is_some() {
                    Input::LocateSelected
                } else {
                    Input::AddLocations
                });
                return;
            }
            _ => return,
        };
        // Only fails if the window has been closed.
        let _ = sender.output(Output::Sync {
            unlocated,
            only: only.clone(),
        });
    });
    question.present(Some(root));
}

/// Counts the files that should have a location and don't. Reads them, so it takes a moment.
fn count_unlocated(
    database: &Database,
    folder: &Path,
    files: &[MediaFile],
) -> Result<usize, LocationError> {
    let expected: Vec<_> = files
        .iter()
        .filter(|file| location::is_expected(file.kind))
        .cloned()
        .collect();
    let mut count = 0;
    location::find_missing(database, folder, &expected, |missing| {
        count += missing.len();
        true
    })?;
    Ok(count)
}

fn upload_all_label(unlocated: usize, others: usize) -> &'static str {
    match (unlocated, others) {
        (1, 0) => "Upload Without Location",
        (_, 0) => "Upload Without Locations",
        _ => "Upload All Without Locations",
    }
}

/// The heading and text of the question about photos without a location.
fn unlocated_question(items: usize) -> (String, &'static str) {
    if items == 1 {
        (
            "1 Item Has No Location".to_owned(),
            "It won't appear on Immich's map, and Picha can't add a location once it is uploaded.",
        )
    } else {
        (
            format!("{items} Items Have No Location"),
            "They won't appear on Immich's map, and Picha can't add a location once they are uploaded.",
        )
    }
}

fn unlocated_message(items: usize) -> String {
    match items {
        1 => "1 item has no location. Add it before uploading, as Picha can't do that afterwards."
            .to_owned(),
        _ => format!(
            "{items} items have no location. Add them before uploading, as Picha can't do that afterwards."
        ),
    }
}

fn counts(files: usize, new: usize, unlocated: usize, withheld: usize) -> String {
    if unlocated > 0 {
        return format!("{new} new · {unlocated} no location");
    }
    let files = items(files);
    match new {
        0 if withheld > 0 => format!("{files} · nothing new"),
        0 => format!("{files} · everything uploaded"),
        _ => format!("{files} · {new} not uploaded"),
    }
}

/// When the photo at this position in the grid was taken.
fn time_at(items: &gtk::MultiSelection, position: u32) -> Option<DateTime> {
    // Relm4 wraps each tile in an object, as GTK's lists only take those.
    let item = items
        .item(position)?
        .downcast::<glib::BoxedAnyObject>()
        .ok()?;
    let tile = item.try_borrow::<Tile>().ok()?;
    let taken = tile.marks.taken.get();
    taken.or_else(|| local_time::modified(&tile.file))
}

/// Writes a day as in "Saturday 11 October", with the year if it isn't this one.
pub fn day(day: Date, today: Date) -> String {
    let format = if day.year() == today.year() {
        "%A %-d %B"
    } else {
        "%A %-d %B %Y"
    };
    day.strftime(format).to_string()
}

/// Lists what is in `folder`, and looks up which of it is in Immich, and which has no location.
fn list(folder: &Path, server: Option<&ServerId>) -> Contents {
    // The window reports a problem with the database when it reads the sources. Until then there are just no badges.
    let database = Database::open_default().ok();
    let is_in_immich = |file: &MediaFile| {
        let (Some(database), Some(server)) = (&database, server) else {
            return false;
        };
        database.is_uploaded(server, folder, file).unwrap_or(false)
    };
    let is_matched = |file: &MediaFile| {
        let (Some(database), Some(server)) = (&database, server) else {
            return false;
        };
        let checksum = database.saved_checksum(folder, file).ok().flatten();
        !is_in_immich(file)
            && checksum
                .is_some_and(|checksum| database.is_matched(server, &checksum).unwrap_or(false))
    };
    let withheld = |file: &MediaFile| {
        let (database, server) = (database.as_ref()?, server?);
        let checksum = database.saved_checksum(folder, file).ok()??;
        database.withheld(server, folder, file, &checksum).ok()?
    };
    let has_location = |file: &MediaFile| database.as_ref()?.saved_location(folder, file).ok()?;

    let is_uploaded = |file: &MediaFile| {
        let database = database.as_ref();
        database
            .is_some_and(|database| database.is_uploaded_anywhere(folder, file).unwrap_or(false))
    };

    let here = TimeZone::system();
    let mut to_locate = Vec::new();
    let mut uploaded = HashSet::new();
    let taken = |file: &MediaFile| {
        let recorded = database.as_ref()?.saved_time(folder, file).ok()??;
        Some(recorded.local(&here)?.time)
    };
    let mut files: Vec<_> = library::list(folder)
        .into_iter()
        .map(|file| {
            let is_matched = is_matched(&file);
            let is_done = is_matched || is_in_immich(&file);
            if is_uploaded(&file) {
                uploaded.insert(file.path.clone());
            }
            let withheld = if is_done { None } else { withheld(&file) };
            let mut is_unlocated = false;
            if !is_done && withheld.is_none() && location::is_expected(file.kind) {
                match has_location(&file) {
                    Some(has_location) => is_unlocated = !has_location,
                    None => to_locate.push(file.clone()),
                }
            }
            Listed {
                taken: taken(&file),
                file,
                is_done,
                is_matched,
                is_unlocated,
                withheld,
            }
        })
        .collect();
    files.sort_by(|a, b| newest_first((&a.file, a.taken), (&b.file, b.taken)));
    let all: Vec<_> = files.iter().map(|listed| listed.file.clone()).collect();
    let relatives = database
        .as_ref()
        .map(|database| related::find(database, folder, &all));
    let relatives = relatives.transpose().unwrap_or_else(|error| {
        let error = anyhow::Error::from(error);
        warn!("could not look for files that belong together: {error:#}");
        None
    });
    Contents {
        relatives: relatives.unwrap_or_default(),
        files,
        to_locate,
        uploaded,
    }
}

/// Returns the position of the item that is this far down the grid, where 0 is the top and 1 is the bottom.
///
/// It can be off by up to a row near the end, as a last row that isn't full takes up as much height as the others.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "between 0 and `count`"
)]
fn position_at(fraction: f64, count: u32) -> u32 {
    let position = (fraction.clamp(0.0, 1.0) * f64::from(count)) as u32;
    position.min(count.saturating_sub(1))
}

/// A photo or video in the grid.
struct Tile {
    file: MediaFile,
    /// The import folder.
    folder: Rc<Path>,
    /// Done means that it is in Immich.
    marks: Marks,
    /// Whether to say why the file is left out. All tiles share it.
    shows_reason: BoolBinding,
    thumbnails: Thumbnails,
}

/// The widgets that show one tile, and later on another.
struct TileWidgets {
    /// Tells which position in the grid the widgets are used for.
    item: gtk::ListItem,
    /// Shown until there is a thumbnail.
    icon: gtk::Image,
    picture: gtk::Picture,
    /// Says that the file is in Immich.
    done: gtk::Image,
    /// Says that the photo has no location. It never shows along with `done`.
    warning: gtk::Image,
    /// Says why the file isn't uploaded with the rest. It never shows along with the other two.
    withheld: gtk::Image,
    /// Says what stands out about a video.
    special: gtk::Label,
    /// Says that the file belongs together with others.
    related: gtk::Image,
    /// Make the marks follow the tile.
    bindings: Vec<glib::Binding>,
    name: gtk::Label,
    /// Says the same as the tooltip of `withheld`.
    reason: gtk::Label,
    /// Waits for the thumbnail.
    waiting: Option<glib::JoinHandle<()>>,
}

impl RelmGridItem for Tile {
    type Root = gtk::Box;
    type Widgets = TileWidgets;

    /// Makes the widgets, before it is known what they will show.
    fn setup(item: &gtk::ListItem) -> (gtk::Box, TileWidgets) {
        relm4::view! {
            root = gtk::Box {
                set_orientation: gtk::Orientation::Vertical,
                set_spacing: 4,
                set_margin_all: 1,

                // Draws widgets on top of its child, which decides the size.
                gtk::Overlay {
                    // Rounds the corners of what is inside too.
                    set_overflow: gtk::Overflow::Hidden,
                    add_css_class: "card",

                    // Shows nothing, but is as high as it is wide, as a picture keeps the shape of its image.
                    gtk::Picture {
                        set_paintable: Some(&gdk::Paintable::new_empty(TILE_SIZE, TILE_SIZE)),
                        set_width_request: TILE_SIZE,
                    },

                    #[name = "icon"]
                    add_overlay = &gtk::Image {
                        set_pixel_size: 32,
                        add_css_class: "dim-label",
                    },

                    #[name = "picture"]
                    add_overlay = &gtk::Picture {
                        // Fills the tile, cutting off what doesn't fit.
                        set_content_fit: gtk::ContentFit::Cover,
                    },

                    #[name = "done"]
                    add_overlay = &gtk::Image {
                        // In `resources`.
                        set_icon_name: Some("cloud-tick-symbolic"),
                        set_tooltip_text: Some("In Immich"),
                        set_halign: gtk::Align::End,
                        set_valign: gtk::Align::Start,
                        set_margin_all: 6,
                        // All are in `style.css`.
                        add_css_class: "mark",
                        add_css_class: "cloud",
                        add_css_class: "done",
                    },

                    #[name = "warning"]
                    add_overlay = &gtk::Image {
                        set_icon_name: Some("location-services-disabled-symbolic"),
                        set_tooltip_text: Some("No Location"),
                        set_halign: gtk::Align::End,
                        set_valign: gtk::Align::Start,
                        set_margin_all: 6,
                        // Both are in `style.css`.
                        add_css_class: "mark",
                        add_css_class: "warning",
                    },

                    #[name = "withheld"]
                    add_overlay = &gtk::Image {
                        set_icon_name: Some("media-playback-pause-symbolic"),
                        set_halign: gtk::Align::End,
                        set_valign: gtk::Align::Start,
                        set_margin_all: 6,
                        // Both are in `style.css`.
                        add_css_class: "mark",
                        add_css_class: "warning",
                    },

                    #[name = "related"]
                    add_overlay = &gtk::Image {
                        // In `resources`.
                        set_icon_name: Some("chain-symbolic"),
                        set_halign: gtk::Align::Start,
                        set_valign: gtk::Align::End,
                        set_margin_all: 6,
                        // Both are in `style.css`.
                        add_css_class: "mark",
                        add_css_class: "related",
                    },

                    #[name = "special"]
                    add_overlay = &gtk::Label {
                        set_halign: gtk::Align::End,
                        set_valign: gtk::Align::End,
                        set_margin_all: 6,
                        // In `style.css`.
                        add_css_class: "special",
                    },
                },

                #[name = "name"]
                gtk::Label {
                    set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                    // Otherwise a long name would make every column wider.
                    set_max_width_chars: 1,
                    set_hexpand: true,
                    add_css_class: "caption",
                },

                #[name = "reason"]
                gtk::Label {
                    set_ellipsize: gtk::pango::EllipsizeMode::End,
                    set_max_width_chars: 1,
                    set_hexpand: true,
                    add_css_class: "caption",
                    add_css_class: "dim-label",
                },
            }
        }
        let widgets = TileWidgets {
            item: item.clone(),
            icon,
            picture,
            done,
            warning,
            withheld,
            special,
            related,
            bindings: Vec::new(),
            name,
            reason,
            waiting: None,
        };
        (root, widgets)
    }

    /// Makes the widgets show this tile. Happens again and again while scrolling, so it has to be quick.
    fn bind(&mut self, widgets: &mut TileWidgets, _root: &mut gtk::Box) {
        let icon = match self.file.kind {
            MediaKind::Video => "video-x-generic-symbolic",
            MediaKind::Photo | MediaKind::Raw | MediaKind::Sidecar => "image-x-generic-symbolic",
        };
        widgets.icon.set_icon_name(Some(icon));
        let name = self.file.path.file_name().unwrap_or_default();
        widgets.name.set_label(&name.to_string_lossy());

        // Copies the value now, and again each time it changes.
        let images: [(_, &gtk::Widget); 3] = [
            (&self.marks.is_done, widgets.done.upcast_ref()),
            (&self.marks.is_unlocated, widgets.warning.upcast_ref()),
            (&self.shows_reason, widgets.reason.upcast_ref()),
        ];
        widgets.bindings = images
            .map(|(mark, widget)| mark.bind_property("value", widget, "visible"))
            .map(|binding| binding.sync_create().build())
            .into();
        let texts: [(_, &gtk::Widget, _); 3] = [
            (&self.marks.label, widgets.special.upcast_ref(), "label"),
            (
                &self.marks.withheld,
                widgets.withheld.upcast_ref(),
                "tooltip-text",
            ),
            (
                &self.marks.relatives,
                widgets.related.upcast_ref(),
                "tooltip-text",
            ),
        ];
        let reason = &self.marks.withheld;
        let reason = reason.bind_property("value", &widgets.reason, "label");
        widgets.bindings.push(reason.sync_create().build());
        for (text, widget, property) in texts {
            let binding = text.bind_property("value", widget, property);
            widgets.bindings.push(binding.sync_create().build());
            let binding = text
                .bind_property("value", widget, "visible")
                .transform_to(|_, text: &str| Some(!text.is_empty()));
            widgets.bindings.push(binding.sync_create().build());
        }

        let position = widgets.item.position();
        let receiver = self.thumbnails.request(&self.folder, &self.file, position);
        let icon = widgets.icon.clone();
        let picture = widgets.picture.clone();
        // Runs on this thread, whenever it has nothing else to do.
        widgets.waiting = Some(glib::spawn_future_local(async move {
            if let Ok(texture) = receiver.await {
                picture.set_paintable(Some(&texture));
                icon.set_icon_name(None);
            }
        }));
    }

    /// Clears the widgets when this tile is scrolled away, before they show another.
    fn unbind(&mut self, widgets: &mut TileWidgets, _root: &mut gtk::Box) {
        if let Some(waiting) = widgets.waiting.take() {
            // Drops the receiver, which withdraws the request.
            waiting.abort();
        }
        for binding in widgets.bindings.drain(..) {
            binding.unbind();
        }
        widgets.picture.set_paintable(gdk::Paintable::NONE);
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    #[test]
    fn finds_the_position_from_how_far_down_it_is() {
        assert_eq!(position_at(0.5, 100), 50);
        assert_eq!(position_at(2.0, 100), 99);
        // Before the grid has a height.
        assert_eq!(position_at(f64::NAN, 0), 0);
    }

    #[test]
    fn counts_only_files_that_should_have_a_location() {
        let folder = tempfile::tempdir().unwrap();
        let files =
            [("a.jpg", MediaKind::Photo), ("a.xmp", MediaKind::Sidecar)].map(|(name, kind)| {
                let path = folder.path().join(name);
                std::fs::write(&path, "no metadata").unwrap();
                MediaFile {
                    path,
                    kind,
                    size: 11,
                    modified: std::time::UNIX_EPOCH,
                }
            });
        let database = Database::open(&folder.path().join("state.db")).unwrap();
        assert_eq!(
            count_unlocated(&database, folder.path(), &files).unwrap(),
            1
        );
    }

    #[test]
    fn counts_items() {
        assert_eq!(counts(1240, 52, 0, 1), "1240 items · 52 not uploaded");
        assert_eq!(counts(1, 0, 0, 0), "1 item · everything uploaded");
        assert_eq!(counts(2, 0, 0, 1), "2 items · nothing new");
        assert_eq!(counts(1625, 437, 2, 0), "437 new · 2 no location");
    }

    #[test]
    fn only_gives_the_year_when_it_is_another() {
        let taken = date(2026, 11, 15);
        assert_eq!(day(taken, date(2026, 12, 28)), "Sunday 15 November");
        assert_eq!(day(taken, date(2027, 1, 1)), "Sunday 15 November 2026");
    }

    #[test]
    fn finds_the_other_half_of_a_pair() {
        let file = |path: &str, kind| MediaFile {
            path: path.into(),
            kind,
            size: 1,
            modified: std::time::UNIX_EPOCH,
        };
        let raw = file("/a/1.RAF", MediaKind::Raw);
        let jpeg = file("/a/1.JPG", MediaKind::Photo);
        let others = [
            file("/b/1.JPG", MediaKind::Photo),
            file("/a/2.JPG", MediaKind::Photo),
            file("/a/1.MOV", MediaKind::Video),
        ];
        let all: Vec<_> = [&raw, &jpeg].into_iter().chain(&others).collect();
        assert_eq!(other_halves(std::slice::from_ref(&raw), &all), [&jpeg]);
        assert_eq!(other_halves(std::slice::from_ref(&jpeg), &all), [&raw]);
        assert!(other_halves(&[raw.clone(), jpeg.clone()], &all).is_empty());
        assert!(other_halves(&others, &all).is_empty());
    }
}
