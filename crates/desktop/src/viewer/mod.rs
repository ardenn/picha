//! The page that shows one photo or video at a time, in place of the page it was opened from.

mod chart;
mod export_video;
mod follow;
mod route;
mod telemetry;
mod track_map;
mod video;

use std::{
    cell::Cell,
    collections::HashMap,
    fs::File,
    path::{Path, PathBuf},
    time::Duration,
};

use adw::{gdk, gio, glib, prelude::*};
use jiff::civil::DateTime;
use picha_core::{
    local_time, make_video::NewVideo, media::MediaKind, scan::MediaFile, still::Still,
};
use picha_telemetry::mp4::{Mp4Error, find_packets};
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, RelmWidgetExt,
    adw, gtk,
};
use tracing::warn;

pub use self::video::Speed;
use self::{export_video::ExportVideo, telemetry::Telemetry, video::Video};
use crate::details::load_preview;

/// The longest side of a photo, in pixels, if the size of the screen isn't known.
const DEFAULT_SIDE: u32 = 2560;
/// How long the controls stay on a full screen once the pointer rests.
const REST: Duration = Duration::from_millis(2500);

// They don't depend on one another, so together they aren't a state.
#[expect(clippy::struct_excessive_bools)]
pub struct Viewer {
    files: Vec<MediaFile>,
    /// When the files were taken, in local time, as far as that is known.
    times: HashMap<PathBuf, DateTime>,
    /// The position in `files` of the one that is shown. There always is one.
    index: usize,
    /// The file that is shown and its neighbours, by position. `None` for one that can't be shown. Videos are
    /// only here if they can't be played.
    images: HashMap<usize, Option<gdk::Texture>>,
    /// The position of the file that is being read. Only one is at a time, as each takes a lot of memory.
    reading: Option<usize>,
    /// How large to make a photo.
    side: u32,
    is_fullscreen: bool,
    /// Whether the pointer hasn't moved for a while on a full screen, which hides the controls.
    is_resting: bool,
    /// Waits for the pointer to rest.
    resting: Option<glib::JoinHandle<()>>,
    /// Plays the videos. `None` if there are none among the files.
    video: Option<Controller<Video>>,
    /// The size and frame rate of the video that is shown, once they are known.
    format: Option<String>,
    /// The map and charts. `None` if there are no videos among the files.
    telemetry: Option<Controller<Telemetry>>,
    /// Whether the video that is shown has telemetry. Until that is known, it is about the video before, so that nothing
    /// comes and goes when both have it.
    has_telemetry: bool,
    /// Whether the user wants to see the map and charts, for each video that has them.
    wants_map: bool,
    /// The dialog that was opened last. It stops working if this is dropped.
    export: Option<Controller<ExportVideo>>,
}

/// The files to go through, and which one to start with.
#[derive(Debug)]
pub struct Init {
    files: Vec<MediaFile>,
    index: usize,
    times: HashMap<PathBuf, DateTime>,
    wants_map: bool,
}

impl Init {
    /// Starts with the file that has this path. Returns `None` if it isn't there, or is nothing to look at.
    pub fn new(files: impl Iterator<Item = MediaFile>, path: &Path) -> Option<Self> {
        let files: Vec<_> = files
            .filter(|file| file.kind != MediaKind::Sidecar)
            .collect();
        let index = files.iter().position(|file| file.path == path)?;
        Some(Self {
            files,
            index,
            times: HashMap::new(),
            wants_map: false,
        })
    }

    /// Opens the map and charts right away.
    pub fn with_map(self) -> Self {
        Self {
            wants_map: true,
            ..self
        }
    }

    /// Adds when the files were taken, in local time. For the others, it is when they were last modified.
    pub fn with_times(self, times: HashMap<PathBuf, DateTime>) -> Self {
        Self { times, ..self }
    }
}

