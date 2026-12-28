//! The dialog to correct when photos were taken.

use std::path::{Path, PathBuf};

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

/// How the time on a clock in a photo is typed.
const CLOCK_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
/// The longest side of the photo of a clock, in pixels.
const CLOCK_SIDE: u32 = 900;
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
    /// The photo of a clock, as a position in `files`.
    clock_photo: usize,
    clock_preview: Option<adw::gdk::Texture>,
    /// What the clock in it said, as typed.
    clock: String,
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
    ShiftBy,
    ClockPhoto,
    TimeZone,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::ShiftBy => "shift-by",
            Self::ClockPhoto => "clock-photo",
            Self::TimeZone => "time-zone",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Self::ShiftBy, Self::ClockPhoto, Self::TimeZone]
            .into_iter()
            .find(|mode| mode.name() == name)
    }
}

#[derive(Debug)]
pub enum Input {
    Mode(Mode),
    /// The hours, minutes or seconds were changed.
    Shift(usize, i32),
    /// Another photo of a clock was chosen.
    ClockPhoto(usize),
    ClockPreview(usize, adw::gdk::Texture),
    Clock(String),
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
            set_content_height: 640,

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
                    set_margin_start: 20,
                    set_margin_end: 20,
                    set_margin_bottom: 6,
                    // Makes the buttons equally wide.
                    set_homogeneous: true,
                    add = adw::Toggle {
                        set_name: Some(Mode::ShiftBy.name()),
                        set_label: Some("Shift By"),
                    },
                    add = adw::Toggle {
                        set_name: Some(Mode::ClockPhoto.name()),
                        set_label: Some("From Clock Photo"),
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
                        #[watch]
                        set_visible: model.mode == Mode::ShiftBy,

                        // A row with a number, and buttons to change it. Enough hours for a clock that is ten years off.
                        #[name = "hours"]
                        adw::SpinRow::with_range(-87_600.0, 87_600.0, 1.0) {
                            set_title: "Hours",
                            connect_value_notify[sender] => move |row| {
                                sender.input(Input::Shift(0, whole(row.value())));
                            },
                        },
                        #[name = "minutes"]
                        adw::SpinRow::with_range(-59.0, 59.0, 1.0) {
                            set_title: "Minutes",
                            connect_value_notify[sender] => move |row| {
                                sender.input(Input::Shift(1, whole(row.value())));
                            },
                        },
                        #[name = "seconds"]
                        adw::SpinRow::with_range(-59.0, 59.0, 1.0) {
                            set_title: "Seconds",
                            connect_value_notify[sender] => move |row| {
                                sender.input(Input::Shift(2, whole(row.value())));
                            },
                        },
                    },

                    add = &adw::PreferencesGroup {
                        set_title: "Photo of a Clock",
                        set_description: Some("Type what the clock in it says, and the others are corrected by as much."),
                        #[watch]
                        set_visible: model.mode == Mode::ClockPhoto,

                        gtk::Picture {
                            set_height_request: 220,
                            set_margin_bottom: 12,
                            set_content_fit: gtk::ContentFit::Contain,
                            #[watch]
                            set_paintable: model.clock_preview.as_ref(),
                        },
                        // A row that opens a list to choose from.
                        adw::ComboRow {
                            set_title: "Photo",
                            set_model: Some(&model.names),
                            connect_selected_notify[sender] => move |row| {
                                if let Ok(index) = usize::try_from(row.selected()) {
                                    sender.input(Input::ClockPhoto(index));
                                }
                            },
                        },
                        // A list row that is a text field, with its title as the label.
                        #[name = "clock_entry"]
                        adw::EntryRow {
                            set_title: "Time on the Clock",
                            #[watch]
                            set_class_active: ("error", model.is_clock_wrong()),
                            connect_changed[sender] => move |row| {
                                sender.input(Input::Clock(row.text().into()));
                            },
                        },
                    },

