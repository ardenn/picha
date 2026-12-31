//! The panel beside the files, about the one that is selected.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use adw::{gdk, gio, glib, prelude::*};
use image::RgbImage;
use jiff::tz::TimeZone;
use picha_core::{
    database::Withheld,
    exiftool::Exiftool,
    local_time::{self, Clock, LocalTime, Recorded},
    media::MediaKind,
    metadata::{self, Metadata, Position},
    related::Related,
    scan::MediaFile,
    special::Special,
    thumbnail,
};
use relm4::{
    Component, ComponentParts, ComponentSender, RelmWidgetExt, adw,
    binding::{BoolBinding, StringBinding},
    gtk,
};
use tokio::sync::oneshot;
use tracing::warn;

use crate::{all_tags, relatives, specials};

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
    /// How many files are selected, and their size, if there are several. `selected` is then `None`.
    several: Option<(usize, u64)>,
    locked: Locked,
    preview: Option<gdk::Texture>,
    /// `None` until the file has been read.
    contents: Option<Result<Contents, Unreadable>>,
    /// The rows about what is special about a video.
    specials: gtk::ListBox,
    /// The rows about files that belong together with this one, and whether there are any.
    related: gtk::ListBox,
    has_related: bool,
    /// Reads the file that is selected.
    reading: Option<glib::JoinHandle<()>>,
    /// Waits for its thumbnail.
    waiting: Option<glib::JoinHandle<()>>,
}

/// What was read from a file.
#[derive(Debug)]
pub struct Contents {
    metadata: Metadata,
    /// When it was taken, if it says so.
    taken: Option<LocalTime>,
}

/// The file has no metadata that can be read. The log says why.
#[derive(Debug)]
pub struct Unreadable;

/// How to say whether a file is done.
pub struct Labels {
    pub title: &'static str,
    pub done: &'static str,
    /// When Immich has another version of it.
    pub matched: &'static str,
    pub not_done: &'static str,
    /// Whether there are buttons to change metadata.
    pub can_edit: bool,
}

/// What stands in the way of changing the metadata of the selected files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Locked {
    /// How many of them are uploaded.
    pub uploaded: usize,
    /// How many of them could be uploaded to this server now.
    pub can_upload: usize,
    /// Why those aren't uploaded with the rest, if it is the same reason for all.
    pub withheld: Option<Withheld>,
    /// How many of them are matched with another version in Immich.
    pub matched: usize,
    /// How many of them are left out of uploads, by the user or because they were probably passed over before.
    pub left_out: usize,
    /// How many of them could be left out.
    pub can_leave_out: usize,
    /// How many of them could be marked as not to be imported.
    pub can_decline: usize,
    /// How many of them are marked like that.
    pub declined: usize,
    /// Whether a job is running.
    pub is_busy: bool,
    /// Whether all of them were saved from videos, and so can be moved to the trash.
    pub are_frames: bool,
}

/// The file to show, and whether it is done.
#[derive(Debug)]
pub struct Selected {
    pub file: MediaFile,
    pub is_done: BoolBinding,
    /// Whether that is because Immich has another version of it.
    pub is_matched: BoolBinding,
    /// Why it isn't uploaded with the rest, in words, or nothing.
    pub withheld: StringBinding,
}

#[derive(Debug)]
pub enum Input {
    /// Another file was selected, or none.
    Show(Option<Selected>),
    /// Show this thumbnail of the selected file until there is a preview. Comes after `Show`.
    AwaitThumbnail(oneshot::Receiver<gdk::Texture>),
    /// This many files were selected, with this size in all.
    ShowSeveral(usize, u64),
    Locked(Locked),
    /// These files belong together with the selected one.
    Related(Vec<Related>),
    /// Whether the file is done may have changed.
    Refresh,
    Contents(PathBuf, Result<Contents, Unreadable>),
    Preview(PathBuf, gdk::Texture),
    Thumbnail(PathBuf, gdk::Texture),
    ShowAllTags,
}

