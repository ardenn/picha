//! The dialog to correct when photos were taken.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
};

use adw::{glib, prelude::*};
use jiff::{
    SignedDuration,
    civil::DateTime,
    tz::{Offset, TimeZone},
};
use picha_core::{
    config::{self, Config, ConfigError},
    edit::{self, Change, EditError, Editable, PlannedEdit, Taken},
    exiftool::Exiftool,
    media::MediaKind,
    scan::MediaFile,
};
use relm4::{
    Component, ComponentController, ComponentParts, ComponentSender, Controller, RelmWidgetExt,
    adw, gtk,
};

use crate::{
    details::{self, utc_offset},
    review_changes::{self, ReviewChanges},
    thumbnails::Thumbnails,
    toast,
};

/// How a time is typed.
const TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
/// The longest side of the picture of the chosen photo, in pixels. Enough to read a clock in it.
const PREVIEW_SIDE: u32 = 900;
/// The longest shift, a hundred years, which covers a clock that was never set.
const MAX_HOURS: i32 = 876_000;
/// The offsets from UTC that are in use somewhere, in minutes.
const OFFSETS: [i32; 38] = [
    -720, -660, -600, -570, -540, -480, -420, -360, -300, -240, -210, -180, -150, -120, -60, 0, 60,
    120, 180, 210, 240, 270, 300, 330, 345, 360, 390, 420, 480, 525, 540, 570, 600, 630, 660, 720,
    765, 780,
];

pub struct ShiftTime {
    /// The import folder.
    folder: PathBuf,
    /// What the review needs to show thumbnails.
    thumbnails: Thumbnails,
    /// `None` until they have been read. In the order in which they were taken.
    files: Option<Vec<Editable>>,
    /// The other halves of pairs of a raw photo and a JPEG, which weren't selected themselves.
    paired: Vec<Editable>,
    count: usize,
    mode: Mode,
    /// Hours, minutes and seconds. Each can be negative.
    shift: [i32; 3],
    /// The photo to type the correct time for, as a position in `files`.
    photo: usize,
    preview: Option<adw::gdk::Texture>,
    /// Its correct time, as typed. Follows `shift`, and the other way round.
    time: String,
    /// Set while the shift and the time are made to follow each other, as that isn't the user changing them.
    is_following: Rc<Cell<bool>>,
    /// A position in `OFFSETS`.
    offset: usize,
    /// Whether to suggest the same shift next time.
    remembers: bool,
    /// The names of `files`.
    names: gtk::StringList,
    /// The dialog that was opened last. It stops working if this is dropped.
    review: Option<Controller<ReviewChanges>>,
}

pub struct Init {
    /// The import folder.
    pub folder: PathBuf,
    pub exiftool: Exiftool,
    pub thumbnails: Thumbnails,
    pub files: Vec<MediaFile>,
    pub paired: Vec<MediaFile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Shift,
    TimeZone,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Shift => "shift",
            Self::TimeZone => "time-zone",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Self::Shift, Self::TimeZone]
            .into_iter()
            .find(|mode| mode.name() == name)
    }
}

#[derive(Debug)]
pub enum Input {
    Mode(Mode),
    /// The hours, minutes or seconds were changed.
    Shift(usize, i32),
    /// Another photo was chosen to type the correct time for.
    Photo(usize),
    Preview(usize, adw::gdk::Texture),
    /// The correct time was typed.
    Time(String),
    Offset(usize),
    Remember(bool),
    Review,
    Write(Vec<PlannedEdit>),
    Cancel,
}

#[derive(Debug)]
pub enum Output {
    /// Make these changes, which have been reviewed.
    Write {
        description: String,
        edits: Vec<PlannedEdit>,
    },
}

#[derive(Debug)]
pub enum CommandOutput {
    Read(Result<(Vec<Editable>, Vec<Editable>), EditError>),
}

#[relm4::component(pub)]
impl Component for ShiftTime {
    type Init = Init;
    type Input = Input;
    type Output = Output;
    type CommandOutput = CommandOutput;

