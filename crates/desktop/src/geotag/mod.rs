//! The page to add locations to photos, from tracks or by hand.

pub mod map;
mod photo_item;
mod session;
mod track_row;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use adw::{gio, prelude::*};
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use picha_core::{
    config::{self, Config, ConfigError},
    database::{Database, DatabaseError},
    edit::{self, EditError, PlannedEdit},
    exiftool::Exiftool,
    geotag::parse_position,
    gopro::{Filmed, Gps, Mp4Error},
    gpx::{self, GpxError, Track},
    library,
    media::MediaKind,
    metadata::Position,
    scan::MediaFile,
    still,
};
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, RelmWidgetExt,
    adw,
    binding::{Binding, StringBinding},
    gtk,
    prelude::FactoryVecDeque,
    typed_view::list::TypedListView,
};
use tracing::warn;

use self::{
    map::{PhotoMap, Pin, Style},
    photo_item::PhotoItem,
    session::{Clock, OwnGps, Photo, Placement, Read, Session, WrongZone, write_span, write_times},
    track_row::TrackRow,
};
use crate::{
    details::{coordinates, utc_offset},
    folder_chooser::start_folder,
    review_changes::{self, ReviewChanges},
    thumbnails::Thumbnails,
    time_zones, toast,
};

/// A clock can be this far off, a hundred years, which covers one that was never set. In seconds.
const MAX_OFFSET: f64 = 3_153_600_000.0;
/// Tracks from this long before the first photo until this long after the last one are loaded, as the camera's clock or
/// time zone may turn out to be wrong.
const TRACK_MARGIN: SignedDuration = SignedDuration::from_hours(24);

pub struct Geotag {
    /// The import folder.
    folder: PathBuf,
    thumbnails: Thumbnails,
    /// `None` until the photos have been read.
    session: Option<Session>,
    /// In the same order as the photos in `session`.
    list: TypedListView<PhotoItem, gtk::MultiSelection>,
    tracks: FactoryVecDeque<TrackRow>,
    map: PhotoMap,
    zones: gtk::StringList,
    /// One for each clock in `session`.
    offset_rows: Vec<adw::SpinRow>,
    zones_group: adw::PreferencesGroup,
    /// One for each group of photos with a wrong time zone.
    zone_rows: Vec<(WrongZone, adw::SwitchRow)>,
    /// What a click on the map is for.
    picking: Option<Picking>,
    /// The dialog that was opened last. It stops working if this is dropped.
    review: Option<Controller<ReviewChanges>>,
}

/// What a click on the map says about the selected photos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Picking {
    /// They were taken there.
    Place,
    /// The first of them was taken there, which tells how wrong the clock was.
    Offset,
}

pub struct Init {
    /// The import folder.
    pub folder: PathBuf,
    pub exiftool: Exiftool,
    pub thumbnails: Thumbnails,
    pub files: Vec<MediaFile>,
    /// The other halves of pairs of a raw photo and a JPEG.
    pub paired: Vec<MediaFile>,
}

#[derive(Debug)]
pub enum Input {
    ChooseTrack,
    TracksChosen(Vec<PathBuf>),
    Track(track_row::Output),
    /// The time zone at this position in the list was chosen.
    Zone(u32),
    /// The offset of a clock was changed, in seconds.
    Offset(usize, i64),
    /// Whether the time in these photos was the local one, so that their time zone is to be replaced.
    FixZone(WrongZone, bool),
    /// Other photos may be selected.
    Selected,
    Map(map::Event),
    /// A button was pressed or released that says what a click on the map is for.
    Pick(Picking, bool),
    /// Coordinates were typed for the selected photos.
    Typed(String),
    /// Forget where the user put the selected photos.
    Reset,
    Review,
    Write(Vec<PlannedEdit>),
}

#[derive(Debug)]
pub enum Output {
    /// Go back to the library.
    Close,
    /// Make these changes, which have been reviewed.
    Write {
        description: String,
        edits: Vec<PlannedEdit>,
    },
}

pub enum CommandOutput {
    Loaded(Box<Result<Loaded, LoadError>>),
    Tracks(Vec<(PathBuf, Result<Track, TrackError>)>),
}

// Written by hand, as the photos are too much to print.
impl std::fmt::Debug for CommandOutput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Loaded(_) => "Loaded",
            Self::Tracks(_) => "Tracks",
        })
    }
}

/// What the page starts with.
pub struct Loaded {
    session: Session,
    /// Those from the folders in the settings, around the time of the photos.
    tracks: Vec<(PathBuf, Track)>,
}

/// Why the photos can't be shown.
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error(transparent)]
    Edit(#[from] EditError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Database(#[from] DatabaseError),
    #[error("reading the photos stopped unexpectedly")]
    Stopped,
}

#[relm4::component(pub)]
impl Component for Geotag {
    type Init = Init;
    type Input = Input;
    type Output = Output;
    type CommandOutput = CommandOutput;