#[derive(Debug)]
pub enum Input {
    Previous,
    Next,
    /// Fill the screen, or go back to a window.
    ToggleFullscreen,
    /// Whether the window fills the screen has changed.
    Fullscreen(bool),
    /// Leave the full screen, or else the viewer.
    Escape,
    /// The pointer was moved.
    PointerMoved,
    /// The pointer hasn't moved for a while.
    PointerRests,
    /// Sent by the component that plays videos.
    Video(video::Output),
    /// A key for the video, if one is shown.
    ControlVideo(video::Input),
    /// Show or hide the map and charts.
    ToggleMap,
    /// Let the user save the track of the video.
    Export,
    /// Let the user save a copy of the video with its telemetry on top.
    ExportVideo,
    /// The user wants to add locations to photos from this video.
    UseTrack,
    /// Sent by the component with the map and charts.
    Telemetry(telemetry::Output),
    /// Let the user choose another program to open the file with.
    OpenWith,
}

#[derive(Debug)]
pub enum Output {
    /// Go back to the page it was opened from.
    Close,
    /// Save a frame of a video as a photo.
    Save(Still),
    /// Make a copy of a video with its telemetry on top.
    SaveOverlay(NewVideo),
    /// Add locations to photos from the track of this video.
    UseTrack(PathBuf),
}

#[derive(Debug)]
pub enum CommandOutput {
    /// The file at this position has been read.
    Read(usize, Option<gdk::Texture>),
    /// Whether this video has telemetry.
    HasTelemetry(PathBuf, bool),
}

#[relm4::component(pub)]
impl Component for Viewer {
    type Init = Init;
    type Input = Input;
    type Output = Output;
    type CommandOutput = CommandOutput;

