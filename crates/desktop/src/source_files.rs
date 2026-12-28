//! The list of files in a source, which can be narrowed down to the new or the imported ones.

use std::{
    cell::Cell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    time::SystemTime,
};

use adw::{glib, prelude::*};
use jiff::ZonedDateTime;
use picha_core::{media::MediaKind, scan::MediaFile, source::SourceFile};
use relm4::{
    adw,
    binding::BoolBinding,
    gtk,
    typed_view::list::{RelmListItem, TypedListView},
};

/// Which files the list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    New,
    Imported,
}

impl Filter {
    /// The one to start with, for a source with this many new files.
    fn initial(new: usize) -> Self {
        if new > 0 { Self::New } else { Self::All }
    }

    /// The name of its button.
    pub fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::New => "new",
            Self::Imported => "imported",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::All, Self::New, Self::Imported]
            .into_iter()
            .find(|filter| filter.name() == name)
    }

    fn shows(self, is_imported: bool) -> bool {
        match self {
            Self::All => true,
            Self::New => !is_imported,
            Self::Imported => is_imported,
        }
    }
}

pub struct SourceFiles {
    list: TypedListView<FileRow, gtk::NoSelection>,
    files: Vec<MediaFile>,
    /// Whether each file has been imported. Changing one also changes its row.
    is_imported: HashMap<PathBuf, BoolBinding>,
    /// How many files haven't been imported.
    new: usize,
    /// Shared with the function that GTK calls for each file, to ask whether to show it.
    filter: Rc<Cell<Filter>>,
}

impl SourceFiles {
    pub fn new() -> Self {
        let filter = Rc::new(Cell::new(Filter::All));
        let mut list = TypedListView::<FileRow, gtk::NoSelection>::new();
        let shared = Rc::clone(&filter);
        list.add_filter(move |row| shared.get().shows(row.is_imported.value()));
        Self {
            list,
            files: Vec::new(),
            is_imported: HashMap::new(),
            new: 0,
            filter,
        }
    }

    pub fn view(&self) -> &gtk::ListView {
        &self.list.view
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// How many files haven't been imported.
    pub fn new_files(&self) -> usize {
        self.new
    }

    pub fn filter(&self) -> Filter {
        self.filter.get()
    }

    /// Whether no file matches the filter.
    pub fn shows_nothing(&self) -> bool {
        self.list.selection_model.n_items() == 0
    }

    /// Chooses which files to show. This also moves out the ones that no longer match, as nothing else does.
    pub fn set_filter(&mut self, filter: Filter) {
        self.filter.set(filter);
        // GTK can't tell that the answers have changed, so it has to be told to ask again.
        self.list.notify_filter_changed(0);
    }

    /// Goes back to the filter that a source opens with.
    pub fn reset_filter(&mut self) {
        self.set_filter(Filter::initial(self.new));
    }

    pub fn clear(&mut self) {
        self.show(Vec::new());
    }

    /// Shows these files instead. If they are the same ones, they keep their places, even if they no longer match.
    pub fn show(&mut self, listed: Vec<SourceFile>) {
        let mut files = Vec::with_capacity(listed.len());
        let mut is_imported = HashMap::with_capacity(listed.len());
        self.new = 0;
        for listed in listed {
            let path = &listed.file.path;
            // The rows on screen follow the values they already have, so those are kept.
            let value = self.is_imported.remove(path).unwrap_or_default();
            value.set_value(listed.is_imported);
            is_imported.insert(path.clone(), value);
            self.new += usize::from(!listed.is_imported);
            files.push(listed.file);
        }
        self.is_imported = is_imported;
        // Replacing the rows would scroll back to the top, so it is only done after a change.
        if self.files == files {
            return;
        }
        self.list.clear();
        self.list.extend_from_iter(files.iter().map(|file| FileRow {
            file: file.clone(),
            is_imported: self.is_imported[&file.path].clone(),
        }));
        self.files = files;
    }

    /// Labels a file as imported. It keeps its place until a filter is chosen.
    pub fn mark_imported(&mut self, path: &Path) {
        if let Some(is_imported) = self.is_imported.get(path)
            && !is_imported.value()
        {
            is_imported.set_value(true);
            self.new -= 1;
        }
    }
}

/// A photo or video in the list.
struct FileRow {
    file: MediaFile,
    is_imported: BoolBinding,
}

/// The widgets that show one file, and later on another.
struct FileRowWidgets {
    icon: gtk::Image,
    name: gtk::Label,
    /// Says that the file is imported.
    badge: gtk::Label,
    /// Makes `badge` follow the file.
    badge_binding: Option<glib::Binding>,
    modified: gtk::Label,
    size: gtk::Label,
}

impl RelmListItem for FileRow {
    type Root = gtk::Box;
    type Widgets = FileRowWidgets;