    view! {
        // Shown inside the window, over the rest of it.
        adw::Dialog {
            set_title: "Shift Time",
            set_content_width: 480,
            set_content_height: 720,

            #[wrap(Some)]
            set_child = &adw::ToolbarView {
                add_top_bar = &adw::HeaderBar {
                    // The buttons at either end take their place.
                    set_show_start_title_buttons: false,
                    set_show_end_title_buttons: false,

                    #[wrap(Some)]
                    set_title_widget = &adw::WindowTitle {
                        set_title: "Shift Time",
                        #[watch]
                        set_subtitle: &model.subtitle(),
                    },
                    pack_start = &gtk::Button {
                        set_label: "Cancel",
                        connect_clicked => Input::Cancel,
                    },
                    pack_end = &gtk::Button {
                        set_label: "Review…",
                        add_css_class: "suggested-action",
                        #[watch]
                        set_sensitive: model.can_review(),
                        connect_clicked => Input::Review,
                    },
                },

                add_top_bar = &adw::ToggleGroup {
                    set_margin_top: 6,
                    set_margin_start: 20,
                    set_margin_end: 20,
                    set_margin_bottom: 6,
                    // Makes the buttons equally wide.
                    set_homogeneous: true,
                    add = adw::Toggle {
                        set_name: Some(Mode::Shift.name()),
                        set_label: Some("Shift Time"),
                    },
                    add = adw::Toggle {
                        set_name: Some(Mode::TimeZone.name()),
                        set_label: Some("Time Zone"),
                    },
                    set_active_name: Some(model.mode.name()),
                    connect_active_name_notify[sender] => move |group| {
                        if let Some(mode) = group.active_name().and_then(|name| Mode::from_name(&name)) {
                            sender.input(Input::Mode(mode));
                        }
                    },
                },

                // A scrolling page of `PreferencesGroup`s.
                adw::PreferencesPage {
                    // A titled list of rows, drawn as one rounded box.
                    add = &adw::PreferencesGroup {
                        set_title: "Shift",
                        set_description: Some(
                            "For when the camera's clock was wrong. All selected files move by this much. Use minus if \
                             the clock was fast."
                        ),
                        #[watch]
                        set_visible: model.mode == Mode::Shift,

                        // A row with a number, and buttons to change it.
                        #[name = "hours"]
                        adw::SpinRow::with_range(-f64::from(MAX_HOURS), f64::from(MAX_HOURS), 1.0) {
                            set_title: "Hours",
                            // Otherwise it starts at the lowest value.
                            set_value: 0.0,
                            connect_value_notify[sender, is_following = model.is_following.clone()] => move |row| {
                                if !is_following.get() {
                                    sender.input(Input::Shift(0, whole(row.value())));
                                }
                            },
                        },
                        #[name = "minutes"]
                        adw::SpinRow::with_range(-59.0, 59.0, 1.0) {
                            set_title: "Minutes",
                            // Otherwise it starts at the lowest value.
                            set_value: 0.0,
                            connect_value_notify[sender, is_following = model.is_following.clone()] => move |row| {
                                if !is_following.get() {
                                    sender.input(Input::Shift(1, whole(row.value())));
                                }
                            },
                        },
                        #[name = "seconds"]
                        adw::SpinRow::with_range(-59.0, 59.0, 1.0) {
                            set_title: "Seconds",
                            // Otherwise it starts at the lowest value.
                            set_value: 0.0,
                            connect_value_notify[sender, is_following = model.is_following.clone()] => move |row| {
                                if !is_following.get() {
                                    sender.input(Input::Shift(2, whole(row.value())));
                                }
                            },
                        },
                    },

                    add = &adw::PreferencesGroup {
                        set_title: "Or Type the Correct Time",
                        #[watch]
                        set_description: Some(if model.count > 1 {
                            "If you know when one of them was really taken, choose it and type that time. The shift above \
                             follows."
                        } else {
                            "If you know when it was really taken, type that time. The shift above follows."
                        }),
                        #[watch]
                        set_visible: model.mode == Mode::Shift && model.end(End::First).is_some(),

                        gtk::Picture {
                            set_height_request: 180,
                            set_margin_bottom: 12,
                            set_content_fit: gtk::ContentFit::Contain,
                            set_visible: model.count > 1,
                            #[watch]
                            set_paintable: model.preview.as_ref(),
                        },
                        // A row that opens a list to choose from.
                        adw::ComboRow {
                            set_title: "File",
                            set_visible: model.count > 1,
                            set_model: Some(&model.names),
                            connect_selected_notify[sender] => move |row| {
                                if let Ok(index) = usize::try_from(row.selected()) {
                                    sender.input(Input::Photo(index));
                                }
                            },
                        },
                        // A list row that is a text field, with its title as the label.
                        #[name = "time_entry"]
                        adw::EntryRow {
                            set_title: "Correct Time (YYYY-MM-DD HH:MM:SS)",
                            // One that doesn't say when it was taken can't be compared with the correct time.
                            #[watch]
                            set_sensitive: model.photo_time().is_some(),
                            #[watch]
                            set_class_active: ("error", model.is_time_wrong()),
                            connect_changed[sender, is_following = model.is_following.clone()] => move |row| {
                                if !is_following.get() {
                                    sender.input(Input::Time(row.text().into()));
                                }
                            },
                        },
                    },

                    add = &adw::PreferencesGroup {
                        set_title: "Time Zone",
                        set_description: Some(
                            "For when the time is right, but its time zone is missing or wrong. Only the zone is recorded, and the \
                             time stays the same."
                        ),
                        #[watch]
                        set_visible: model.mode == Mode::TimeZone,

                        adw::ComboRow {
                            set_title: "Offset",
                            set_model: Some(&offset_names()),
                            #[watch]
                            #[block_signal(offset_chosen)]
                            set_selected: u32::try_from(model.offset).unwrap_or_default(),
                            connect_selected_notify[sender] => move |row| {
                                if let Ok(index) = usize::try_from(row.selected()) {
                                    sender.input(Input::Offset(index));
                                }
                            } @offset_chosen,
                        },
                    },

                    add = &adw::PreferencesGroup {
                        set_title: "Preview",
                        #[watch]
                        set_visible: model.files.is_some(),

                        // A list row with a title and subtitle, and room for widgets at either end.
                        adw::ActionRow {
                            // Otherwise an `&` in a name would be read as markup.
                            set_use_markup: false,
                            #[watch]
                            set_title: model.end_title(End::First),
                            #[watch]
                            set_subtitle: &model.end_name(End::First),
                            add_suffix = &gtk::Label {
                                set_justify: gtk::Justification::Right,
                                add_css_class: "numeric",
                                #[watch]
                                set_label: &model.end_change(End::First),
                            },
                        },
                        adw::ActionRow {
                            set_use_markup: false,
                            #[watch]
                            set_title: model.end_title(End::Last),
                            #[watch]
                            set_visible: model.count > 1,
                            #[watch]
                            set_subtitle: &model.end_name(End::Last),
                            add_suffix = &gtk::Label {
                                set_justify: gtk::Justification::Right,
                                add_css_class: "numeric",
                                #[watch]
                                set_label: &model.end_change(End::Last),
                            },
                        },
                    },

                    add = &adw::PreferencesGroup {
                        #[watch]
                        set_visible: model.mode != Mode::TimeZone && model.camera().is_some(),

                        // A row with a switch.
                        adw::SwitchRow {
                            set_title: "Remember for This Camera",
                            set_subtitle: "Suggest this shift next time",
                            connect_active_notify[sender] => move |row| {
                                sender.input(Input::Remember(row.is_active()));
                            },
                        },
                    },

                    add = &adw::PreferencesGroup {
                        gtk::Label {
                            set_xalign: 0.0,
                            set_wrap: true,
                            add_css_class: "caption",
                            add_css_class: "dim-label",
                            set_label: "Nothing is written before you have reviewed the changes.",
                        },
                    },
                },
            },
        }
    }