    view! {
        // Keeps bars fixed at the top or bottom, with the content between them.
        adw::ToolbarView {
            add_top_bar = &adw::HeaderBar {
                // A title with a smaller line below it.
                #[wrap(Some)]
                set_title_widget = &adw::WindowTitle {
                    set_title: "Geotag",
                    #[watch]
                    set_subtitle: &model.subtitle(),
                },

                pack_start = &gtk::Button {
                    set_icon_name: "go-previous-symbolic",
                    set_tooltip_text: Some("Back to the Library"),
                    connect_clicked[sender] => move |_| {
                        // Only fails if the window has been closed.
                        let _ = sender.output(Output::Close);
                    },
                },

                pack_start = &gtk::Button {
                    connect_clicked => Input::ChooseTrack,

                    // An icon and a label side by side, for use inside a button.
                    adw::ButtonContent {
                        set_icon_name: "list-add-symbolic",
                        set_label: "Add Track…",
                    },
                },

                pack_end = &gtk::Button {
                    set_label: "Review…",
                    set_tooltip_text: Some("Look at the changes before they are written"),
                    add_css_class: "suggested-action",
                    #[watch]
                    set_sensitive: model.located() > 0,
                    connect_clicked => Input::Review,
                },
            },

            gtk::Box {
                // Keeps its child from getting wider than this, and leaves the rest to the map.
                #[name = "side"]
                adw::Clamp {
                    set_hexpand: false,
                    set_width_request: 330,
                    set_maximum_size: 380,
                    set_tightening_threshold: 380,

                    #[wrap(Some)]
                    set_child = &gtk::Box {
                        set_orientation: gtk::Orientation::Vertical,

                        // Adds scroll bars when its content is too big.
                        gtk::ScrolledWindow {
                            set_hscrollbar_policy: gtk::PolicyType::Never,
                            // As high as its content, up to this height.
                            set_propagate_natural_height: true,
                            set_max_content_height: 440,

                            gtk::Box {
                                set_orientation: gtk::Orientation::Vertical,
                                set_spacing: 18,
                                set_margin_all: 12,

                                // A titled list of rows, drawn as one rounded box.
                                #[local_ref]
                                zones_group -> adw::PreferencesGroup {
                                    set_title: "Check the Time Zone",
                                    set_description: Some(
                                        "These photos record another time zone than where they were taken. Turn on those \
                                         that show the local time, to correct only their time zone."
                                    ),
                                    #[watch]
                                    set_visible: !model.zone_rows.is_empty(),
                                },

                                adw::PreferencesGroup {
                                    set_title: "Tracks",
                                    #[watch]
                                    set_description: model.tracks_hint(),

                                    // A row that opens to show more rows.
                                    #[local_ref]
                                    tracks_row -> adw::ExpanderRow {
                                        // Otherwise an `&` in a name would be read as markup.
                                        set_use_markup: false,
                                        #[watch]
                                        set_visible: !model.tracks.is_empty(),
                                        #[watch]
                                        set_title: &model.tracks_title(),
                                        #[watch]
                                        set_subtitle: &model.tracks_summary(),
                                    },
                                },

                                #[name = "clocks_group"]
                                adw::PreferencesGroup {
                                    set_title: "Camera Clock",
                                    // Videos with GPS don't need one.
                                    #[watch]
                                    set_visible: model.session.as_ref().is_some_and(|session| !session.clocks.is_empty()),

                                    // A row that opens a list to choose from.
                                    #[name = "zone_row"]
                                    adw::ComboRow {
                                        set_title: "Time Zone",
                                        set_subtitle: "Goes by where each photo was taken",
                                        set_model: Some(&model.zones),
                                        #[watch]
                                        set_visible: model.needs_zone(),
                                        connect_selected_notify[sender] => move |row| {
                                            sender.input(Input::Zone(row.selected()));
                                        },
                                    },
                                },
                            },
                        },

                        gtk::Separator {},

                        gtk::Box {
                            set_margin_horizontal: 12,
                            set_margin_top: 12,
                            set_spacing: 12,

                            gtk::Label {
                                set_label: "Photos",
                                set_xalign: 0.0,
                                add_css_class: "heading",
                            },
                            gtk::Label {
                                set_hexpand: true,
                                set_xalign: 1.0,
                                set_ellipsize: gtk::pango::EllipsizeMode::End,
                                add_css_class: "caption",
                                add_css_class: "dim-label",
                                #[watch]
                                set_label: &model.counts(),
                            },
                        },

                        gtk::ScrolledWindow {
                            set_hscrollbar_policy: gtk::PolicyType::Never,
                            set_vexpand: true,

                            // Only has widgets for the items on screen and just outside it.
                            #[local_ref]
                            list -> gtk::ListView {
                                add_css_class: "navigation-sidebar",
                            },
                        },
                    },
                },

                gtk::Separator {
                    set_orientation: gtk::Orientation::Vertical,
                },

                // Draws widgets on top of its child, which decides the size.
                gtk::Overlay {
                    set_hexpand: true,

                    #[local_ref]
                    map -> shumate::SimpleMap {
                        set_hexpand: true,
                        set_vexpand: true,
                    },

                    // About the selected photos.
                    add_overlay = &gtk::Box {
                        set_orientation: gtk::Orientation::Vertical,
                        set_spacing: 8,
                        set_halign: gtk::Align::Start,
                        set_valign: gtk::Align::Start,
                        set_margin_all: 12,
                        set_width_request: 260,
                        // In `style.css`.
                        add_css_class: "map-card",
                        #[watch]
                        set_visible: !model.selected().is_empty(),

                        gtk::Label {
                            set_xalign: 0.0,
                            set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                            add_css_class: "heading",
                            #[watch]
                            set_label: &model.selected_name(),
                        },
                        gtk::Label {
                            set_xalign: 0.0,
                            set_wrap: true,
                            set_max_width_chars: 30,
                            add_css_class: "caption",
                            add_css_class: "dim-label",
                            #[watch]
                            set_label: &model.selected_detail(),
                        },

                        #[name = "position_entry"]
                        gtk::Entry {
                            set_placeholder_text: Some("Latitude, longitude"),
                            set_tooltip_text: Some("Type or paste coordinates, such as −1.2921, 36.8219, and press Enter"),
                            // Clicking the icon does the same as pressing Enter.
                            set_secondary_icon_name: Some("object-select-symbolic"),
                            set_secondary_icon_tooltip_text: Some("Use These Coordinates"),
                            connect_activate[sender] => move |entry| {
                                sender.input(Input::Typed(entry.text().into()));
                            },
                            connect_icon_press[sender] => move |entry, _| {
                                sender.input(Input::Typed(entry.text().into()));
                            },
                            connect_changed => move |entry| entry.remove_css_class("error"),
                        },

                        gtk::Box {
                            set_spacing: 6,

                            // A button that stays down.
                            gtk::ToggleButton {
                                set_label: "Place on Map",
                                set_tooltip_text: Some("Then click where it was taken"),
                                #[watch]
                                #[block_signal(place_toggled)]
                                set_active: model.picking == Some(Picking::Place),
                                connect_toggled[sender] => move |button| {
                                    sender.input(Input::Pick(Picking::Place, button.is_active()));
                                } @place_toggled,
                            },
                            gtk::ToggleButton {
                                set_label: "Find Offset",
                                set_tooltip_text: Some(
                                    "Works out how wrong the camera's clock was, from where on the track the photo was taken"
                                ),
                                #[watch]
                                set_visible: model.can_find_offset(),
                                #[watch]
                                #[block_signal(offset_toggled)]
                                set_active: model.picking == Some(Picking::Offset),
                                connect_toggled[sender] => move |button| {
                                    sender.input(Input::Pick(Picking::Offset, button.is_active()));
                                } @offset_toggled,
                            },
                            gtk::Button {
                                set_label: "Reset",
                                set_tooltip_text: Some("Go by the track again"),
                                #[watch]
                                set_visible: model.is_any_placed(),
                                connect_clicked => Input::Reset,
                            },
                        },
                    },

                    // What the marks mean.
                    add_overlay = &gtk::Box {
                        set_spacing: 12,
                        set_halign: gtk::Align::Start,
                        set_valign: gtk::Align::End,
                        set_margin_all: 12,
                        add_css_class: "map-card",
                        add_css_class: "caption",

                        gtk::Box {
                            set_spacing: 6,
                            gtk::Label {
                                add_css_class: "pin",
                                set_valign: gtk::Align::Center,
                            },
                            gtk::Label { set_label: "Exact" },
                        },
                        gtk::Box {
                            set_spacing: 6,
                            gtk::Label {
                                add_css_class: "pin",
                                add_css_class: "dashed",
                                set_valign: gtk::Align::Center,
                            },
                            gtk::Label { set_label: "Interpolated" },
                        },
                        gtk::Label {
                            set_label: "Drag to move",
                            add_css_class: "dim-label",
                        },
                    },
                },
            },
        }
    }