#[derive(Debug)]
pub enum Output {
    /// The close button was clicked.
    Close,
    /// Correct when the selected files were taken.
    ShiftTime,
    /// Say where the selected files were taken.
    Geotag,
    /// Select this file instead.
    GoTo(PathBuf),
    /// Open the selected file in the viewer.
    View,
    /// The same, with the map and charts of a video.
    ViewMap,
    /// Upload only the selected files.
    Upload,
    /// What the selected files were matched with in Immich are other photos.
    RejectMatch,
    /// Don't upload the selected files with the rest.
    LeaveOut,
    /// Upload the selected files with the rest from now on.
    IncludeInUploads,
    /// Don't import the selected files, now or later.
    Decline,
    /// Import those of the selected files that weren't to be imported.
    ImportDeclined,
    /// Move the selected files to the trash.
    Trash,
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

                    // Covers the preview, and only shows when the pointer is over it.
                    add_overlay = &gtk::Button {
                        set_tooltip_text: Some("Open in the Viewer"),
                        add_css_class: "flat",
                        #[watch]
                        set_visible: model.can_view(),
                        connect_clicked[sender] => move |_| {
                            let _ = sender.output(Output::View);
                        },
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

                // Its rows are added once the file has been read.
                #[local_ref]
                specials -> gtk::ListBox {
                    set_selection_mode: gtk::SelectionMode::None,
                    add_css_class: "boxed-list",
                    #[watch]
                    set_visible: model.has_specials(),
                },

                // A list with a rounded border. With the class `property`, its rows have a small title above the value.
                gtk::ListBox {
                    set_selection_mode: gtk::SelectionMode::None,
                    add_css_class: "boxed-list",
                    #[watch]
                    set_visible: model.several.is_none(),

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
                        #[watch]
                        set_tooltip_text: model.camera_time().as_deref(),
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
                        set_subtitle: &model.status(),
                    },
                },

                // Files that belong together with this one.
                #[local_ref]
                related -> gtk::ListBox {
                    set_selection_mode: gtk::SelectionMode::None,
                    add_css_class: "boxed-list",
                    #[watch]
                    set_visible: model.has_related,
                },

                gtk::Box {
                    set_spacing: 8,

                    gtk::Button {
                        set_label: "Shift Time…",
                        set_visible: model.labels.can_edit,
                        #[watch]
                        set_sensitive: model.can_edit(),
                        connect_clicked[sender] => move |_| {
                            let _ = sender.output(Output::ShiftTime);
                        },
                    },
                    gtk::Button {
                        set_label: "Location…",
                        set_tooltip_text: Some("Add or change where it was taken"),
                        set_visible: model.labels.can_edit,
                        #[watch]
                        set_sensitive: model.can_edit(),
                        connect_clicked[sender] => move |_| {
                            let _ = sender.output(Output::Geotag);
                        },
                    },
                    gtk::Button {
                        set_label: "All Tags",
                        #[watch]
                        set_visible: model.several.is_none(),
                        connect_clicked => Input::ShowAllTags,
                    },
                },

                gtk::Button {
                    set_label: "Not the Same Photo",
                    set_tooltip_text: Some(
                        "Picha found something in Immich with the same name and time. If that is another photo, this one \
                         counts as new.",
                    ),
                    set_halign: gtk::Align::Start,
                    #[watch]
                    set_visible: model.is_matched(),
                    #[watch]
                    set_sensitive: !model.locked.is_busy,
                    connect_clicked[sender] => move |_| {
                        let _ = sender.output(Output::RejectMatch);
                    },
                },

                gtk::Button {
                    set_label: "Leave Out of Uploads",
                    set_tooltip_text: Some("Keep it here, but don’t upload it with the rest"),
                    set_halign: gtk::Align::Start,
                    #[watch]
                    set_visible: model.locked.can_leave_out > 0,
                    #[watch]
                    set_sensitive: !model.locked.is_busy,
                    connect_clicked[sender] => move |_| {
                        let _ = sender.output(Output::LeaveOut);
                    },
                },

                gtk::Button {
                    set_label: "Include in Uploads",
                    set_tooltip_text: Some("Upload with the rest from now on"),
                    set_halign: gtk::Align::Start,
                    #[watch]
                    set_visible: model.locked.left_out > 0,
                    #[watch]
                    set_sensitive: !model.locked.is_busy,
                    connect_clicked[sender] => move |_| {
                        let _ = sender.output(Output::IncludeInUploads);
                    },
                },