    fn init(init: Init, root: Self::Root, sender: ComponentSender<Self>) -> ComponentParts<Self> {
        let model = ShiftTime {
            folder: init.folder,
            thumbnails: init.thumbnails,
            files: None,
            paired: Vec::new(),
            count: init.files.len(),
            mode: Mode::Shift,
            shift: [0; 3],
            photo: 0,
            preview: None,
            time: String::new(),
            is_following: Rc::default(),
            offset: offset_index(Offset::UTC),
            remembers: false,
            names: gtk::StringList::default(),
            review: None,
        };
        sender.oneshot_command(async move {
            let read = async {
                Ok((
                    edit::read(&init.exiftool, &init.files).await?,
                    edit::read(&init.exiftool, &init.paired).await?,
                ))
            };
            CommandOutput::Read(read.await)
        });
        let widgets = view_output!();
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
            Input::Mode(mode) => self.mode = mode,
            Input::Shift(unit, value) => {
                self.shift[unit] = value;
                self.show_time(widgets);
            }
            Input::Photo(index) => {
                // Also sent when the list is filled.
                if self.photo != index {
                    self.photo = index;
                    self.preview = None;
                    self.show_time(widgets);
                    self.load_preview(&sender);
                }
            }
            // Another one can have been chosen in the meantime.
            Input::Preview(index, preview) if index == self.photo => self.preview = Some(preview),
            Input::Preview(..) => {}
            Input::Time(text) => {
                self.time = text;
                if let Some(shift) = self.typed_shift() {
                    self.show_shift(shift, widgets);
                }
            }
            Input::Offset(index) => self.offset = index,
            Input::Remember(remembers) => self.remembers = remembers,
            Input::Review => self.open_review(&sender, root),
            Input::Cancel => _ = root.close(),
            Input::Write(edits) => {
                if let Some(change) = self.change() {
                    self.remember(change);
                    // Only fails if the window has been closed.
                    let _ = sender.output(Output::Write {
                        description: describe(change),
                        edits,
                    });
                }
                root.close();
            }
        }
        self.update_view(widgets, sender);
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        CommandOutput::Read(result): CommandOutput,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        match result {
            Ok((mut files, paired)) => {
                // Those without a time come last.
                files.sort_by_key(|file| {
                    let time = file.taken().time;
                    (time.is_none(), time)
                });
                self.offset = offset_index(suggested_offset(&files));
                for file in &files {
                    self.names.append(&name(&file.file.path));
                }
                self.files = Some(files);
                self.paired = paired;
                self.suggest_shift(widgets);
                self.show_time(widgets);
                if self.count > 1 {
                    self.load_preview(&sender);
                }
            }
            Err(error) => {
                toast::show_error(error);
                root.close();
            }
        }
        self.update_view(widgets, sender);
    }
}