    fn init(init: Init, root: Self::Root, sender: ComponentSender<Self>) -> ComponentParts<Self> {
        let list = TypedListView::<PhotoItem, gtk::MultiSelection>::new();
        list.selection_model.connect_selection_changed({
            let sender = sender.clone();
            move |_, _, _| sender.input(Input::Selected)
        });
        let model = Geotag {
            folder: init.folder.clone(),
            thumbnails: init.thumbnails,
            session: None,
            list,
            tracks: FactoryVecDeque::builder()
                .launch(adw::ExpanderRow::default())
                .forward(sender.input_sender(), Input::Track),
            map: PhotoMap::new({
                let sender = sender.clone();
                move |event| sender.input(Input::Map(event))
            }),
            zones: time_zones::names("Automatic"),
            offset_rows: Vec::new(),
            zones_group: adw::PreferencesGroup::default(),
            zone_rows: Vec::new(),
            picking: None,
            review: None,
        };
        sender.oneshot_command(async move {
            let loaded = load(init.exiftool, init.folder, init.files, init.paired).await;
            CommandOutput::Loaded(Box::new(loaded))
        });
        let tracks_row = model.tracks.widget();
        let zones_group = &model.zones_group;
        let list = &model.list.view;
        let map = &model.map.widget;
        let widgets = view_output!();
        time_zones::make_searchable(&widgets.zone_row);
        ComponentParts { model, widgets }
    }

