//! The grid of photos in the import folder.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use adw::{glib, prelude::*};
use picha_core::{ServerId, database::Database, library, media::MediaKind, scan::MediaFile};
use relm4::{
    Component, ComponentParts, ComponentSender, RelmWidgetExt, adw,
    binding::BoolBinding,
    gtk,
    typed_view::grid::{RelmGridItem, TypedGridView},
};
use tracing::debug;

use crate::{progress::Activity, thumbnails::Thumbnails};

/// The width and height of the space for each photo, in pixels before any scaling of the screen.
const TILE_SIZE: i32 = 140;

pub struct Library {
    /// The folder that is shown, or is being read. `None` until the first one is given.
    folder: Option<PathBuf>,
    /// The server that the badges are about.
    server: Option<ServerId>,
    /// `None` until a folder has been read.
    files: Option<Vec<MediaFile>>,
    grid: TypedGridView<Tile, gtk::NoSelection>,
    /// Whether each file is in Immich. Changing one also changes its tile.
    badges: HashMap<PathBuf, BoolBinding>,
    thumbnails: Thumbnails,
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
}

#[derive(Debug)]
pub enum Output {
    /// Upload what isn't in Immich yet.
    Sync,
    /// Stop the sync that is running.
    Cancel,
}

#[derive(Debug)]
pub enum CommandOutput {
    /// What was found in a folder.
    Loaded {
        folder: PathBuf,
        server: Option<ServerId>,
        files: Vec<ListedFile>,
    },
}

/// A file in the folder, and whether the server has it.
#[derive(Debug)]
pub struct ListedFile {
    file: MediaFile,
    is_in_immich: bool,
}

#[relm4::component(pub)]
impl Component for Library {
    type Init = ();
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

                pack_end = &gtk::Button {
                    set_label: "Sync",
                    set_tooltip_text: Some("Upload what Immich doesn't have yet"),
                    add_css_class: "suggested-action",
                    #[watch]
                    set_visible: !model.activity.is_here(),
                    #[watch]
                    set_sensitive: model.can_sync,
                    connect_clicked[sender] => move |_| {
                        // Only fails if the window has been closed.
                        let _ = sender.output(Output::Sync);
                    },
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

            add_top_bar = &gtk::ProgressBar {
                // Makes it thin, without rounded ends.
                add_css_class: "osd",
                #[watch]
                set_visible: model.activity.is_here(),
                #[watch]
                set_fraction: model.activity.fraction(),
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

                #[name = "scroller"]
                gtk::ScrolledWindow {
                    set_hexpand: true,
                    set_vexpand: true,
                    #[watch]
                    set_visible: !model.found_nothing(),

                    // Only has widgets for the items on screen and just outside it, and reuses them when scrolling.
                    #[local_ref]
                    grid -> gtk::GridView {
                        set_margin_all: 6,
                        // As many as fit, up to this many. GTK prepares about 30 rows of this length, however many fit,
                        // so a higher limit uses more memory.
                        set_max_columns: 14,
                    },
                },
            },
        }
    }

    fn init(
        (): Self::Init,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let model = Library {
            folder: None,
            server: None,
            files: None,
            grid: TypedGridView::new(),
            badges: HashMap::new(),
            thumbnails: Thumbnails::new(),
            can_sync: false,
            activity: Activity::Idle,
        };
        let grid = &model.grid.view;
        let widgets = view_output!();
        // How far the grid is scrolled.
        let adjustment = widgets.scroller.vadjustment();
        let thumbnails = model.thumbnails.clone();
        let items = grid.model();
        adjustment.connect_value_changed(move |adjustment| {
            let count = items.as_ref().map_or(0, ListModelExt::n_items);
            let middle = adjustment.value() + adjustment.page_size() / 2.0;
            thumbnails.set_middle(position_at(middle / adjustment.upper(), count));
        });
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::Show { can_sync, activity } => {
                self.can_sync = can_sync;
                self.activity = activity;
            }
            Input::Load { folder, server } => {
                self.folder = Some(folder.clone());
                self.server.clone_from(&server);
                sender.spawn_oneshot_command(move || {
                    let files = list(&folder, server.as_ref());
                    CommandOutput::Loaded {
                        folder,
                        server,
                        files,
                    }
                });
            }
            Input::InImmich(path) => {
                if let Some(badge) = self.badges.get(&path) {
                    badge.set_value(true);
                }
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
            // It can be about a folder or server that has been replaced since.
            CommandOutput::Loaded {
                folder,
                server,
                files,
            } if self.folder.as_ref() == Some(&folder) && self.server == server => {
                self.show(&folder, files);
            }
            CommandOutput::Loaded { .. } => {}
        }
    }
}