    /// Makes the widgets, before it is known what they will show.
    fn setup(_item: &gtk::ListItem) -> (gtk::Box, FileRowWidgets) {
        relm4::view! {
            root = gtk::Box {
                set_spacing: 12,
                set_margin_top: 8,
                set_margin_bottom: 8,
                set_margin_start: 6,
                set_margin_end: 6,

                #[name = "icon"]
                gtk::Image {
                    add_css_class: "dim-label",
                },

                #[name = "name"]
                gtk::Label {
                    set_xalign: 0.0,
                    set_hexpand: true,
                    set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                },

                #[name = "badge"]
                gtk::Label {
                    set_label: "Imported",
                    // Both are in `style.css`.
                    add_css_class: "badge",
                    add_css_class: "done",
                },

                #[name = "modified"]
                gtk::Label {
                    add_css_class: "caption",
                    add_css_class: "dim-label",
                    add_css_class: "numeric",
                },

                #[name = "size"]
                gtk::Label {
                    // Lines the sizes up, as each row is laid out by itself.
                    set_width_chars: 9,
                    set_xalign: 1.0,
                    add_css_class: "caption",
                    add_css_class: "dim-label",
                    add_css_class: "numeric",
                },
            }
        }
        let widgets = FileRowWidgets {
            icon,
            name,
            badge,
            badge_binding: None,
            modified,
            size,
        };
        (root, widgets)
    }

    /// Makes the widgets show this file. Happens again and again while scrolling, so it has to be quick.
    fn bind(&mut self, widgets: &mut FileRowWidgets, _root: &mut gtk::Box) {
        let icon = match self.file.kind {
            MediaKind::Video => "video-x-generic-symbolic",
            MediaKind::Photo | MediaKind::Raw | MediaKind::Sidecar => "image-x-generic-symbolic",
        };
        widgets.icon.set_icon_name(Some(icon));
        let name = self.file.path.file_name().unwrap_or_default();
        widgets.name.set_label(&name.to_string_lossy());
        widgets.modified.set_label(&date(self.file.modified));
        widgets.size.set_label(&glib::format_size(self.file.size));

        // Copies the value now, and again each time it changes.
        let binding = self
            .is_imported
            .bind_property("value", &widgets.badge, "visible");
        widgets.badge_binding = Some(binding.sync_create().build());
    }

    /// Lets go of this file when it is scrolled away, before the widgets show another.
    fn unbind(&mut self, widgets: &mut FileRowWidgets, _root: &mut gtk::Box) {
        if let Some(binding) = widgets.badge_binding.take() {
            binding.unbind();
        }
    }
}

/// The date and time in the computer's time zone, or nothing if it is too far off to be real.
fn date(time: SystemTime) -> String {
    ZonedDateTime::try_from(time)
        .map(|time| time.strftime("%-d %b %Y, %H:%M").to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_at_the_new_files_if_there_are_any() {
        assert_eq!(Filter::initial(1), Filter::New);
        assert_eq!(Filter::initial(0), Filter::All);
    }

    #[test]
    fn shows_the_files_that_match() {
        let shows = |filter: Filter| (filter.shows(false), filter.shows(true));
        assert_eq!(shows(Filter::All), (true, true));
        assert_eq!(shows(Filter::New), (true, false));
        assert_eq!(shows(Filter::Imported), (false, true));
    }

    #[test]
    fn finds_a_filter_by_its_name() {
        for filter in [Filter::All, Filter::New, Filter::Imported] {
            assert_eq!(Filter::from_name(filter.name()), Some(filter));
        }
        assert_eq!(Filter::from_name("other"), None);
    }
}