    fn update_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        input: Input,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match input {
            Input::ChooseTrack => choose_tracks(root, &sender),
            Input::TracksChosen(paths) => sender.spawn_oneshot_command(move || {
                let read = |path: PathBuf| {
                    let track = read_track(&path);
                    (path, track)
                };
                CommandOutput::Tracks(paths.into_iter().map(read).collect())
            }),
            Input::Track(track_row::Output::Remove(index)) => {
                self.tracks.guard().remove(index.current_index());
                self.tracks_changed();
            }
            Input::Zone(position) => {
                let zone = time_zones::name_at(&self.zones, position)
                    .and_then(|name| TimeZone::get(&name).ok());
                if let Some(session) = &mut self.session
                    // Also sent when the list is set up.
                    && session.chosen_zone != zone
                {
                    session.set_zone(zone);
                    self.show_photos();
                }
            }
            Input::Offset(clock, seconds) => {
                if let Some(session) = &mut self.session {
                    session.set_offset(clock, seconds);
                    self.show_photos();
                }
            }
            Input::FixZone(zone, is_fixed) => {
                if let Some(session) = &mut self.session {
                    session.fix_zone(zone, is_fixed);
                    self.show_photos();
                }
            }
            Input::Selected => {
                self.show_photos();
                self.show_position(widgets);
                if let Some(position) = self.selected_position() {
                    self.map.reveal(position);
                }
            }
            Input::Map(map::Event::Selected(photos)) => {
                self.select(&photos);
            }
            Input::Map(map::Event::Moved(photos, position)) => {
                self.select(&photos);
                self.place(&photos, Some(position), widgets);
            }
            Input::Map(map::Event::Clicked(position)) => self.picked(position, widgets),
            Input::Pick(picking, is_active) => self.pick(is_active.then_some(picking)),
            Input::Typed(text) => match parse_position(&text) {
                Some(position) => {
                    self.place(&self.selected(), Some(position), widgets);
                    self.map.reveal(position);
                }
                None => widgets.position_entry.add_css_class("error"),
            },
            Input::Reset => self.place(&self.selected(), None, widgets),
            Input::Review => self.open_review(&sender, root),
            Input::Write(edits) => {
                self.remember_offsets();
                // Only fails if the window has been closed.
                let _ = sender.output(Output::Write {
                    description: "Geotag".to_owned(),
                    edits,
                });
            }
        }
        self.show_wrong_zones(&sender);
        self.show_track_zone();
        self.update_view(widgets, sender);
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        output: CommandOutput,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        match output {
            CommandOutput::Loaded(loaded) => match *loaded {
                Ok(Loaded { session, tracks }) => {
                    for (index, clock) in session.clocks.iter().enumerate() {
                        let row = offset_row(index, clock, &sender);
                        widgets.clocks_group.add(&row);
                        self.offset_rows.push(row);
                    }
                    self.fill(session);
                    // One that was opened with Picha may be in those folders too.
                    let known: Vec<_> = self.tracks.iter().map(|row| row.path.clone()).collect();
                    let tracks = tracks.into_iter();
                    let zone = self.zone();
                    self.tracks.extend(
                        tracks
                            .filter(|(path, _)| !known.contains(path))
                            .map(|(path, track)| (path, track, zone.clone())),
                    );
                    self.tracks_changed();
                }
                Err(error) => {
                    toast::show_error(error);
                    let _ = sender.output(Output::Close);
                }
            },
            CommandOutput::Tracks(read) => {
                let zone = self.zone();
                for (path, track) in read {
                    let is_known = self.tracks.iter().any(|row| row.path == path);
                    match track {
                        Ok(track) if !is_known => {
                            let row = (path, track, zone.clone());
                            self.tracks.guard().push_back(row);
                        }
                        Ok(_) => {}
                        Err(error) => toast::show_error(error),
                    }
                }
                self.tracks_changed();
            }
        }
        self.show_wrong_zones(&sender);
        self.show_track_zone();
        self.update_view(widgets, sender);
    }
}

impl Geotag {
    fn subtitle(&self) -> String {
        let Some(session) = &self.session else {
            return "Reading photos…".to_owned();
        };
        let is_photo = |photo: &Photo| photo.editable.file.kind != MediaKind::Video;
        let name = if session.photos.iter().all(is_photo) {
            "photo"
        } else {
            "item"
        };
        let photos = match session.photos.len() {
            1 => format!("1 {name}"),
            count => format!("{count} {name}s"),
        };
        match session.span() {
            Some(span) => format!("{photos} · {}", write_span(span, session.first_zone())),
            None => photos,
        }
    }