#[derive(Clone, Copy)]
enum End {
    First,
    Last,
}

impl ShiftTime {
    fn subtitle(&self) -> String {
        let files = details::items(self.count);
        match self.camera() {
            Some(camera) => format!("{files} · {camera}"),
            None => files,
        }
    }

    /// The camera, if all files are from the same one.
    fn camera(&self) -> Option<&str> {
        shared(self.files.iter().flatten().map(Editable::camera)).flatten()
    }

    /// Starts with the shift that was saved for the camera, if any.
    fn suggest_shift(&mut self, widgets: &ShiftTimeWidgets) {
        let config = config::default_path().and_then(|path| Config::load(&path));
        // A problem with the settings is reported when the window opens.
        let (Ok(config), Some(camera)) = (config, self.camera()) else {
            return;
        };
        let saved = config.clock_offset(camera).map(i32::try_from);
        // Nothing that was typed in the meantime is replaced.
        if let Some(Ok(seconds)) = saved
            && self.shift == [0; 3]
        {
            self.show_shift(parts(seconds), widgets);
        }
    }

    fn remember(&self, change: Change) {
        if let (true, Change::ShiftTime(shift), Some(camera)) =
            (self.remembers, change, self.camera())
            && let Err(error) = save_shift(camera, shift.as_secs())
        {
            toast::show_error(error);
        }
    }

    /// The change that is set up now, or `None` if that isn't clear.
    fn change(&self) -> Option<Change> {
        match self.mode {
            // It isn't clear which of the two is meant.
            Mode::Shift if self.is_time_wrong() => None,
            Mode::Shift => Some(Change::ShiftTime(duration(self.shift))),
            Mode::TimeZone => Some(Change::SetTimeZone(offset_at(self.offset)?)),
        }
    }

    fn can_review(&self) -> bool {
        let Some(change) = self.change() else {
            return false;
        };
        change != Change::ShiftTime(SignedDuration::ZERO)
            && self
                .files
                .iter()
                .flatten()
                .any(|file| !file.plan(change).tags.is_empty())
    }

    /// When the chosen photo was taken, by its camera.
    fn photo_time(&self) -> Option<DateTime> {
        self.files.as_ref()?.get(self.photo)?.taken().time
    }

    /// The shift that gives the chosen photo the time that was typed. `None` if that isn't a time, or is too far off.
    fn typed_shift(&self) -> Option<[i32; 3]> {
        let shift = shift_to(self.photo_time()?, parse_time(&self.time)?);
        let shift = parts(i32::try_from(shift.as_secs()).ok()?);
        (shift[0].abs() <= MAX_HOURS).then_some(shift)
    }