    view! {
        // Keeps bars fixed at the top or bottom, with the content between them.
        adw::ToolbarView {
            // Has the controls of a video, which `init` adds.
            #[watch]
            set_reveal_bottom_bars: model.is_video() && !model.is_resting,
            // Otherwise the picture would change size each time they come and go.
            #[watch]
            set_extend_content_to_bottom_edge: model.is_fullscreen,
            #[watch]
            set_cursor_from_name: model.is_resting.then_some("none"),

            // The title bar, with room for buttons at either end.
            add_top_bar = &adw::HeaderBar {
                // `set_reveal_top_bars` would slide it, after which GTK 4.22 leaves bits of the title behind.
                #[watch]
                set_visible: !model.is_fullscreen,
                // The one of our own closes the viewer. This one would show the sidebar.
                set_show_back_button: false,

                // A title with a smaller line below it.
                #[wrap(Some)]
                set_title_widget = &adw::WindowTitle {
                    #[watch]
                    set_title: &model.name(),
                    #[watch]
                    set_subtitle: &model.subtitle(),
                },

                pack_start = &gtk::Button {
                    set_icon_name: "go-previous-symbolic",
                    set_tooltip_text: Some("Back"),
                    connect_clicked[sender] => move |_| {
                        // Only fails if the window has been closed.
                        let _ = sender.output(Output::Close);
                    },
                },

                pack_end = &gtk::Button {
                    set_icon_name: "view-fullscreen-symbolic",
                    set_tooltip_text: Some("Full Screen"),
                    connect_clicked => Input::ToggleFullscreen,
                },

                pack_end = &gtk::Button {
                    set_icon_name: "document-open-symbolic",
                    set_tooltip_text: Some("Open With…"),
                    connect_clicked => Input::OpenWith,
                },

                pack_end = &gtk::Button {
                    #[watch]
                    set_label: if model.wants_map {
                        "Hide Map and Charts"
                    } else {
                        "Show Map and Charts"
                    },
                    #[watch]
                    set_visible: model.is_video() && model.has_telemetry,
                    connect_clicked => Input::ToggleMap,
                },

                pack_end = &gtk::Button {
                    set_label: "Use for Geotagging",
                    set_tooltip_text: Some("Add Locations to Photos from This Track"),
                    #[watch]
                    set_visible: model.shows_map(),
                    connect_clicked => Input::UseTrack,
                },

                // A button that opens a menu.
                pack_end = &gtk::MenuButton {
                    set_label: "Export",
                    set_menu_model: Some(&export_menu),
                    #[watch]
                    set_visible: model.shows_map(),
                },
            },

            // The video gets three of five columns while the map is there, and otherwise all.
            gtk::Grid {
                set_column_homogeneous: true,

                // Draws widgets on top of its child, which decides the size.
                #[name = "stage"]
                attach[0, 0, 3, 1] = &gtk::Overlay {
                    // Rounds the corners of what is inside too.
                    set_overflow: gtk::Overflow::Hidden,
                    set_vexpand: true,
                    set_hexpand: true,
                    // Takes the keyboard when the page opens, rather than a button that Space or Enter would then press.
                    set_focusable: true,
                    // In `style.css`.
                    add_css_class: "stage",
                    #[watch]
                    set_class_active: ("fills-screen", model.is_fullscreen),
                    connect_map => |stage| {
                        let stage = stage.clone();
                        // The stack that holds the pages gives the focus to a button after this.
                        glib::idle_add_local_once(move || _ = stage.grab_focus());
                    },

                    // Shows one of its children at a time.
                    gtk::Stack {
                        add_named[Some("reading")] = &adw::Spinner {},

                        // A centred icon, title and description that fill the page, with a widget below.
                        add_named[Some("unreadable")] = &adw::StatusPage {
                            set_icon_name: Some("image-missing-symbolic"),
                            set_title: "Can’t Be Shown",
                            set_description: Some(
                                "The file may be damaged or gone, or a codec for it isn’t installed.",
                            ),

                            gtk::Button {
                                set_label: "Open With…",
                                set_halign: gtk::Align::Center,
                                add_css_class: "pill",
                                connect_clicked => Input::OpenWith,
                            },
                        },

                        add_named[Some("image")] = &gtk::Picture {
                            // Shows the whole photo, and doesn't enlarge a small one.
                            set_content_fit: gtk::ContentFit::ScaleDown,
                            #[watch]
                            set_paintable: model.image(),
                        },

                        // Holds the picture of a video.
                        #[name = "screen"]
                        add_named[Some("video")] = &adw::Bin {},

                        // Last, as the children have to be there first.
                        #[watch]
                        set_visible_child_name: model.view(),
                    },

                    add_overlay = &gtk::Button {
                        set_icon_name: "go-previous-symbolic",
                        set_tooltip_text: Some("Previous"),
                        set_halign: gtk::Align::Start,
                        set_valign: gtk::Align::Center,
                        set_margin_all: 14,
                        // Makes it readable on any photo.
                        add_css_class: "osd",
                        add_css_class: "circular",
                        #[watch]
                        set_visible: model.index > 0 && !model.is_resting,
                        connect_clicked => Input::Previous,
                    },

                    add_overlay = &gtk::Button {
                        set_icon_name: "go-next-symbolic",
                        set_tooltip_text: Some("Next"),
                        set_halign: gtk::Align::End,
                        set_valign: gtk::Align::Center,
                        set_margin_all: 14,
                        add_css_class: "osd",
                        add_css_class: "circular",
                        #[watch]
                        set_visible: model.index + 1 < model.files.len() && !model.is_resting,
                        connect_clicked => Input::Next,
                    },

                    add_overlay = &gtk::Button {
                        set_icon_name: "view-restore-symbolic",
                        set_tooltip_text: Some("Leave Full Screen"),
                        set_halign: gtk::Align::End,
                        set_valign: gtk::Align::Start,
                        set_margin_all: 14,
                        add_css_class: "osd",
                        add_css_class: "circular",
                        #[watch]
                        set_visible: model.is_fullscreen && !model.is_resting,
                        connect_clicked => Input::ToggleFullscreen,
                    },
                },

                // Holds the map. Hidden when that is, as it would take up columns.
                #[name = "map"]
                attach[3, 0, 2, 1] = &adw::Bin {
                    #[watch]
                    set_visible: model.shows_map() && !model.is_fullscreen,
                },
            },
        }
    }