    fn tracks_hint(&self) -> Option<&'static str> {
        (self.session.is_some() && self.tracks.is_empty()).then_some(
            "None from around the time of these photos. Add a GPX file or a GoPro video, or choose a folder with tracks in the \
             preferences. You can also place photos by hand.",
        )
    }

    /// The name of the only track, or how many there are.
    fn tracks_title(&self) -> String {
        match (self.tracks.get(0), self.tracks.len()) {
            (Some(row), 1) => row.name(),
            (_, count) => format!("{count} tracks"),
        }
    }

    /// The time zone to show the times of tracks in, which is that of the photos.
    fn zone(&self) -> TimeZone {
        self.session
            .as_ref()
            .map_or_else(TimeZone::system, |session| session.first_zone().clone())
    }

    fn show_track_zone(&self) {
        let zone = self.zone();
        if self.tracks.iter().any(|row| row.zone != zone) {
            self.tracks.broadcast(track_row::Input::ShowIn(zone));
        }
    }

    /// The time from the start of the first track to the end of the last one.
    fn tracks_summary(&self) -> String {
        let spans = || self.tracks.iter().filter_map(|row| row.track.span());
        let start = spans().map(|(start, _)| start).min();
        let end = spans().map(|(_, end)| end).max();
        start
            .zip(end)
            .map_or_else(String::new, |span| write_span(span, &self.zone()))
    }

    fn counts(&self) -> String {
        let Some(session) = &self.session else {
            return String::new();
        };
        let counts = session.counts();
        [
            (counts.recorded, "from GPS"),
            (counts.exact, "exact"),
            (counts.interpolated, "interpolated"),
            (counts.placed, "placed"),
            (counts.unmatched, "unmatched"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, name)| format!("{count} {name}"))
        .collect::<Vec<_>>()
        .join(" · ")
    }

    /// How many photos get a location.
    fn located(&self) -> usize {
        self.session.as_ref().map_or(0, |session| {
            let counts = session.counts();
            counts.recorded + counts.exact + counts.interpolated + counts.placed
        })
    }

    /// Shows the photos for the first time.
    fn fill(&mut self, session: Session) {
        let folder: Rc<Path> = self.folder.as_path().into();
        self.list
            .extend_from_iter(session.photos.iter().map(|photo| PhotoItem {
                file: photo.editable.file.clone(),
                folder: Rc::clone(&folder),
                thumbnails: self.thumbnails.clone(),
                time: StringBinding::default(),
                badge: StringBinding::default(),
            }));
        self.session = Some(session);
    }

    fn tracks_changed(&mut self) {
        if let Some(session) = &mut self.session {
            session.set_track(Track::merge(self.tracks.iter().map(|row| &row.track)));
        }
        self.map
            .show_tracks(self.tracks.iter().map(|row| &row.track));
        self.show_photos();
        self.fit();
    }

    /// Shows all photos on the map, or else the tracks.
    fn fit(&self) {
        let photos: Vec<Position> = self
            .session
            .iter()
            .flat_map(|session| &session.photos)
            .filter_map(|photo| photo.placement.position())
            .collect();
        if photos.is_empty() {
            let points = self.tracks.iter().flat_map(|row| row.track.points());
            let places: Vec<_> = points.map(|point| point.location.position).collect();
            self.map.fit(&places);
        } else {
            self.map.fit(&photos);
        }
    }

    /// Updates where the photos are, in the list and on the map.
    fn show_photos(&self) {
        let Some(session) = &self.session else {
            return;
        };
        let selected = self.selected();
        let mut pins = Vec::new();
        for (index, photo) in session.photos.iter().enumerate() {
            let item = u32::try_from(index)
                .ok()
                .and_then(|index| self.list.get(index));
            if let Some(item) = item {
                let item = item.borrow();
                let time = session.corrected_time(photo).map_or_else(
                    || "Not recorded".to_owned(),
                    |time| time.strftime("%-d %b, %H:%M:%S").to_string(),
                );
                item.time.set(time);
                item.badge.set(photo.placement.describe());
            }
            if let Some(position) = photo.placement.position() {
                let is_dashed =
                    matches!(photo.placement, Placement::Matched(found) if !found.is_exact);
                pins.push(Pin {
                    photo: index,
                    position,
                    style: if is_dashed {
                        Style::Dashed
                    } else {
                        Style::Solid
                    },
                    is_selected: selected.binary_search(&index).is_ok(),
                });
            }
        }
        self.map.show_photos(&pins);
    }

    fn show_wrong_zones(&mut self, sender: &ComponentSender<Self>) {
        let session = self.session.as_ref();
        let groups = session.map_or_else(Vec::new, Session::wrong_zones);
        let is_same = groups
            .iter()
            .map(|group| group.zone)
            .eq(self.zone_rows.iter().map(|(zone, _)| *zone));
        if !is_same {
            for (_, row) in self.zone_rows.drain(..) {
                self.zones_group.remove(&row);
            }
            for group in &groups {
                let row = zone_row(group.zone, sender);
                self.zones_group.add(&row);
                self.zone_rows.push((group.zone, row));
            }
        }
        for (group, (_, row)) in groups.iter().zip(&self.zone_rows) {
            let clock = session.and_then(|session| session.clocks.get(group.zone.clock));
            let camera = clock.and_then(|clock| clock.camera.as_deref());
            row.set_title(&write_times(group.first, group.last));
            row.set_subtitle(&format!(
                "{} · {} · {}, but it was {} there",
                camera.unwrap_or("Unknown camera"),
                match group.count {
                    1 => "1 photo".to_owned(),
                    count => format!("{count} photos"),
                },
                utc_offset(group.zone.recorded.seconds()),
                utc_offset(group.zone.expected.seconds()),
            ));
            row.set_active(group.is_fixed);
        }
    }

    /// Whether the time zone matters. It doesn't if every photo records its own, and that looks right.
    fn needs_zone(&self) -> bool {
        let session = self.session.as_ref();
        !self.zone_rows.is_empty() || session.is_some_and(Session::needs_zone)
    }

    /// The positions of the selected photos in the session, in order.
    fn selected(&self) -> Vec<usize> {
        let selection = self.list.selection_model.selection();
        // The number of positions, which always fits as each is a `u32`.
        let count = u32::try_from(selection.size()).unwrap_or(u32::MAX);
        (0..count)
            .filter_map(|index| usize::try_from(selection.nth(index)).ok())
            .collect()
    }

    fn selected_photos(&self) -> impl Iterator<Item = &session::Photo> {
        let photos = self.session.as_ref().map(|session| &session.photos);
        self.selected()
            .into_iter()
            .filter_map(move |index| photos?.get(index))
    }

    fn select(&self, photos: &[usize]) {
        let selection = &self.list.selection_model;
        selection.unselect_all();
        for (nth, photo) in photos.iter().enumerate() {
            let Ok(position) = u32::try_from(*photo) else {
                continue;
            };
            selection.select_item(position, false);
            if nth == 0 {
                self.list
                    .view
                    .scroll_to(position, gtk::ListScrollFlags::NONE, None);
            }
        }
    }

    /// Where the selected photos go, if that is the same place.
    fn selected_position(&self) -> Option<Position> {
        let mut positions = self
            .selected_photos()
            .map(|photo| photo.placement.position());
        let first = positions.next()??;
        positions.all(|other| other == Some(first)).then_some(first)
    }

    fn selected_name(&self) -> String {
        let mut photos = self.selected_photos();
        match (photos.next(), photos.count()) {
            (Some(photo), 0) => {
                let name = photo.editable.file.path.file_name().unwrap_or_default();
                name.to_string_lossy().into_owned()
            }
            (_, others) => format!("{} photos", others + 1),
        }
    }

    fn selected_detail(&self) -> String {
        match self.picking {
            Some(Picking::Place) => return "Click on the map where it was taken.".to_owned(),
            Some(Picking::Offset) => {
                return "Click on the track where the first selected photo was taken.".to_owned();
            }
            None => {}
        }
        let mut photos = self.selected_photos();
        let (Some(photo), None) = (photos.next(), photos.next()) else {
            return "All of them get the place you choose.".to_owned();
        };
        let mut detail = photo.placement.describe();
        if let Some(position) = photo.placement.position() {
            detail = format!("{detail}\n{}", coordinates(position));
        }
        if let Placement::Matched(found) = photo.placement
            && let Some(elevation) = found.location.elevation
        {
            detail = format!("{detail} · {elevation:.0} m");
        }
        detail
    }

    fn is_any_placed(&self) -> bool {
        self.selected_photos()
            .any(|photo| matches!(photo.placement, Placement::Placed(_)))
    }

    fn can_find_offset(&self) -> bool {
        let first = self.selected_photos().next();
        !self.tracks.is_empty() && first.is_some_and(|photo| photo.editable.taken().time.is_some())
    }

    /// Fills in the coordinates of the selected photos.
    fn show_position(&self, widgets: &GeotagWidgets) {
        let text = self
            .selected_position()
            .map_or_else(String::new, |position| {
                format!("{:.6}, {:.6}", position.latitude, position.longitude)
            });
        widgets.position_entry.set_text(&text);
    }

    fn pick(&mut self, picking: Option<Picking>) {
        self.picking = picking;
        self.map.set_picking(picking.is_some());
    }

    fn place(&mut self, photos: &[usize], position: Option<Position>, widgets: &GeotagWidgets) {
        if let Some(session) = &mut self.session {
            session.place(photos, position);
        }
        self.show_photos();
        self.show_position(widgets);
    }

    /// Deals with a click on the map that was asked for.
    fn picked(&mut self, position: Position, widgets: &GeotagWidgets) {
        let selected = self.selected();
        let picking = self.picking;
        self.pick(None);
        match (picking, selected.first(), &mut self.session) {
            (Some(Picking::Place), Some(_), _) => self.place(&selected, Some(position), widgets),
            (Some(Picking::Offset), Some(photo), Some(session)) => {
                match session.find_offset(*photo, position) {
                    Some(clock) => {
                        self.show_offset(clock);
                        self.show_photos();
                        self.show_position(widgets);
                    }
                    None => toast::show("No track passes there"),
                }
            }
            _ => {}
        }
    }

    /// Shows the offset of a clock in its row.
    fn show_offset(&self, clock: usize) {
        let clocks = self.session.as_ref().map(|session| &session.clocks);
        if let (Some(row), Some(clock)) = (
            self.offset_rows.get(clock),
            clocks.and_then(|clocks| clocks.get(clock)),
        ) {
            row.set_value(to_value(clock.offset));
        }
    }

    fn open_review(&mut self, sender: &ComponentSender<Self>, root: &adw::ToolbarView) {
        let Some(session) = &self.session else {
            return;
        };
        let (edits, paired) = session.edits();
        let review = ReviewChanges::builder()
            .launch(review_changes::Init {
                title: "Geotag".to_owned(),
                edits,
                paired,
                folder: self.folder.clone(),
                thumbnails: self.thumbnails.clone(),
            })
            .forward(
                sender.input_sender(),
                |review_changes::Output::Write(edits)| Input::Write(edits),
            );
        review.widget().present(Some(root));
        self.review = Some(review);
    }

    /// Saves the offsets that were found, to suggest them next time.
    fn remember_offsets(&self) {
        let offsets: Vec<_> = self
            .session
            .iter()
            .flat_map(Session::learned_offsets)
            .collect();
        if offsets.is_empty() {
            return;
        }
        let save = || {
            let path = config::default_path()?;
            let mut config = Config::load(&path)?;
            for (camera, seconds) in &offsets {
                config.set_clock_offset(camera, *seconds);
            }
            config.save(&path)
        };
        if let Err(error) = save() {
            toast::show_error(error);
        }
    }
}