    fn is_time_wrong(&self) -> bool {
        self.photo_time().is_some() && self.typed_shift().is_none()
    }

    /// Changes the shift, and shows it.
    fn show_shift(&mut self, shift: [i32; 3], widgets: &ShiftTimeWidgets) {
        self.shift = shift;
        self.is_following.set(true);
        for (row, value) in [&widgets.hours, &widgets.minutes, &widgets.seconds]
            .into_iter()
            .zip(shift)
        {
            row.set_value(f64::from(value));
        }
        self.is_following.set(false);
    }

    /// Shows the time that the chosen photo gets with this shift.
    fn show_time(&mut self, widgets: &ShiftTimeWidgets) {
        let time = self
            .photo_time()
            .and_then(|time| time.checked_add(duration(self.shift)).ok());
        self.time = time.map_or_else(String::new, |time| time.strftime(TIME_FORMAT).to_string());
        self.is_following.set(true);
        widgets.time_entry.set_text(&self.time);
        self.is_following.set(false);
    }

    fn load_preview(&self, sender: &ComponentSender<Self>) {
        let index = self.photo;
        let Some(file) = self.files.as_ref().and_then(|files| files.get(index)) else {
            return;
        };
        let path = file.file.path.clone();
        let sender = sender.clone();
        glib::spawn_future_local(async move {
            let preview =
                adw::gio::spawn_blocking(move || details::load_preview(&path, PREVIEW_SIDE));
            // The outer result is an error if the thread panicked.
            if let Ok(Some(preview)) = preview.await {
                sender.input(Input::Preview(index, preview));
            }
        });
    }

    fn end(&self, end: End) -> Option<&Editable> {
        let mut files = self
            .files
            .iter()
            .flatten()
            .filter(|file| file.taken().time.is_some());
        match end {
            End::First => files.next(),
            End::Last => files.next_back(),
        }
    }

    fn end_title(&self, end: End) -> &'static str {
        let is_video = |file: &Editable| file.file.kind == MediaKind::Video;
        match (end, self.end(end).is_some_and(is_video)) {
            (_, false) if self.count == 1 => "Photo",
            (_, true) if self.count == 1 => "Video",
            (End::First, false) => "First Photo",
            (End::First, true) => "First Video",
            (End::Last, false) => "Last Photo",
            (End::Last, true) => "Last Video",
        }
    }

    fn end_name(&self, end: End) -> String {
        self.end(end).map_or_else(
            || "No file says when it was taken".to_owned(),
            |file| name(&file.file.path),
        )
    }

    /// The time before the change, and below it the one after.
    fn end_change(&self, end: End) -> String {
        let Some(file) = self.end(end) else {
            return String::new();
        };
        let before = file.taken();
        let after = self
            .change()
            .map_or(before, |change| file.plan(change).after);
        format!("{}\n→ {}", write_taken(before), write_taken(after))
    }

    fn open_review(&mut self, sender: &ComponentSender<Self>, root: &adw::Dialog) {
        let (Some(change), Some(files)) = (self.change(), &self.files) else {
            return;
        };
        let plan = |files: &[Editable]| files.iter().map(|file| file.plan(change)).collect();
        let review = ReviewChanges::builder()
            .launch(review_changes::Init {
                title: describe(change),
                edits: plan(files),
                paired: plan(&self.paired),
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
}

/// Reads the settings again first, so that nothing changed since is lost.
fn save_shift(camera: &str, seconds: i64) -> Result<(), ConfigError> {
    let path = config::default_path()?;
    let mut config = Config::load(&path)?;
    config.set_clock_offset(camera, seconds);
    config.save(&path)
}

/// Says what a change does, as in "Shift Time, −1 h 37 s".
pub fn describe(change: Change) -> String {
    match change {
        Change::ShiftTime(shift) => format!("Shift Time, {}", write_shift(shift)),
        Change::SetTimeZone(offset) => format!("Set Time Zone, {}", utc_offset(offset.seconds())),
        Change::SetLocation { shift, .. } if shift.is_zero() => "Geotag".to_owned(),
        Change::SetLocation { shift, .. } => format!("Geotag, {}", write_shift(shift)),
    }
}

fn write_shift(shift: SignedDuration) -> String {
    let sign = if shift.is_negative() { '−' } else { '+' };
    let seconds = shift.unsigned_abs().as_secs();
    let parts = [
        (seconds / 86_400, "d"),
        (seconds / 3600 % 24, "h"),
        (seconds / 60 % 60, "min"),
        (seconds % 60, "s"),
    ];
    let parts: Vec<_> = parts
        .iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, unit)| format!("{count} {unit}"))
        .collect();
    if parts.is_empty() {
        return "0 s".to_owned();
    }
    format!("{sign}{}", parts.join(" "))
}