                gtk::Button {
                    set_halign: gtk::Align::Start,
                    #[watch]
                    set_visible: model.locked.can_upload > 0,
                    #[watch]
                    set_label: &model.upload_label(),
                    set_tooltip_text: Some("Upload only what is selected"),
                    connect_clicked[sender] => move |_| {
                        let _ = sender.output(Output::Upload);
                    },
                },

                gtk::Button {
                    set_label: "Don’t Import",
                    set_tooltip_text: Some(
                        "Leave it where it is, and don’t count it as new. Picha reads it once, to recognise it from now on.",
                    ),
                    set_halign: gtk::Align::Start,
                    #[watch]
                    set_visible: model.locked.can_decline > 0,
                    #[watch]
                    set_sensitive: !model.locked.is_busy,
                    connect_clicked[sender] => move |_| {
                        let _ = sender.output(Output::Decline);
                    },
                },

                gtk::Button {
                    set_halign: gtk::Align::Start,
                    #[watch]
                    set_label: &format!("Import {}", model.these_files(model.locked.declined)),
                    #[watch]
                    set_visible: model.locked.declined > 0,
                    #[watch]
                    set_sensitive: !model.locked.is_busy,
                    connect_clicked[sender] => move |_| {
                        let _ = sender.output(Output::ImportDeclined);
                    },
                },

                gtk::Button {
                    set_label: "Move to Trash",
                    set_halign: gtk::Align::Start,
                    #[watch]
                    set_visible: model.locked.are_frames,
                    #[watch]
                    set_sensitive: !model.locked.is_busy,
                    #[watch]
                    set_tooltip_text: (model.locked.uploaded > 0).then_some("The copy in Immich stays"),
                    connect_clicked[sender] => move |_| {
                        let _ = sender.output(Output::Trash);
                    },
                },

                gtk::Label {
                    set_xalign: 0.0,
                    set_wrap: true,
                    set_visible: model.labels.can_edit,
                    add_css_class: "caption",
                    add_css_class: "dim-label",
                    #[watch]
                    set_label: &model.edit_hint(),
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
            several: None,
            locked: Locked::default(),
            preview: None,
            contents: None,
            specials: gtk::ListBox::new(),
            related: gtk::ListBox::new(),
            has_related: false,
            reading: None,
            waiting: None,
        };
        let specials = &model.specials;
        let related = &model.related;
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
                self.clear();
                self.reading = selected.as_ref().map(|selected| {
                    let path = selected.file.path.clone();
                    glib::spawn_future_local(read(self.exiftool.clone(), path, sender))
                });
                self.selected = selected;
            }
            Input::AwaitThumbnail(receiver) => {
                self.waiting = self.selected.as_ref().map(|selected| {
                    let path = selected.file.path.clone();
                    glib::spawn_future_local(async move {
                        // Fails if there is no thumbnail.
                        if let Ok(thumbnail) = receiver.await {
                            sender.input(Input::Thumbnail(path, thumbnail));
                        }
                    })
                });
            }
            Input::ShowSeveral(count, size) => {
                self.clear();
                self.selected = None;
                self.several = Some((count, size));
            }
            Input::Locked(locked) => self.locked = locked,
            Input::Related(related) => self.list_related(&related, &sender),
            // Another file can have been selected while these were on their way.
            Input::Contents(path, contents) if self.shows(&path) => {
                self.contents = Some(contents);
                self.list_specials(&sender);
            }
            Input::Preview(path, preview) if self.shows(&path) => self.preview = Some(preview),
            Input::Thumbnail(path, thumbnail) if self.shows(&path) => {
                // The preview is sharper, and can be the first to arrive if the thumbnail has yet to be made.
                self.preview.get_or_insert(thumbnail);
            }
            Input::Refresh | Input::Contents(..) | Input::Preview(..) | Input::Thumbnail(..) => {}
        }
    }
}

/// Reads a file in the background, and sends what it finds as soon as it is there.
async fn read(exiftool: Exiftool, path: PathBuf, sender: ComponentSender<Details>) {
    glib::timeout_future(DELAY).await;
    // Starts now, on a thread of its own.
    let preview = gio::spawn_blocking({
        let path = path.clone();
        move || load_preview(&path, PREVIEW_SIDE)
    });
    let contents = match metadata::read(&exiftool, &path).await {
        Ok(metadata) => {
            // Finding the time zone of a place can take a moment.
            let contents = gio::spawn_blocking(move || Contents {
                taken: Recorded::new(&metadata).local(&TimeZone::system()),
                metadata,
            });
            contents.await.map_err(|_| Unreadable)
        }
        Err(error) => {
            warn!("no metadata: {:#}", anyhow::Error::from(error));
            Err(Unreadable)
        }
    };
    sender.input(Input::Contents(path.clone(), contents));
    // The outer result is an error if the thread panicked.
    if let Ok(Some(preview)) = preview.await {
        sender.input(Input::Preview(path, preview));
    }
}