/// A row to correct the time zone of a group of photos.
fn zone_row(zone: WrongZone, sender: &ComponentSender<Geotag>) -> adw::SwitchRow {
    // A row with a switch.
    let row = adw::SwitchRow::new();
    row.set_use_markup(false);
    row.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
    let sender = sender.clone();
    row.connect_active_notify(move |row| {
        sender.input(Input::FixZone(zone, row.is_active()));
    });
    row
}

/// A row to change the offset of a clock.
fn offset_row(index: usize, clock: &Clock, sender: &ComponentSender<Geotag>) -> adw::SpinRow {
    // A row with a number, and buttons to change it.
    let row = adw::SpinRow::with_range(-MAX_OFFSET, MAX_OFFSET, 1.0);
    row.set_title("Correct Time by Seconds");
    row.set_use_markup(false);
    let camera = clock.camera.as_deref().unwrap_or("Unknown camera");
    row.set_subtitle(&if clock.is_corrected {
        format!("{camera}, already corrected")
    } else {
        camera.to_owned()
    });
    row.set_tooltip_text(Some(
        "For a clock that was ahead or behind. Added to the photos' times, so use minus if it was ahead.",
    ));
    row.set_value(to_value(clock.offset));
    let sender = sender.clone();
    row.connect_value_notify(move |row| {
        sender.input(Input::Offset(index, to_seconds(row.value())));
    });
    row
}

#[expect(
    clippy::cast_precision_loss,
    reason = "far below the limit, as it is at most a few thousand years"
)]
fn to_value(seconds: i64) -> f64 {
    seconds as f64
}

#[expect(clippy::cast_possible_truncation, reason = "the row has limits")]
fn to_seconds(value: f64) -> i64 {
    value.round() as i64
}

