//! The page that shows one photo or video at a time, in place of the page it was opened from.

use std::{collections::HashMap, path::Path};

use adw::{gdk, gio, glib, prelude::*};
use jiff::ZonedDateTime;
use picha_core::{media::MediaKind, scan::MediaFile};
use relm4::{Component, ComponentParts, ComponentSender, RelmWidgetExt, adw, gtk};
use tracing::warn;

use crate::details::load_preview;

/// The longest side of a photo, in pixels, if the size of the screen isn't known.
const DEFAULT_SIDE: u32 = 2560;

pub struct Viewer {
    files: Vec<MediaFile>,
    /// The position in `files` of the one that is shown. There always is one.
    index: usize,
    /// The file that is shown and its neighbours, by position. `None` for one that can't be shown.
    images: HashMap<usize, Option<gdk::Texture>>,
    /// The position of the file that is being read. Only one is at a time, as each takes a lot of memory.
    reading: Option<usize>,
    /// How large to make a photo.
    side: u32,
    is_fullscreen: bool,
}

/// The files to go through, and which one to start with.
#[derive(Debug)]
pub struct Init {
    files: Vec<MediaFile>,
    index: usize,
}

impl Init {
    /// Starts with the file that has this path. Returns `None` if it isn't there, or is nothing to look at.
    pub fn new(files: impl Iterator<Item = MediaFile>, path: &Path) -> Option<Self> {
        let files: Vec<_> = files
            .filter(|file| file.kind != MediaKind::Sidecar)
            .collect();
        let index = files.iter().position(|file| file.path == path)?;
        Some(Self { files, index })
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
    /// Let the user choose another program to open the file with.
    OpenWith,
}

#[derive(Debug)]
pub enum Output {
    /// Go back to the page it was opened from.
    Close,
}

#[derive(Debug)]
pub enum CommandOutput {
    /// The file at this position has been read.
    Read(usize, Option<gdk::Texture>),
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
            #[watch]
            set_reveal_top_bars: !model.is_fullscreen,

            // The title bar, with room for buttons at either end.
            add_top_bar = &adw::HeaderBar {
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
            },

            // Draws widgets on top of its child, which decides the size.
            #[name = "stage"]
            gtk::Overlay {
                // Rounds the corners of what is inside too.
                set_overflow: gtk::Overflow::Hidden,
                set_vexpand: true,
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
                    set_visible: model.index > 0,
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
                    set_visible: model.index + 1 < model.files.len(),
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
                    set_visible: model.is_fullscreen,
                    connect_clicked => Input::ToggleFullscreen,
                },
            },
        }
    }

    fn init(
        Init { files, index }: Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let mut model = Viewer {
            files,
            index,
            images: HashMap::new(),
            reading: None,
            side: screen_side().unwrap_or(DEFAULT_SIDE),
            is_fullscreen: false,
        };
        let widgets = view_output!();
        root.add_controller(shortcuts(&sender));
        model.read(&sender);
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
            Input::Fullscreen(is_fullscreen) => self.is_fullscreen = is_fullscreen,
            Input::Escape if self.is_fullscreen => sender.input(Input::ToggleFullscreen),
            // Only fails if the window has been closed.
            Input::Escape => _ = sender.output(Output::Close),
            Input::OpenWith => {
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
    }

    fn update_cmd(
        &mut self,
        CommandOutput::Read(index, image): CommandOutput,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        self.reading = None;
        // Another file may have been opened since.
        if self.index.abs_diff(index) <= 1 {
            self.images.insert(index, image);
        }
        self.read(&sender);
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
            self.read(sender);
        }
    }

    /// Reads the next file that is needed in the background, unless one is being read already.
    fn read(&mut self, sender: &ComponentSender<Self>) {
        if self.reading.is_some() {
            return;
        }
        let is_read = |index| self.images.contains_key(&index);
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
        let position = format!("{} of {}", self.index + 1, self.files.len());
        match ZonedDateTime::try_from(self.file().modified) {
            Ok(time) => format!("{position} · {}", time.strftime("%-d %b %Y")),
            // Too far off to be real.
            Err(_) => position,
        }
    }
}

/// The position of the file to read next: the one that is shown, and then the ones after and before it.
fn next_to_read(index: usize, count: usize, is_read: impl Fn(usize) -> bool) -> Option<usize> {
    [Some(index), index.checked_add(1), index.checked_sub(1)]
        .into_iter()
        .flatten()
        .find(|index| *index < count && !is_read(*index))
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
            _ => return glib::Propagation::Proceed,
        });
        glib::Propagation::Stop
    });
    keys
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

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