    fn init(
        Init {
            files,
            index,
            times,
            wants_map,
        }: Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let mut model = Viewer {
            files,
            times,
            index,
            images: HashMap::new(),
            reading: None,
            side: screen_side().unwrap_or(DEFAULT_SIDE),
            is_fullscreen: false,
            is_resting: false,
            resting: None,
            video: None,
            format: None,
            telemetry: None,
            has_telemetry: false,
            export: None,
            wants_map,
        };
        if model.files.iter().any(|file| file.kind == MediaKind::Video) {
            let video = Video::builder()
                .launch(())
                .forward(sender.input_sender(), Input::Video);
            root.add_bottom_bar(video.widget());
            model.video = Some(video);
            let telemetry = Telemetry::builder()
                .launch(())
                .forward(sender.input_sender(), Input::Telemetry);
            root.add_bottom_bar(telemetry.widget());
            model.telemetry = Some(telemetry);
        }
        let export_menu = gio::Menu::new();
        export_menu.append(Some("Track…"), Some("viewer.export-track"));
        export_menu.append(Some("Video with Telemetry…"), Some("viewer.export-video"));
        root.insert_action_group("viewer", Some(&export_actions(&sender)));
        let widgets = view_output!();
        if let Some(video) = &model.video {
            widgets.screen.set_child(Some(video.model().surface()));
        }
        if let Some(telemetry) = &model.telemetry {
            let telemetry = telemetry.model();
            widgets.map.set_child(Some(telemetry.map()));
            widgets.stage.add_overlay(telemetry.chips());
        }
        root.add_controller(shortcuts(&sender));
        root.add_controller(pointer(&sender));
        model.open(&sender);
        model.arrange();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::Previous => {
                if let Some(index) = self.index.checked_sub(1) {
                    self.show(index, &sender);
                }
            }
            Input::Next => self.show(self.index + 1, &sender),
            Input::ToggleFullscreen => {
                if let Some(window) = window(root) {
                    window.set_fullscreened(!window.is_fullscreen());
                }
            }
            Input::Fullscreen(is_fullscreen) => {
                self.is_fullscreen = is_fullscreen;
                if let Some(video) = &self.video {
                    // In `style.css`, as they are then on top of the picture.
                    video
                        .widget()
                        .set_class_active("fills-screen", is_fullscreen);
                }
                self.wait_for_rest(&sender);
            }
            Input::PointerMoved => self.wait_for_rest(&sender),
            // The controls stay for as long as the pointer is on them.
            Input::PointerRests if self.is_pointer_on_controls() => self.wait_for_rest(&sender),
            Input::PointerRests => self.is_resting = self.is_fullscreen,
            Input::Video(video::Output::ToggleFullscreen) => sender.input(Input::ToggleFullscreen),
            Input::Video(video::Output::SaveFrame {
                path,
                frame,
                position,
            }) => {
                if let Some(video) = self.files.iter().find(|file| file.path == path) {
                    let _ = sender.output(Output::Save(Still {
                        video: video.clone(),
                        frame,
                        position,
                    }));
                }
            }
            // Another file may have been opened since.
            Input::Video(video::Output::Unplayable(path)) if self.file().path == path => {
                self.images.insert(self.index, None);
            }
            Input::Video(video::Output::Format {
                path,
                width,
                height,
                frame_rate,
            }) if self.file().path == path => {
                let size = resolution(width, height);
                self.format = Some(format!("{size} · {frame_rate:.0} fps"));
            }
            Input::Video(video::Output::Unplayable(_) | video::Output::Format { .. }) => {}
            Input::ControlVideo(input) => {
                if let Some(video) = &self.video {
                    video.emit(input);
                }
            }
            Input::Video(video::Output::Position(position)) => {
                if let Some(telemetry) = &self.telemetry {
                    telemetry.emit(telemetry::Input::Position(position));
                }
            }
            Input::ToggleMap => {
                self.wants_map = !self.wants_map;
                self.read_telemetry();
            }
            Input::Export => {
                if let Some(telemetry) = &self.telemetry {
                    telemetry.emit(telemetry::Input::Export);
                }
            }
            Input::ExportVideo => self.open_export(&sender, root),
            Input::UseTrack => {
                let _ = sender.output(Output::UseTrack(self.file().path.clone()));
            }
            Input::Telemetry(telemetry::Output::Seek(position)) => {
                sender.input(Input::ControlVideo(video::Input::Seek(position)));
            }
            Input::Escape if self.is_fullscreen => sender.input(Input::ToggleFullscreen),
            // Only fails if the window has been closed.
            Input::Escape => _ = sender.output(Output::Close),
            Input::OpenWith => {
                // Otherwise it would go on while the other program plays it too.
                if let Some(video) = &self.video {
                    video.emit(video::Input::Pause);
                }
                let file = gio::File::for_path(&self.file().path);
                let launcher = gtk::FileLauncher::new(Some(&file));
                // Asks which program to use, even if there is a default one.
                launcher.set_always_ask(true);
                launcher.launch(window(root).as_ref(), gio::Cancellable::NONE, |result| {
                    // Closing the dialog counts as an error too.
                    if let Err(error) = result {
                        warn!("did not open the file: {error}");
                    }
                });
            }
        }
        self.arrange();
    }

    fn update_cmd(
        &mut self,
        output: CommandOutput,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        match output {
            CommandOutput::Read(index, image) => {
                self.reading = None;
                // Another file may have been opened since.
                if self.index.abs_diff(index) <= 1 {
                    self.images.insert(index, image);
                }
                self.read(&sender);
            }
            CommandOutput::HasTelemetry(path, has_telemetry) => {
                if self.file().path == path {
                    self.has_telemetry = has_telemetry;
                    self.read_telemetry();
                }
            }
        }
        self.arrange();
    }
}