/// Writes when a file was taken, with the time zone if it is known.
pub fn write_taken(taken: Taken) -> String {
    let Some(time) = taken.time else {
        return "Not recorded".to_owned();
    };
    let time = time.strftime("%-d %b %Y, %H:%M:%S");
    match taken.offset {
        Some(offset) => format!("{time} {}", utc_offset(offset.seconds())),
        None => time.to_string(),
    }
}

fn parse_time(text: &str) -> Option<DateTime> {
    DateTime::strptime(TIME_FORMAT, text.trim()).ok()
}

/// How far to move `taken` to get to `correct`. That is only typed to the second, so any fraction of `taken` doesn't count.
fn shift_to(taken: DateTime, correct: DateTime) -> SignedDuration {
    let shift = correct.duration_since(taken).as_nanos() + i128::from(taken.subsec_nanosecond());
    SignedDuration::from_nanos_i128(shift)
}

/// Splits seconds into hours, minutes and seconds, each with the same sign.
fn parts(seconds: i32) -> [i32; 3] {
    [seconds / 3600, seconds / 60 % 60, seconds % 60]
}

/// The opposite of `parts`. The signs can also differ, as in an hour less two minutes.
fn duration(shift: [i32; 3]) -> SignedDuration {
    let [hours, minutes, seconds] = shift.map(i64::from);
    SignedDuration::from_secs(hours * 3600 + minutes * 60 + seconds)
}

/// The value that all of these have, if they have the same one.
fn shared<T: PartialEq>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.all(|value| value == first).then_some(first)
}

/// The offset the first file has, or else the one this computer had at the time.
fn suggested_offset(files: &[Editable]) -> Offset {
    let Some(taken) = files.first().map(Editable::taken) else {
        return Offset::UTC;
    };
    let here = || {
        let time = taken.time?.to_zoned_datetime(TimeZone::system()).ok()?;
        Some(time.offset())
    };
    taken.offset.or_else(here).unwrap_or(Offset::UTC)
}

fn offset_at(index: usize) -> Option<Offset> {
    Offset::from_seconds(OFFSETS.get(index)? * 60).ok()
}

/// The position of the nearest offset in the list.
fn offset_index(offset: Offset) -> usize {
    let distance = |minutes: i32| (minutes * 60 - offset.seconds()).abs();
    let nearest = (0..OFFSETS.len()).min_by_key(|index| distance(OFFSETS[*index]));
    nearest.unwrap_or_default()
}

