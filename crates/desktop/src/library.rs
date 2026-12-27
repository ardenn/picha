//! The grid of photos in the import folder.

use std::path::PathBuf;

use adw::prelude::*;
use picha_core::{library, media::MediaKind, scan::MediaFile};
use relm4::{
    Component, ComponentParts, ComponentSender, RelmWidgetExt, adw, gtk,
    typed_view::grid::{RelmGridItem, TypedGridView},
};

/// The width and height of the space for each photo, in pixels before any scaling of the screen.
const TILE_SIZE: i32 = 200;

pub struct Library {
    /// The folder that is shown, or is being read. `None` until the first one is given.
    folder: Option<PathBuf>,
    /// `None` until a folder has been read.
    files: Option<Vec<MediaFile>>,
    grid: TypedGridView<Tile, gtk::NoSelection>,
}

#[derive(Debug)]
pub enum Input {
    /// Show what is in this folder now.
    Load(PathBuf),
}

#[derive(Debug)]
pub enum CommandOutput {
    /// What was found in a folder.
    Loaded {
        folder: PathBuf,
        files: Vec<MediaFile>,
    },
}

#[relm4::component(pub)]
impl Component for Library {
    type Init = ();
    type Input = Input;
    type Output = ();
    type CommandOutput = CommandOutput;

    view! {
        adw::ToolbarView {
            add_top_bar = &adw::HeaderBar {
                // A title with a smaller line below it.
                #[wrap(Some)]
                set_title_widget = &adw::WindowTitle {
                    set_title: "Photos",
                    #[watch]
                    set_subtitle: &model.count(),
                },
            },

            gtk::Box {
                adw::StatusPage {
                    set_icon_name: Some("image-x-generic-symbolic"),
                    set_title: "Nothing Here Yet",
                    set_description: Some("Photos and videos appear here once you have imported them."),
                    set_hexpand: true,
                    #[watch]
                    set_visible: model.found_nothing(),
                },

                gtk::ScrolledWindow {
                    set_hexpand: true,
                    set_vexpand: true,
                    #[watch]
                    set_visible: !model.found_nothing(),

                    // Only has widgets for the items on screen and just outside it, and reuses them when scrolling.
                    #[local_ref]
                    grid -> gtk::GridView {
                        set_margin_all: 6,
                        // As many as fit, up to this many.
                        set_max_columns: 30,
                    },
                },
            },
        }
    }

    fn init(
        (): Self::Init,
        root: Self::Root,
        _sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = Library {
            folder: None,
            files: None,
            grid: TypedGridView::new(),
        };
        let grid = &model.grid.view;
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::Load(folder) => {
                self.folder = Some(folder.clone());
                sender.spawn_oneshot_command(move || {
                    let files = library::list(&folder);
                    CommandOutput::Loaded { folder, files }
                });
            }
        }
    }

    fn update_cmd(
        &mut self,
        output: CommandOutput,
        _sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        match output {
            // It can be about a folder that has been replaced since.
            CommandOutput::Loaded { folder, files } if self.folder.as_ref() == Some(&folder) => {
                self.show(files);
            }
            CommandOutput::Loaded { .. } => {}
        }
    }
}

impl Library {
    fn show(&mut self, files: Vec<MediaFile>) {
        // Replacing the tiles would scroll back to the top, so it is only done after a change.
        if self.files.as_ref() == Some(&files) {
            return;
        }
        self.grid.clear();
        self.grid.extend_from_iter(files.iter().cloned().map(Tile));
        self.files = Some(files);
    }

    /// Whether the folder has been read and has nothing in it. While it is still being read, this is `false`.
    fn found_nothing(&self) -> bool {
        self.files.as_ref().is_some_and(Vec::is_empty)
    }

    fn count(&self) -> String {
        match self.files.as_deref() {
            None | Some([]) => String::new(),
            Some([_]) => "1 item".to_owned(),
            Some(files) => format!("{} items", files.len()),
        }
    }
}

/// A photo or video in the grid.
struct Tile(MediaFile);

/// The widgets that show one tile, and later on another.
struct TileWidgets {
    image: gtk::Image,
    name: gtk::Label,
}

impl RelmGridItem for Tile {
    type Root = gtk::Box;
    type Widgets = TileWidgets;

    /// Makes the widgets, before it is known what they will show.
    fn setup(_item: &gtk::ListItem) -> (gtk::Box, TileWidgets) {
        relm4::view! {
            root = gtk::Box {
                set_orientation: gtk::Orientation::Vertical,
                set_spacing: 6,
                set_margin_all: 6,

                #[name = "image"]
                gtk::Image {
                    set_pixel_size: 48,
                    set_size_request: (TILE_SIZE, TILE_SIZE),
                    set_halign: gtk::Align::Center,
                    add_css_class: "card",
                    add_css_class: "dim-label",
                },

                #[name = "name"]
                gtk::Label {
                    set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                    // Otherwise a long name would make every column wider.
                    set_max_width_chars: 1,
                    set_hexpand: true,
                    add_css_class: "caption",
                },
            }
        }
        (root, TileWidgets { image, name })
    }

    /// Makes the widgets show this tile. Happens again and again while scrolling, so it has to be quick.
    fn bind(&mut self, widgets: &mut TileWidgets, _root: &mut gtk::Box) {
        let icon = match self.0.kind {
            MediaKind::Video => "video-x-generic-symbolic",
            MediaKind::Photo | MediaKind::Raw | MediaKind::Sidecar => "image-x-generic-symbolic",
        };
        widgets.image.set_icon_name(Some(icon));
        let name = self.0.path.file_name().unwrap_or_default();
        widgets.name.set_label(&name.to_string_lossy());
    }
}