impl Viewer {
    /// The file that is shown.
    pub fn file(&self) -> &MediaFile {
        &self.files[self.index]
    }

    /// Goes to the file at this position, if there is one.
    fn show(&mut self, index: usize, sender: &ComponentSender<Self>) {
        if index < self.files.len() {
            self.index = index;
            self.images.retain(|other, _| other.abs_diff(index) <= 1);
            self.open(sender);
        }
    }

    /// Starts playing the file if it is a video, and reads the photos that are needed.
    fn open(&mut self, sender: &ComponentSender<Self>) {
        self.format = None;
        if let Some(video) = &self.video {
            video.emit(if self.is_video() {
                video::Input::Open(self.file().path.clone())
            } else {
                video::Input::Close
            });
        }
        if self.is_video() {
            let path = self.file().path.clone();
            sender.spawn_oneshot_command(move || {
                let has_telemetry = has_telemetry(&path);
                CommandOutput::HasTelemetry(path, has_telemetry)
            });
        }
        self.read(sender);
    }

    /// Whether the map and charts are there, other than on a full screen.
    fn shows_map(&self) -> bool {
        self.wants_map && self.has_telemetry && self.is_video()
    }

    /// Reads the telemetry of the video that is shown, if the user wants to see it.
    fn read_telemetry(&self) {
        if let Some(telemetry) = &self.telemetry
            && self.shows_map()
        {
            telemetry.emit(telemetry::Input::Open(Some(self.file().path.clone())));
        }
    }

    /// Opens the dialog to save a copy of the video with its telemetry on top.
    fn open_export(&mut self, sender: &ComponentSender<Self>, root: &adw::ToolbarView) {
        let Some(telemetry) = &self.telemetry else {
            return;
        };
        // Otherwise it would go on behind the dialog.
        if let Some(video) = &self.video {
            video.emit(video::Input::Pause);
        }
        let dialog = ExportVideo::builder()
            .launch(export_video::Init {
                video: self.file().path.clone(),
                position: telemetry.model().position(),
            })
            .forward(sender.output_sender(), Output::SaveOverlay);
        dialog.widget().present(Some(root));
        self.export = Some(dialog);
    }