/// Asks for GPX files.
fn choose_tracks(root: &adw::ToolbarView, sender: &ComponentSender<Geotag>) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("GPX Files and GoPro Videos"));
    // Whether capitals are used doesn't matter.
    filter.add_suffix("gpx");
    filter.add_suffix("mp4");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder()
        .title("Add Tracks")
        .filters(&filters)
        .initial_folder(&start_folder(None))
        .build();
    let window = root.root().and_downcast::<gtk::Window>();
    let sender = sender.clone();
    dialog.open_multiple(window.as_ref(), gio::Cancellable::NONE, move |chosen| {
        // An error if it was cancelled.
        let Ok(files) = chosen else {
            return;
        };
        let paths = files
            .iter::<gio::File>()
            .filter_map(|file| file.ok()?.path())
            .collect();
        sender.input(Input::TracksChosen(paths));
    });
}

/// Reads the photos, and finds the tracks from around the time they were taken.
async fn load(
    exiftool: Exiftool,
    folder: PathBuf,
    files: Vec<MediaFile>,
    paired: Vec<MediaFile>,
) -> Result<Loaded, LoadError> {
    let files = edit::read(&exiftool, &files).await?;
    let paired = edit::read(&exiftool, &paired).await?;
    let mut frames = HashMap::new();
    for file in files.iter().filter(|file| still::is_still(&file.file.path)) {
        let path = &file.file.path;
        if let Some(location) = still::find_location(&exiftool, path).await {
            frames.insert(path.clone(), OwnGps::Frame(location));
        }
    }
    let finish = move || {
        let config = Config::load(&config::default_path()?)?;
        let database = Database::open_default()?;
        let files = files
            .into_iter()
            .map(|editable| {
                let path = &editable.file.path;
                let gps = match editable.file.kind {
                    MediaKind::Video => filmed(path).map(OwnGps::Video),
                    _ => frames.get(path).copied(),
                };
                Ok(Read {
                    is_corrected: editable.is_time_corrected(&database, &folder)?,
                    editable,
                    gps,
                })
            })
            .collect::<Result<_, DatabaseError>>()?;
        let session = Session::new(files, paired, &config);
        let tracks = session.span().map_or_else(
            || Ok(Vec::new()),
            |span| tracks_around(&config, &folder, span),
        )?;
        Ok(Loaded { session, tracks })
    };
    relm4::spawn_blocking(finish)
        .await
        .unwrap_or(Err(LoadError::Stopped))
}

/// When and where a video started, by its GPS.
fn filmed(video: &Path) -> Option<Filmed> {
    match Gps::read(video) {
        Ok(gps) => gps?.start(),
        Err(error) => {
            warn!(
                "could not read the GPS of {}: {:#}",
                video.display(),
                anyhow::Error::from(error)
            );
            None
        }
    }
}

/// Why a file can't be used as a track.
#[derive(Debug, thiserror::Error)]
pub enum TrackError {
    #[error(transparent)]
    Gpx(#[from] GpxError),
    #[error("could not read {}", path.display())]
    Video { path: PathBuf, source: Mp4Error },
    #[error("{} has no GPS track", path.display())]
    NoGps { path: PathBuf },
}

/// Reads a GPX file, or the GPS of a video.
fn read_track(path: &Path) -> Result<Track, TrackError> {
    if MediaKind::from_path(path) != Some(MediaKind::Video) {
        return Ok(gpx::read(path)?);
    }
    let path = path.to_owned();
    match Gps::read(&path) {
        Ok(Some(gps)) => Ok(gps.track()),
        Ok(None) => Err(TrackError::NoGps { path }),
        Err(source) => Err(TrackError::Video { path, source }),
    }
}

/// Reads the tracks that have points from around this time, from the folders in the settings and from the videos in the
/// import folder.
fn tracks_around(
    config: &Config,
    import_folder: &Path,
    (start, end): (Timestamp, Timestamp),
) -> Result<Vec<(PathBuf, Track)>, ConfigError> {
    let start = start.checked_sub(TRACK_MARGIN).unwrap_or(Timestamp::MIN);
    let end = end.checked_add(TRACK_MARGIN).unwrap_or(Timestamp::MAX);
    // A file can't have points from after it was written.
    let may_reach = |path: &PathBuf| {
        let modified = path.metadata().and_then(|metadata| metadata.modified());
        let modified = modified
            .ok()
            .and_then(|time| Timestamp::try_from(time).ok());
        modified.is_none_or(|modified| modified >= start)
    };
    // A camera gives a video its local time, which can be most of a day from the right one.
    let days = SignedDuration::from_hours(24)..;
    let is_near = |video: &MediaFile| {
        Timestamp::try_from(video.modified).is_ok_and(|modified| {
            !days.contains(&start.duration_since(modified))
                && !days.contains(&modified.duration_since(end))
        })
    };
    let read = |path: PathBuf| match read_track(&path) {
        Ok(track) => Some((path, track)),
        // As with most videos that aren't from a GoPro.
        Err(TrackError::NoGps { .. }) => None,
        Err(error) => {
            warn!("skipped a track: {:#}", anyhow::Error::from(error));
            None
        }
    };
    let overlaps = |(_, track): &(PathBuf, Track)| {
        let span = track.span();
        span.is_some_and(|(first, last)| first <= end && last >= start)
    };
    let videos = library::list(import_folder)
        .into_iter()
        .filter(|file| file.kind == MediaKind::Video && is_near(file))
        .map(|video| video.path);
    let files = gpx::find(&config.track_folders()?).into_iter();
    Ok(files
        .filter(may_reach)
        .chain(videos)
        .filter_map(read)
        .filter(overlaps)
        .collect())
}

#[cfg(test)]
mod tests {
    use std::{fs, process::Command, time::Instant};