fn offset_names() -> gtk::StringList {
    OFFSETS
        .iter()
        .map(|minutes| utc_offset(minutes * 60))
        .collect()
}

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// The value of a spin row, which only has whole numbers here.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the rows have small limits"
)]
fn whole(value: f64) -> i32 {
    value.round() as i32
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    #[test]
    fn describes_changes() {
        let shift = |seconds| describe(Change::ShiftTime(SignedDuration::from_secs(seconds)));
        assert_eq!(shift(-37), "Shift Time, −37 s");
        assert_eq!(shift(90_060), "Shift Time, +1 d 1 h 1 min");
        let offset = Offset::from_seconds(19_800).unwrap();
        assert_eq!(
            describe(Change::SetTimeZone(offset)),
            "Set Time Zone, UTC+05:30"
        );
    }

    #[test]
    fn reads_a_typed_time() {
        let time = date(2026, 10, 11).at(9, 42, 17, 0);
        assert_eq!(parse_time(" 2026-10-11 09:42:17 "), Some(time));
        assert_eq!(parse_time("09:42"), None);
        assert_eq!(parse_time("2026-13-11 09:42:17"), None);
    }

    #[test]
    fn ignores_fractions_of_a_second() {
        let correct = date(2026, 10, 11).at(9, 42, 17, 0);
        let taken = |second, fraction| date(2026, 10, 11).at(9, 42, second, fraction);
        assert!(shift_to(taken(17, 530_000_000), correct).is_zero());
        assert_eq!(
            shift_to(taken(54, 530_000_000), correct),
            SignedDuration::from_secs(-37)
        );
    }

    #[test]
    fn finds_offsets_in_the_list() {
        assert!(OFFSETS.is_sorted());
        for (index, minutes) in OFFSETS.iter().enumerate() {
            let offset = offset_at(index).unwrap();
            assert_eq!(offset.seconds(), minutes * 60);
            assert_eq!(offset_index(offset), index);
        }
        assert_eq!(offset_at(OFFSETS.len()), None);
    }

    #[test]
    fn finds_what_all_have() {
        assert_eq!(shared([1, 1].into_iter()), Some(1));
        assert_eq!(shared([1, 2].into_iter()), None);
        assert_eq!(shared(std::iter::empty::<i32>()), None);
    }

    #[test]
    fn writes_when_a_file_was_taken() {
        let mut taken = Taken::default();
        assert_eq!(write_taken(taken), "Not recorded");
        taken.time = Some(date(2026, 10, 11).at(9, 42, 17, 0));
        assert_eq!(write_taken(taken), "11 Oct 2026, 09:42:17");
        taken.offset = Some(Offset::from_seconds(3 * 3600).unwrap());
        assert_eq!(write_taken(taken), "11 Oct 2026, 09:42:17 UTC+03:00");
    }

    #[test]
    fn splits_a_shift_and_adds_it_up() {
        assert_eq!(parts(-3637), [-1, 0, -37]);
        for seconds in [-90_061, -37, 0, 59, 5400] {
            assert_eq!(duration(parts(seconds)).as_secs(), i64::from(seconds));
        }
        assert_eq!(duration([1, -2, 0]).as_secs(), 3480);
    }

    /// Makes the dialog without opening it.
    #[test]
    #[ignore = "needs a desktop"]
    fn the_shift_and_the_correct_time_follow_each_other() {
        adw::init().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.jpg");
        image::RgbImage::new(8, 8).save(&path).unwrap();
        let written = std::process::Command::new("exiftool")
            .args([
                "-q",
                "-overwrite_original",
                "-DateTimeOriginal=2026:10:03 14:45:12",
            ])
            .arg(&path)
            .status()
            .unwrap();
        assert!(written.success());

        let (exiftool, serve) = Exiftool::new();
        relm4::spawn(serve);
        let dialog = ShiftTime::builder()
            .launch(Init {
                folder: folder.path().to_owned(),
                exiftool,
                thumbnails: Thumbnails::new(),
                files: picha_core::library::list(folder.path()),
                paired: Vec::new(),
            })
            .detach();
        // Lets the messages through until this holds.
        let wait_for = |what: &str, holds: &dyn Fn(&ShiftTime, &ShiftTimeWidgets) -> bool| {
            let start = std::time::Instant::now();
            loop {
                glib::MainContext::default().iteration(false);
                let parts = dialog.state().get();
                if holds(&parts.model, &parts.widgets) {
                    return;
                }
                let (shift, time) = (parts.model.shift, &parts.model.time);
                assert!(start.elapsed().as_secs() < 10, "{what}: {shift:?} {time}");
            }
        };
        let row = |get: fn(&ShiftTimeWidgets) -> adw::SpinRow| get(&dialog.state().get().widgets);
        let hours = row(|widgets| widgets.hours.clone());
        let seconds = row(|widgets| widgets.seconds.clone());
        let entry = dialog.state().get().widgets.time_entry.clone();

        wait_for("starts at zero", &|model, widgets| {
            widgets.time_entry.text() == "2026-10-03 14:45:12"
                && widgets.hours.value() == 0.0
                && widgets.minutes.value() == 0.0
                && widgets.seconds.value() == 0.0
                && !model.can_review()
        });
        hours.set_value(1.0);
        wait_for("the time follows", &|model, widgets| {
            widgets.time_entry.text() == "2026-10-03 15:45:12" && model.can_review()
        });
        entry.set_text("2026-10-03 14:44:35");
        wait_for("the shift follows", &|model, widgets| {
            model.shift == [0, 0, -37]
                && widgets.hours.value() == 0.0
                && whole(seconds.value()) == -37
        });
        entry.set_text("yesterday");
        wait_for("a wrong time", &|model, _| {
            model.is_time_wrong() && !model.can_review()
        });
    }
}