    /// Shows or hides the parts with telemetry. On a full screen, only the values on top of the video stay.
    fn arrange(&self) {
        if let Some(telemetry) = &self.telemetry {
            let shows_map = self.shows_map();
            telemetry
                .widget()
                .set_visible(shows_map && !self.is_fullscreen);
            telemetry.model().chips().set_visible(shows_map);
        }
    }

    /// Whether a video is shown that can be played, as far as is known.
    fn is_video(&self) -> bool {
        self.file().kind == MediaKind::Video && !self.images.contains_key(&self.index)
    }

    /// Shows the controls until the pointer has rested for a while.
    fn wait_for_rest(&mut self, sender: &ComponentSender<Self>) {
        self.is_resting = false;
        if let Some(resting) = self.resting.take() {
            resting.abort();
        }
        if self.is_fullscreen {
            let sender = sender.clone();
            self.resting = Some(glib::spawn_future_local(async move {
                glib::timeout_future(REST).await;
                sender.input(Input::PointerRests);
            }));
        }
    }

    fn is_pointer_on_controls(&self) -> bool {
        self.video.as_ref().is_some_and(|video| {
            let flags = video.widget().state_flags();
            flags.contains(gtk::StateFlags::PRELIGHT)
        })
    }

    /// Reads the next file that is needed in the background, unless one is being read already.
    fn read(&mut self, sender: &ComponentSender<Self>) {
        if self.reading.is_some() {
            return;
        }
        let is_read = |index: usize| {
            self.files[index].kind == MediaKind::Video || self.images.contains_key(&index)
        };
        let Some(index) = next_to_read(self.index, self.files.len(), is_read) else {
            return;
        };
        self.reading = Some(index);
        let path = self.files[index].path.clone();
        let side = self.side;
        sender.spawn_oneshot_command(move || CommandOutput::Read(index, load_preview(&path, side)));
    }

    fn image(&self) -> Option<&gdk::Texture> {
        self.images.get(&self.index)?.as_ref()
    }

    fn view(&self) -> &'static str {
        match self.images.get(&self.index) {
            None if self.is_video() => "video",
            None => "reading",
            Some(None) => "unreadable",
            Some(Some(_)) => "image",
        }
    }

    fn name(&self) -> String {
        let name = self.file().path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    fn subtitle(&self) -> String {
        let mut position = format!("{} of {}", self.index + 1, self.files.len());
        if let Some(format) = &self.format {
            position = format!("{position} · {format}");
        }
        let file = self.file();
        let taken = self.times.get(&file.path).copied();
        match taken.or_else(|| local_time::modified(file)) {
            Some(time) => format!("{position} · {}", time.strftime("%-d %b %Y")),
            None => position,
        }
    }
}

/// What the menu for exporting does.
fn export_actions(sender: &ComponentSender<Viewer>) -> gio::SimpleActionGroup {
    let actions = gio::SimpleActionGroup::new();
    let track: fn() -> Input = || Input::Export;
    let video: fn() -> Input = || Input::ExportVideo;
    for (name, input) in [("export-track", track), ("export-video", video)] {
        let action = gio::SimpleAction::new(name, None);
        let sender = sender.clone();
        action.connect_activate(move |_, _| sender.input(input()));
        actions.add_action(&action);
    }
    actions
}

/// Looks only at the index of the video, which is quick even for a large one.
fn has_telemetry(path: &Path) -> bool {
    let packets = File::open(path)
        .map_err(Mp4Error::from)
        .and_then(|mut file| find_packets(&mut file));
    packets.is_ok_and(|packets| !packets.is_empty())
}

/// The position of the file to read next: the one that is shown, and then the ones after and before it.
fn next_to_read(index: usize, count: usize, is_read: impl Fn(usize) -> bool) -> Option<usize> {
    [Some(index), index.checked_add(1), index.checked_sub(1)]
        .into_iter()
        .flatten()
        .find(|index| *index < count && !is_read(*index))
}