    use adw::glib;

    use super::*;

    fn write_photo(path: &Path, time: &str) {
        image::RgbImage::new(8, 8).save(path).unwrap();
        let written = Command::new("exiftool")
            .args(["-q", "-overwrite_original", "-Model=X100"])
            .arg(format!("-DateTimeOriginal=2026:10:11 {time}"))
            .arg("-OffsetTimeOriginal=+03:00")
            .arg(path)
            .status()
            .unwrap();
        assert!(written.success());
    }

    /// Makes the page without opening it.
    #[test]
    #[ignore = "needs a desktop, and reads the settings and the database"]
    #[expect(
        clippy::too_many_lines,
        reason = "each step goes on from the one before"
    )]
    fn places_photos_from_a_track_and_by_hand() {
        adw::init().unwrap();
        let folder = tempfile::tempdir().unwrap();
        write_photo(&folder.path().join("a.jpg"), "09:00:37");
        write_photo(&folder.path().join("b.jpg"), "09:30:00");
        let tracks = tempfile::tempdir().unwrap();
        let track = tracks.path().join("walk.gpx");
        let points = r#"<trkpt lat="1" lon="36"><time>2026-10-11T06:00:00Z</time></trkpt>
            <trkpt lat="1.01" lon="36"><time>2026-10-11T06:01:40Z</time></trkpt>"#;
        let text = format!(
            r#"<gpx version="1.1" creator="me" xmlns="http://www.topografix.com/GPX/1/1"><trk><trkseg>{points}</trkseg></trk></gpx>"#
        );
        fs::write(&track, text).unwrap();

        let (exiftool, serve) = Exiftool::new();
        relm4::spawn(serve);
        let page = Geotag::builder()
            .launch(Init {
                folder: folder.path().to_owned(),
                exiftool,
                thumbnails: Thumbnails::new(),
                files: picha_core::library::list(folder.path()),
                paired: Vec::new(),
            })
            .detach();
        // The map gets the rest of the width.
        let side = &page.state().get().widgets.side.clone();
        assert!(!side.compute_expand(gtk::Orientation::Horizontal));
        assert!(side.measure(gtk::Orientation::Horizontal, -1).1 <= 380);
        // Lets the messages through until this holds.
        let wait_for = |what: &str, holds: &dyn Fn(&Geotag, &GeotagWidgets) -> bool| {
            let start = Instant::now();
            loop {
                glib::MainContext::default().iteration(false);
                let parts = page.state().get();
                if holds(&parts.model, &parts.widgets) {
                    return;
                }
                assert!(
                    start.elapsed().as_secs() < 10,
                    "{what}: {}",
                    parts.model.counts()
                );
            }
        };

        wait_for("reads the photos", &|model, _| {
            model.counts() == "2 unmatched"
        });
        page.emit(Input::TracksChosen(vec![track]));
        wait_for("matches the first", &|model, _| {
            model.counts() == "1 interpolated · 1 unmatched"
                && model.tracks_title() == "walk.gpx"
                && model.tracks_summary() == "11 Oct, 09:00 – 09:01"
        });
        let row = page.model().offset_rows[0].clone();
        row.set_value(-37.0);
        wait_for("follows the offset", &|model, _| {
            let item = model.list.get(0).unwrap();
            let item = item.borrow();
            item.badge.get() == "Exact · 0 s" && item.time.get() == "11 Oct, 09:00:00"
        });

        page.model().select(&[1]);
        page.emit(Input::Typed("somewhere".to_owned()));
        wait_for("refuses other text", &|_, widgets| {
            widgets.position_entry.has_css_class("error")
        });
        page.emit(Input::Typed("1.2921 S, 36.8219 E".to_owned()));
        wait_for("places the second", &|model, widgets| {
            model.counts() == "1 exact · 1 placed"
                && widgets.position_entry.text() == "-1.292100, 36.821900"
                && !widgets.position_entry.has_css_class("error")
        });
        page.emit(Input::Reset);
        wait_for("forgets that", &|model, _| {
            model.counts() == "1 exact · 1 unmatched" && model.located() == 1
        });

        // The photos say +03:00.
        let at = |name| time_zones::position(&page.model().zones, Some(name));
        let dubai = at("Asia/Dubai");
        page.emit(Input::Zone(dubai));
        wait_for("warns about the time zone", &|model, widgets| {
            let subtitle = model.zone_rows.first().and_then(|(_, row)| row.subtitle());
            subtitle.is_some_and(|text| text.contains("UTC+03:00, but it was UTC+04:00"))
                && model.zones_group.is_visible()
                && widgets.zone_row.is_visible()
                && model.tracks_summary() == "11 Oct, 10:00 – 10:01"
                && model
                    .tracks
                    .get(0)
                    .unwrap()
                    .summary()
                    .ends_with("10:00 – 10:01")
        });
        let zone_row = page.model().zone_rows[0].1.clone();
        zone_row.set_active(true);
        wait_for("fixes it", &|model, _| model.counts() == "2 unmatched");
        zone_row.set_active(false);
        page.emit(Input::Zone(0));
        wait_for("stops warning", &|model, _| {
            !model.zones_group.is_visible() && model.counts() == "1 exact · 1 unmatched"
        });

        page.model().select(&[0]);
        page.emit(Input::Pick(Picking::Offset, true));
        let halfway = Position {
            latitude: 1.005,
            longitude: 36.0,
        };
        page.emit(Input::Map(map::Event::Clicked(halfway)));
        wait_for("finds the offset", &|model, _| {
            to_seconds(row.value()) == 13 && model.picking.is_none()
        });
    }
}
