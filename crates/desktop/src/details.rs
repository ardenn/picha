//! The panel beside the files, about the one that is selected.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use adw::{gdk, gio, glib, prelude::*};
use picha_core::{
    exiftool::Exiftool,
    media::MediaKind,
    metadata::{self, Metadata, Position},
    scan::MediaFile,
    thumbnail,
};
use relm4::{
    Component, ComponentParts, ComponentSender, RelmWidgetExt, adw, binding::BoolBinding, gtk,
};
use tracing::warn;

use crate::all_tags;

/// The longest side of the preview, in pixels. Fills the panel on a screen that doubles everything.
const PREVIEW_SIDE: u32 = 800;
/// How long a file has to stay selected before it is read, so that going through many with the arrow keys is quick.
const DELAY: Duration = Duration::from_millis(120);
/// Below this width, the panel goes on top of the files rather than beside them.
const NARROW: f64 = 680.0;

pub struct Details {
    labels: Labels,
    exiftool: Exiftool,
    selected: Option<Selected>,
    preview: Option<gdk::Texture>,
    /// `None` until the file has been read.
    metadata: Option<Result<Metadata, Unreadable>>,
    /// Reads the file that is selected.
    reading: Option<glib::JoinHandle<()>>,
}

/// The file has no metadata that can be read. The log says why.
#[derive(Debug)]
pub struct Unreadable;

/// How to say whether a file is done.
pub struct Labels {
    pub title: &'static str,
    pub done: &'static str,
    pub not_done: &'static str,
}

/// The file to show, and whether it is done.
#[derive(Debug)]
pub struct Selected {
    pub file: MediaFile,
    pub is_done: BoolBinding,
}

#[derive(Debug)]
pub enum Input {
    /// Another file was selected, or none.
    Show(Option<Selected>),
    /// Whether the file is done may have changed.
    Refresh,
    Metadata(PathBuf, Result<Metadata, Unreadable>),
    Preview(PathBuf, gdk::Texture),
    ShowAllTags,
}

#[derive(Debug)]
pub enum Output {
    /// The close button was clicked.
    Close,
}

#[relm4::component(pub)]
impl Component for Details {
    type Init = (Labels, Exiftool);
    type Input = Input;
    type Output = Output;
    type CommandOutput = ();

    view! {
        // Adds scroll bars when its content is too big.
        gtk::ScrolledWindow {
            set_hscrollbar_policy: gtk::PolicyType::Never,

            gtk::Box {
                set_orientation: gtk::Orientation::Vertical,
                set_spacing: 16,
                set_margin_all: 16,

                // Draws widgets on top of its child, which decides the size.
                gtk::Overlay {
                    // Rounds the corners of what is inside too.
                    set_overflow: gtk::Overflow::Hidden,
                    add_css_class: "card",

                    // Shown until there is a preview.
                    gtk::Image {
                        set_pixel_size: 48,
                        set_height_request: 200,
                        add_css_class: "dim-label",
                        #[watch]
                        set_icon_name: model.icon(),
                    },

                    add_overlay = &gtk::Picture {
                        // Shows the whole photo, and doesn't enlarge a small one.
                        set_content_fit: gtk::ContentFit::ScaleDown,
                        #[watch]
                        set_paintable: model.preview.as_ref(),
                    },

                    add_overlay = &gtk::Button {
                        set_icon_name: "window-close-symbolic",
                        set_tooltip_text: Some("Close"),
                        set_halign: gtk::Align::End,
                        set_valign: gtk::Align::Start,
                        set_margin_all: 6,
                        // Makes it readable on any photo.
                        add_css_class: "osd",
                        add_css_class: "circular",
                        connect_clicked[sender] => move |_| {
                            // Only fails if the window has been closed.
                            let _ = sender.output(Output::Close);
                        },
                    },
                },

                gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,

                    gtk::Label {
                        set_xalign: 0.0,
                        set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                        add_css_class: "heading",
                        #[watch]
                        set_label: &model.name(),
                    },
                    gtk::Label {
                        set_xalign: 0.0,
                        set_wrap: true,
                        add_css_class: "caption",
                        add_css_class: "dim-label",
                        #[watch]
                        set_label: &model.summary(),
                    },
                },

                // A list with a rounded border. With the class `property`, its rows have a small title above the value.
                gtk::ListBox {
                    set_selection_mode: gtk::SelectionMode::None,
                    add_css_class: "boxed-list",

                    adw::ActionRow {
                        set_title: "Camera",
                        // Otherwise a name with `&` or `<` in it would be taken for formatting.
                        set_use_markup: false,
                        add_css_class: "property",
                        #[watch]
                        set_visible: model.is_camera_known(),
                        #[watch]
                        set_subtitle: &model.camera(),
                    },
                    adw::ActionRow {
                        set_title: "Exposure",
                        add_css_class: "property",
                        #[watch]
                        set_visible: !model.exposure().is_empty(),
                        #[watch]
                        set_subtitle: &model.exposure(),
                    },
                    adw::ActionRow {
                        set_title: "Taken",
                        add_css_class: "property",
                        #[watch]
                        set_subtitle: &model.taken(),
                    },
                    adw::ActionRow {
                        set_title: "Time Zone",
                        add_css_class: "property",
                        #[watch]
                        set_subtitle: &model.time_zone(),
                    },
                    adw::ActionRow {
                        set_title: "Location",
                        add_css_class: "property",
                        #[watch]
                        set_subtitle: &model.location(),
                    },
                    adw::ActionRow {
                        set_title: model.labels.title,
                        add_css_class: "property",
                        #[watch]
                        set_subtitle: model.status(),
                    },
                },

                gtk::Box {
                    set_spacing: 8,

                    gtk::Button {
                        set_label: "All Tags",
                        connect_clicked => Input::ShowAllTags,
                    },
                },
            },
        }
    }

    fn init(
        (labels, exiftool): Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = Details {
            labels,
            exiftool,
            selected: None,
            preview: None,
            metadata: None,
            reading: None,
        };
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, root: &Self::Root) {
        match input {
            Input::ShowAllTags => {
                if let Some(selected) = &self.selected {
                    all_tags::show(root, self.exiftool.clone(), &selected.file.path);
                }
            }
            Input::Show(selected) => {
                if let Some(reading) = self.reading.take() {
                    reading.abort();
                }
                self.preview = None;
                self.metadata = None;
                self.reading = selected.as_ref().map(|selected| {
                    let path = selected.file.path.clone();
                    glib::spawn_future_local(read(self.exiftool.clone(), path, sender))
                });
                self.selected = selected;
            }
            // Another file can have been selected while these were on their way.
            Input::Metadata(path, metadata) if self.shows(&path) => self.metadata = Some(metadata),
            Input::Preview(path, preview) if self.shows(&path) => self.preview = Some(preview),
            Input::Refresh | Input::Metadata(..) | Input::Preview(..) => {}
        }
    }
}