/// Writes the size of a video the way cameras do, as in "5.3K", "4K" or "1080p".
fn resolution(width: i32, height: i32) -> String {
    // One that was filmed upright counts the same.
    let (long, short) = (width.max(height), width.min(height));
    if long < 2000 {
        return format!("{short}p");
    }
    // Leaves out a decimal that is zero.
    format!("{}K", (f64::from(long) / 100.0).round() / 10.0).replace("3.8K", "4K")
}

/// The longest side of the largest screen, in its own pixels.
fn screen_side() -> Option<u32> {
    let monitors = gdk::Display::default()?.monitors();
    monitors
        .iter::<gdk::Monitor>()
        .filter_map(Result::ok)
        .filter_map(|monitor| {
            let area = monitor.geometry();
            let side = area.width().max(area.height()) * monitor.scale_factor();
            u32::try_from(side).ok().filter(|side| *side > 0)
        })
        .max()
}

fn window(root: &adw::ToolbarView) -> Option<gtk::Window> {
    root.root().and_downcast()
}

/// Handles the keys of the viewer.
fn shortcuts(sender: &ComponentSender<Viewer>) -> gtk::EventControllerKey {
    let keys = gtk::EventControllerKey::new();
    // Sees a key before the widget that has the focus does, as the arrow keys would move between the buttons.
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let sender = sender.clone();
    keys.connect_key_pressed(move |_, key, _, modifiers| {
        // Others, such as Alt+Left, may mean something else.
        if modifiers.intersects(gdk::ModifierType::ALT_MASK | gdk::ModifierType::CONTROL_MASK) {
            return glib::Propagation::Proceed;
        }
        sender.input(match key {
            gdk::Key::Left => Input::Previous,
            gdk::Key::Right => Input::Next,
            gdk::Key::F11 => Input::ToggleFullscreen,
            gdk::Key::Escape => Input::Escape,
            // Does nothing while a photo is shown.
            gdk::Key::space => Input::ControlVideo(video::Input::TogglePlaying),
            gdk::Key::comma => Input::ControlVideo(video::Input::PreviousFrame),
            gdk::Key::s => Input::ControlVideo(video::Input::SaveFrame),
            gdk::Key::period => Input::ControlVideo(video::Input::NextFrame),
            _ => return glib::Propagation::Proceed,
        });
        glib::Propagation::Stop
    });
    keys
}

/// Tells when the pointer is moved.
fn pointer(sender: &ComponentSender<Viewer>) -> gtk::EventControllerMotion {
    let motion = gtk::EventControllerMotion::new();
    motion.set_propagation_phase(gtk::PropagationPhase::Capture);
    let sender = sender.clone();
    let last = Cell::new((0.0, 0.0));
    motion.connect_motion(move |_, x, y| {
        // Also sent when something else moves below the pointer.
        if last.replace((x, y)) != (x, y) {
            sender.input(Input::PointerMoved);
        }
    });
    motion
}

#[cfg(test)]
mod tests {
    use std::time::{Instant, UNIX_EPOCH};

    use super::*;

    fn file(name: &str) -> MediaFile {
        MediaFile {
            path: name.into(),
            kind: MediaKind::from_path(Path::new(name)).unwrap(),
            size: 1,
            modified: UNIX_EPOCH,
        }
    }

    #[test]
    fn leaves_out_what_is_nothing_to_look_at() {
        let open = |path: &str| {
            let files = ["a.jpg", "a.xmp", "b.mp4"].map(file);
            Init::new(files.into_iter(), Path::new(path)).map(|init| (init.files.len(), init.index))
        };
        assert_eq!(open("b.mp4"), Some((2, 1)));
        assert_eq!(open("a.xmp"), None);
        assert_eq!(open("gone.jpg"), None);
    }