impl Library {
    fn show(&mut self, folder: &Path, listed: Vec<ListedFile>) {
        let mut files = Vec::with_capacity(listed.len());
        let mut badges = HashMap::with_capacity(listed.len());
        for ListedFile { file, is_in_immich } in listed {
            // The tiles on screen follow the badges they already have, so those are kept.
            let badge = self.badges.remove(&file.path).unwrap_or_default();
            badge.set_value(is_in_immich);
            badges.insert(file.path.clone(), badge);
            files.push(file);
        }
        self.badges = badges;
        // Replacing the tiles would scroll back to the top, so it is only done after a change.
        if self.files.as_ref() == Some(&files) {
            return;
        }
        debug!("showing {} files in {}", files.len(), folder.display());
        self.grid.clear();
        let folder: Rc<Path> = folder.into();
        self.grid.extend_from_iter(files.iter().map(|file| Tile {
            file: file.clone(),
            folder: Rc::clone(&folder),
            is_in_immich: self.badges[&file.path].clone(),
            thumbnails: self.thumbnails.clone(),
        }));
        self.files = Some(files);
    }

    /// Whether the folder has been read and has nothing in it. While it is still being read, this is `false`.
    fn found_nothing(&self) -> bool {
        self.files.as_ref().is_some_and(Vec::is_empty)
    }

    /// What the sync is doing, or else how many files there are.
    fn subtitle(&self) -> String {
        if let Some(status) = self.activity.status() {
            return status.to_owned();
        }
        match self.files.as_deref() {
            None | Some([]) => String::new(),
            Some([_]) => "1 item".to_owned(),
            Some(files) => format!("{} items", files.len()),
        }
    }
}

/// Lists what is in `folder`, and looks up which of it is in Immich.
fn list(folder: &Path, server: Option<&ServerId>) -> Vec<ListedFile> {
    // The window reports a problem with the database when it reads the sources. Until then there are just no badges.
    let database = Database::open_default().ok();
    let is_in_immich = |file: &MediaFile| {
        let (Some(database), Some(server)) = (&database, server) else {
            return false;
        };
        database.is_uploaded(server, folder, file).unwrap_or(false)
    };
    library::list(folder)
        .into_iter()
        .map(|file| ListedFile {
            is_in_immich: is_in_immich(&file),
            file,
        })
        .collect()
}

/// Returns the position of the item that is this far down the grid, where 0 is the top and 1 is the bottom.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to between 0 and `count`"
)]
fn position_at(fraction: f64, count: u32) -> u32 {
    (fraction.clamp(0.0, 1.0) * f64::from(count)) as u32
}

/// A photo or video in the grid.
struct Tile {
    file: MediaFile,
    /// The import folder.
    folder: Rc<Path>,
    is_in_immich: BoolBinding,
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
    badge: gtk::Label,
    /// Makes `badge` follow the tile.
    badge_binding: Option<glib::Binding>,
    name: gtk::Label,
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
                set_spacing: 6,
                set_margin_all: 6,

                // Draws widgets on top of its child, which decides the size.
                gtk::Overlay {
                    set_halign: gtk::Align::Center,
                    // Rounds the corners of what is inside too.
                    set_overflow: gtk::Overflow::Hidden,
                    add_css_class: "card",

                    #[name = "icon"]
                    gtk::Image {
                        set_pixel_size: 32,
                        set_size_request: (TILE_SIZE, TILE_SIZE),
                        add_css_class: "dim-label",
                    },

                    #[name = "picture"]
                    add_overlay = &gtk::Picture {
                        // Shows the whole photo, and doesn't enlarge a small one.
                        set_content_fit: gtk::ContentFit::ScaleDown,
                    },

                    #[name = "badge"]
                    add_overlay = &gtk::Label {
                        set_label: "In Immich",
                        set_halign: gtk::Align::End,
                        set_valign: gtk::Align::Start,
                        set_margin_all: 6,
                        // Both are in `style.css`.
                        add_css_class: "badge",
                        add_css_class: "in-immich",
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
            }
        }
        let widgets = TileWidgets {
            item: item.clone(),
            icon,
            picture,
            badge,
            badge_binding: None,
            name,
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
        let binding = self
            .is_in_immich
            .bind_property("value", &widgets.badge, "visible");
        widgets.badge_binding = Some(binding.sync_create().build());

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
        if let Some(binding) = widgets.badge_binding.take() {
            binding.unbind();
        }
        widgets.picture.set_paintable(gtk::gdk::Paintable::NONE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_position_from_how_far_down_it_is() {
        assert_eq!(position_at(0.5, 100), 50);
        assert_eq!(position_at(2.0, 100), 100);
        // Before the grid has a height.
        assert_eq!(position_at(f64::NAN, 0), 0);
    }
}