/// Reads a file in the background, and sends what it finds as soon as it is there.
async fn read(exiftool: Exiftool, path: PathBuf, sender: ComponentSender<Details>) {
    glib::timeout_future(DELAY).await;
    // Starts now, on a thread of its own.
    let preview = gio::spawn_blocking({
        let path = path.clone();
        move || load_preview(&path)
    });
    let metadata = metadata::read(&exiftool, &path).await.map_err(|error| {
        warn!("no metadata: {:#}", anyhow::Error::from(error));
        Unreadable
    });
    sender.input(Input::Metadata(path.clone(), metadata));
    // The outer result is an error if the thread panicked.
    if let Ok(Some(preview)) = preview.await {
        sender.input(Input::Preview(path, preview));
    }
}

fn load_preview(path: &Path) -> Option<gdk::Texture> {
    let image = thumbnail::shrink(path, PREVIEW_SIDE)
        .map_err(|error| warn!("no preview: {:#}", anyhow::Error::from(error)))
        .ok()?
        .into_rgb8();
    let (width, height) = (image.width(), image.height());
    // Three bytes for each pixel.
    let row = usize::try_from(width).ok()? * 3;
    let texture = gdk::MemoryTexture::new(
        width.try_into().ok()?,
        height.try_into().ok()?,
        gdk::MemoryFormat::R8g8b8,
        &glib::Bytes::from_owned(image.into_raw()),
        row,
    );
    Some(texture.upcast())
}