/// Makes a small version of a photo or video, with its longest side this many pixels.
pub fn load_preview(path: &Path, side: u32) -> Option<gdk::Texture> {
    let image = thumbnail::shrink(path, side)
        .map_err(|error| warn!("no preview: {:#}", anyhow::Error::from(error)))
        .ok()?
        .into_rgb8();
    to_texture(image)
}

/// Turns a picture into one that a widget can show.
pub fn to_texture(image: RgbImage) -> Option<gdk::Texture> {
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
    /// Forgets the file that was shown.
    fn clear(&mut self) {
        let tasks = [self.reading.take(), self.waiting.take()];
        for task in tasks.into_iter().flatten() {
            task.abort();
        }
        self.preview = None;
        self.contents = None;
        self.several = None;
        self.specials.remove_all();
        self.related.remove_all();
        self.has_related = false;
    }

    fn list_related(&mut self, related: &[Related], sender: &ComponentSender<Self>) {
        self.related.remove_all();
        self.has_related = !related.is_empty();
        for other in related {
            let sender = sender.clone();
            self.related.append(&relatives::row(other, move |path| {
                // Only fails if the window has been closed.
                let _ = sender.output(Output::GoTo(path));
            }));
        }
    }

    fn list_specials(&self, sender: &ComponentSender<Self>) {
        for special in self
            .metadata()
            .into_iter()
            .flat_map(|metadata| &metadata.specials)
        {
            let sender = sender.clone();
            let is_telemetry = *special == Special::Telemetry;
            let row = specials::row(special, move || {
                let _ = sender.output(if is_telemetry {
                    Output::ViewMap
                } else {
                    // The viewer plays slow motion slowly by itself.
                    Output::View
                });
            });
            self.specials.append(&row);
        }
    }

    fn has_specials(&self) -> bool {
        self.metadata()
            .is_some_and(|metadata| !metadata.specials.is_empty())
    }

    /// How many files are selected.
    fn count(&self) -> usize {
        match self.several {
            Some((count, _)) => count,
            None => usize::from(self.selected.is_some()),
        }
    }

    fn can_edit(&self) -> bool {
        !self.locked.is_busy && self.locked.uploaded < self.count()
    }

    /// What a button calls the selected files that it is about.
    fn these_files(&self, count: usize) -> String {
        if self.count() > 1 {
            items(count)
        } else {
            "This File".to_owned()
        }
    }

    fn upload_label(&self) -> String {
        let files = self.these_files(self.locked.can_upload);
        match self.locked.withheld {
            Some(Withheld::Deleted) => format!("Upload {files} Again"),
            Some(Withheld::Changed) => format!("Upload {files} as a Second Copy"),
            Some(Withheld::PassedOver | Withheld::ByUser) | None => {
                format!("Upload {files}")
            }
        }
    }

    fn is_matched(&self) -> bool {
        let is_matched = |selected: &Selected| selected.is_matched.value();
        self.locked.matched > 0 || self.selected.as_ref().is_some_and(is_matched)
    }

    fn can_view(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|selected| selected.file.kind != MediaKind::Sidecar)
    }

    fn edit_hint(&self) -> String {
        match (self.locked.uploaded, self.count()) {
            (0, _) => "Fix metadata before uploading. Uploaded files are read-only.".to_owned(),
            (uploaded, count) if uploaded >= count => {
                "Uploaded files are read-only, as Immich already has them.".to_owned()
            }
            (uploaded, count) => {
                format!(
                    "{uploaded} of {count} are uploaded, and so read-only. They are left as they are."
                )
            }
        }
    }

    fn shows(&self, path: &Path) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|selected| selected.file.path == path)
    }

    fn metadata(&self) -> Option<&Metadata> {
        let contents = self.contents.as_ref()?.as_ref().ok()?;
        Some(&contents.metadata)
    }

    /// Writes a value from the file, or says why there is none.
    fn value<T>(
        &self,
        get: impl Fn(&Contents) -> Option<T>,
        write: impl Fn(T) -> String,
        missing: &str,
    ) -> String {
        match &self.contents {
            None => "…".to_owned(),
            Some(Err(Unreadable)) => "Could not be read".to_owned(),
            Some(Ok(contents)) => get(contents).map_or_else(|| missing.to_owned(), write),
        }
    }

    fn icon(&self) -> Option<&'static str> {
        if self.preview.is_some() {
            return None;
        }
        if self.several.is_some() {
            return Some("image-x-generic-symbolic");
        }
        Some(match self.selected.as_ref()?.file.kind {
            MediaKind::Video => "video-x-generic-symbolic",
            MediaKind::Photo | MediaKind::Raw | MediaKind::Sidecar => "image-x-generic-symbolic",
        })
    }

    fn name(&self) -> String {
        if let Some((count, _)) = self.several {
            return items(count);
        }
        let name = self
            .selected
            .as_ref()
            .and_then(|selected| selected.file.path.file_name());
        name.unwrap_or_default().to_string_lossy().into_owned()
    }

    /// The kind and size of the file, and the length and frame rate of a video.
    fn summary(&self) -> String {
        if let Some((_, size)) = self.several {
            return format!("Selected · {}", glib::format_size(size));
        }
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
        self.metadata().map_or_default(exposure)
    }

    fn taken(&self) -> String {
        self.value(
            |contents| contents.taken.clone(),
            |taken| {
                format!(
                    "{}\n{}",
                    taken.time.strftime("%-d %b %Y, %H:%M"),
                    clock(&taken)
                )
            },
            "Not recorded",
        )
    }

    /// What the camera recorded, to the second.
    fn camera_time(&self) -> Option<String> {
        let metadata = self.metadata()?;
        let time = metadata.taken?.strftime("%-d %b %Y, %H:%M:%S");
        let zone = metadata.offset.map_or_else(
            || "no time zone".to_owned(),
            |offset| utc_offset(offset.seconds()),
        );
        Some(format!("Camera’s clock: {time}, {zone}"))
    }

    fn location(&self) -> String {
        self.value(
            |contents| contents.metadata.position,
            coordinates,
            "Missing",
        )
    }

    fn status(&self) -> String {
        match &self.selected {
            Some(selected) if selected.is_matched.value() => self.labels.matched.to_owned(),
            Some(selected) if selected.is_done.value() => self.labels.done.to_owned(),
            Some(selected) if !selected.withheld.value().is_empty() => selected.withheld.value(),
            _ => self.labels.not_done.to_owned(),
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
pub fn length(seconds: f64) -> String {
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

/// Writes a number of files as in "7 items".
pub fn items(count: usize) -> String {
    if count == 1 {
        "1 item".to_owned()
    } else {
        format!("{count} items")
    }
}

/// Says which clock a time is by, as in "Barbados time".
fn clock(taken: &LocalTime) -> String {
    match &taken.clock {
        Clock::Camera => "Camera’s time, zone not recorded".to_owned(),
        Clock::There(zone) | Clock::Here(zone) => match local_time::place(zone) {
            Some(place) => format!("{place} time"),
            None => zone
                .to_timestamp(taken.time)
                .map_or_default(|moment| utc_offset(zone.to_offset(moment).seconds())),
        },
    }
}

pub fn utc_offset(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let minutes = seconds.abs() / 60;
    format!("UTC{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

/// Writes a position as in "1.29210° S, 36.82190° E", which is exact to about a metre.
pub fn coordinates(position: Position) -> String {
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
    fn says_which_clock_a_time_is_by() {
        let by = |clock| {
            super::clock(&LocalTime {
                time: jiff::civil::date(2026, 11, 15).at(15, 35, 50, 0),
                clock,
            })
        };
        let zone = |name| TimeZone::get(name).unwrap();
        assert_eq!(by(Clock::There(zone("America/Barbados"))), "Barbados time");
        assert_eq!(by(Clock::Here(zone("Europe/London"))), "London time");
        assert_eq!(by(Clock::There(zone("Etc/GMT+3"))), "UTC-03:00");
        assert_eq!(by(Clock::Camera), "Camera’s time, zone not recorded");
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