                    add = &adw::PreferencesGroup {
                        set_title: "Time Zone",
                        set_description: Some(
                            "Records which time zone the camera's clock was set to. The time itself stays the same."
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
                            set_title: "First",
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
                            set_title: "Last",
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
            mode: Mode::ShiftBy,
            shift: [0; 3],
            clock_photo: 0,
            clock_preview: None,
            clock: String::new(),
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
            Input::Mode(mode) => {
                self.mode = mode;
                // Only read once it is needed.
                if mode == Mode::ClockPhoto && self.clock_preview.is_none() {
                    self.load_clock(widgets, &sender);
                }
            }
            Input::Shift(unit, value) => self.shift[unit] = value,
            Input::ClockPhoto(index) => {
                // Also sent when the list is filled.
                if self.clock_photo != index {
                    self.clock_photo = index;
                    self.clock_preview = None;
                    self.load_clock(widgets, &sender);
                }
            }
            // Another one can have been chosen in the meantime.
            Input::ClockPreview(index, preview) if index == self.clock_photo => {
                self.clock_preview = Some(preview);
            }
            Input::ClockPreview(..) => {}
            Input::Clock(text) => self.clock = text,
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
                if self.mode == Mode::ClockPhoto {
                    self.load_clock(widgets, &sender);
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
    fn suggest_shift(&self, widgets: &ShiftTimeWidgets) {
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
            widgets.hours.set_value(f64::from(seconds / 3600));
            widgets.minutes.set_value(f64::from(seconds / 60 % 60));
            widgets.seconds.set_value(f64::from(seconds % 60));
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
            Mode::ShiftBy => {
                let [hours, minutes, seconds] = self.shift.map(i64::from);
                let seconds = hours * 3600 + minutes * 60 + seconds;
                Some(Change::ShiftTime(SignedDuration::from_secs(seconds)))
            }
            Mode::ClockPhoto => {
                let taken = self.clock_file()?.taken().time?;
                let shift = shift_to_clock(taken, clock_time(&self.clock)?);
                Some(Change::ShiftTime(shift))
            }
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

    fn clock_file(&self) -> Option<&Editable> {
        self.files.as_ref()?.get(self.clock_photo)
    }

    /// Something was typed that isn't a time.
    fn is_clock_wrong(&self) -> bool {
        !self.clock.is_empty() && clock_time(&self.clock).is_none()
    }

    /// Shows the photo of a clock, and starts with the time that the camera gave it.
    fn load_clock(&self, widgets: &ShiftTimeWidgets, sender: &ComponentSender<Self>) {
        let Some(file) = self.clock_file() else {
            return;
        };
        let time = file.taken().time;
        let text = time.map(|time| time.strftime(CLOCK_FORMAT).to_string());
        widgets.clock_entry.set_text(&text.unwrap_or_default());

        let (index, path) = (self.clock_photo, file.file.path.clone());
        let sender = sender.clone();
        glib::spawn_future_local(async move {
            let preview =
                adw::gio::spawn_blocking(move || details::load_preview(&path, CLOCK_SIDE));
            // The outer result is an error if the thread panicked.
            if let Ok(Some(preview)) = preview.await {
                sender.input(Input::ClockPreview(index, preview));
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
fn describe(change: Change) -> String {
    match change {
        Change::ShiftTime(shift) => format!("Shift Time, {}", write_shift(shift)),
        Change::SetTimeZone(offset) => format!("Set Time Zone, {}", utc_offset(offset.seconds())),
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

fn clock_time(text: &str) -> Option<DateTime> {
    DateTime::strptime(CLOCK_FORMAT, text.trim()).ok()
}

/// How far a camera that wrote `taken` was behind a clock. The clock is only read to the second, so any fraction of
/// `taken` doesn't count.
fn shift_to_clock(taken: DateTime, clock: DateTime) -> SignedDuration {
    let shift = clock.duration_since(taken).as_nanos() + i128::from(taken.subsec_nanosecond());
    SignedDuration::from_nanos_i128(shift)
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
    fn reads_the_time_on_a_clock() {
        let time = date(2026, 10, 11).at(9, 42, 17, 0);
        assert_eq!(clock_time(" 2026-10-11 09:42:17 "), Some(time));
        assert_eq!(clock_time("09:42"), None);
        assert_eq!(clock_time("2026-13-11 09:42:17"), None);
    }

    #[test]
    fn ignores_fractions_of_a_second_in_a_clock_photo() {
        let clock = date(2026, 10, 11).at(9, 42, 17, 0);
        let taken = |second, fraction| date(2026, 10, 11).at(9, 42, second, fraction);
        assert!(shift_to_clock(taken(17, 530_000_000), clock).is_zero());
        assert_eq!(
            shift_to_clock(taken(54, 530_000_000), clock),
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
}