impl Details {
    fn shows(&self, path: &Path) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|selected| selected.file.path == path)
    }

    fn metadata(&self) -> Option<&Metadata> {
        self.metadata.as_ref()?.as_ref().ok()
    }

    /// Writes a value from the metadata, or says why there is none.
    fn value<T>(
        &self,
        get: impl Fn(&Metadata) -> Option<T>,
        write: impl Fn(T) -> String,
        missing: &str,
    ) -> String {
        match &self.metadata {
            None => "…".to_owned(),
            Some(Err(Unreadable)) => "Could not be read".to_owned(),
            Some(Ok(metadata)) => get(metadata).map_or_else(|| missing.to_owned(), write),
        }
    }

    fn icon(&self) -> Option<&'static str> {
        if self.preview.is_some() {
            return None;
        }
        Some(match self.selected.as_ref()?.file.kind {
            MediaKind::Video => "video-x-generic-symbolic",
            MediaKind::Photo | MediaKind::Raw | MediaKind::Sidecar => "image-x-generic-symbolic",
        })
    }

    fn name(&self) -> String {
        let name = self
            .selected
            .as_ref()
            .and_then(|selected| selected.file.path.file_name());
        name.unwrap_or_default().to_string_lossy().into_owned()
    }

    /// The kind and size of the file, and the length and frame rate of a video.
    fn summary(&self) -> String {
        let Some(Selected { file, .. }) = &self.selected else {
            return String::new();
        };
        let kind = match file.kind {
            MediaKind::Photo => "Photo",
            MediaKind::Raw => "RAW photo",
            MediaKind::Video => "Video",
            MediaKind::Sidecar => "Metadata",
        };
        let mut parts = vec![kind.to_owned()];
        // Some photos have a duration too, such as an iPhone's live photos.
        if let Some(metadata) = self.metadata().filter(|_| file.kind == MediaKind::Video) {
            parts.extend(metadata.duration.map(length));
            parts.extend(metadata.frame_rate.map(|rate| format!("{rate:.0} fps")));
        }
        parts.push(glib::format_size(file.size).into());
        parts.join(" · ")
    }

    fn is_camera_known(&self) -> bool {
        self.metadata()
            .is_some_and(|metadata| metadata.camera.is_some())
    }

    fn camera(&self) -> String {
        let Some(metadata) = self.metadata() else {
            return String::new();
        };
        let parts = [metadata.camera.as_deref(), metadata.lens.as_deref()];
        parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
    }

    fn exposure(&self) -> String {
        self.metadata().map(exposure).unwrap_or_default()
    }

    fn taken(&self) -> String {
        self.value(
            |metadata| metadata.taken,
            |taken| taken.strftime("%-d %b %Y, %H:%M:%S").to_string(),
            "Not recorded",
        )
    }

    fn time_zone(&self) -> String {
        self.value(
            |metadata| metadata.offset,
            |offset| utc_offset(offset.seconds()),
            "Not recorded",
        )
    }

    fn location(&self) -> String {
        self.value(|metadata| metadata.position, coordinates, "Missing")
    }

    fn status(&self) -> &'static str {
        match &self.selected {
            Some(selected) if selected.is_done.value() => self.labels.done,
            _ => self.labels.not_done,
        }
    }
}

/// Moves the panel on top of the files when `bin`, which holds `split`, gets narrow.
pub fn overlay_when_narrow(bin: &adw::BreakpointBin, split: &adw::OverlaySplitView) {
    let condition = adw::BreakpointCondition::new_length(
        adw::BreakpointConditionLengthType::MaxWidth,
        NARROW,
        adw::LengthUnit::Sp,
    );
    // Changes properties for as long as the condition holds.
    let breakpoint = adw::Breakpoint::new(condition);
    breakpoint.add_setter(split, "collapsed", Some(&true.to_value()));
    bin.add_breakpoint(breakpoint);
}

/// Writes the exposure as in "1/500 s · f/8 · ISO 200", without what isn't known.
fn exposure(metadata: &Metadata) -> String {
    let time = metadata.exposure_time.map(|seconds| {
        // Cameras show times as fractions up to about this long.
        if seconds < 0.3 {
            format!("1/{:.0} s", 1.0 / seconds)
        } else {
            format!("{} s", one_decimal(seconds))
        }
    });
    let aperture = metadata
        .f_number
        .map(|number| format!("f/{}", one_decimal(number)));
    let iso = metadata.iso.map(|iso| format!("ISO {iso:.0}"));
    [time, aperture, iso]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Rounds to one decimal, which is left out if it is zero.
fn one_decimal(number: f64) -> f64 {
    (number * 10.0).round() / 10.0
}

/// Writes a length as in "0:05" or "1:02:03".
fn length(seconds: f64) -> String {
    let seconds = Duration::try_from_secs_f64(seconds.round())
        .unwrap_or_default()
        .as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn utc_offset(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let minutes = seconds.abs() / 60;
    format!("UTC{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

/// Writes a position as in "1.29210° S, 36.82190° E", which is exact to about a metre.
fn coordinates(position: Position) -> String {
    let Position {
        latitude,
        longitude,
    } = position;
    let north = if latitude < 0.0 { 'S' } else { 'N' };
    let east = if longitude < 0.0 { 'W' } else { 'E' };
    format!(
        "{:.5}° {north}, {:.5}° {east}",
        latitude.abs(),
        longitude.abs()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_the_exposure() {
        let mut metadata = Metadata {
            exposure_time: Some(0.002),
            f_number: Some(8.0),
            iso: Some(200.0),
            ..Metadata::default()
        };
        assert_eq!(exposure(&metadata), "1/500 s · f/8 · ISO 200");
        metadata.exposure_time = Some(2.5);
        metadata.f_number = Some(2.8);
        metadata.iso = None;
        assert_eq!(exposure(&metadata), "2.5 s · f/2.8");
        assert_eq!(exposure(&Metadata::default()), "");
    }

    #[test]
    fn writes_lengths() {
        assert_eq!(length(4.6), "0:05");
        assert_eq!(length(3723.0), "1:02:03");
        assert_eq!(length(f64::INFINITY), "0:00");
    }

    #[test]
    fn writes_offsets_and_positions() {
        assert_eq!(utc_offset(3 * 3600), "UTC+03:00");
        assert_eq!(utc_offset(-12_600), "UTC-03:30");
        let nairobi = Position {
            latitude: -1.2921,
            longitude: 36.8219,
        };
        assert_eq!(coordinates(nairobi), "1.29210° S, 36.82190° E");
    }
}