    /// Plays a real video, as the map and charts follow the player.
    #[test]
    #[ignore = "needs a desktop, and the path of a 30 fps GoPro video with GPS in `PICHA_TEST_VIDEO`"]
    fn map_and_charts_follow_the_video() {
        let video = PathBuf::from(std::env::var_os("PICHA_TEST_VIDEO").unwrap());
        adw::init().unwrap();
        clapper_player::init().unwrap();
        relm4::set_global_css(include_str!("../style.css"));
        let files = [file("a.jpg"), file(video.to_str().unwrap())];
        let viewer = Viewer::builder()
            .launch(Init::new(files.into_iter(), &video).unwrap().with_map())
            .detach();
        let window = adw::Window::builder()
            .default_width(1100)
            .default_height(860)
            .content(viewer.widget())
            .build();
        window.present();
        let wait_for = |what: &str, holds: &dyn Fn(&Viewer, &Telemetry, &Video) -> bool| {
            let start = Instant::now();
            loop {
                glib::MainContext::default().iteration(false);
                let model = viewer.model();
                let (telemetry, video) = (model.telemetry.as_ref(), model.video.as_ref());
                if holds(&model, &telemetry.unwrap().model(), &video.unwrap().model()) {
                    return;
                }
                assert!(start.elapsed().as_secs() < 15, "{what}");
            }
        };

        wait_for("shows the map", &|viewer, telemetry, _| {
            viewer.shows_map() && telemetry.is_read() && telemetry.map().is_mapped()
        });
        wait_for("follows the player", &|_, telemetry, _| {
            telemetry.position() > 0.5
        });
        wait_for("offers fast speeds", &|_, _, video| {
            video.speed_names() == ["slow", "half", "normal", "double", "quadruple", "octuple"]
        });
        viewer.emit(Input::ControlVideo(video::Input::Pause));
        viewer.emit(Input::Telemetry(telemetry::Output::Seek(3.0)));
        wait_for("follows a click on a chart", &|_, telemetry, video| {
            video.is_settled_at(3.0) && (telemetry.position() - 3.0).abs() < 0.1
        });
        viewer.emit(Input::ToggleMap);
        wait_for("hides the map", &|_, telemetry, _| {
            !telemetry.map().is_mapped()
        });
        viewer.emit(Input::ToggleMap);
        wait_for("shows it where it was", &|_, telemetry, _| {
            telemetry.map().is_mapped() && (telemetry.position() - 3.0).abs() < 0.1
        });
        viewer.emit(Input::Previous);
        wait_for("has none for a photo", &|_, telemetry, _| {
            !telemetry.map().is_mapped() && !telemetry.chips().is_visible()
        });
    }

    #[test]
    #[ignore = "needs a desktop"]
    fn a_photo_fills_the_page_without_any_videos() {
        adw::init().unwrap();
        let files = ["a.jpg", "b.jpg"].map(file);
        let viewer = Viewer::builder()
            .launch(Init::new(files.into_iter(), Path::new("a.jpg")).unwrap())
            .detach();
        let window = adw::Window::builder()
            .default_width(1100)
            .default_height(860)
            .content(viewer.widget())
            .build();
        window.present();
        let stage = viewer.widgets().stage.clone();
        let start = Instant::now();
        while stage.width() == 0 {
            glib::MainContext::default().iteration(false);
            assert!(start.elapsed().as_secs() < 15, "shows the page");
        }
        assert_eq!(stage.width(), stage.parent().unwrap().width());
    }

    #[test]
    fn writes_the_size_of_a_video() {
        assert_eq!(resolution(5312, 2988), "5.3K");
        assert_eq!(resolution(3840, 2160), "4K");
        assert_eq!(resolution(2160, 3840), "4K");
        assert_eq!(resolution(2704, 1520), "2.7K");
        assert_eq!(resolution(1920, 1080), "1080p");
    }

    #[test]
    fn reads_the_file_that_is_shown_before_its_neighbours() {
        let order = |index, count| {
            let mut read = Vec::new();
            while let Some(next) = next_to_read(index, count, |index| read.contains(&index)) {
                read.push(next);
            }
            read
        };
        assert_eq!(order(5, 10), [5, 6, 4]);
        assert_eq!(order(0, 10), [0, 1]);
        assert_eq!(order(9, 10), [9, 8]);
        assert_eq!(order(0, 1), [0]);
    }
}
