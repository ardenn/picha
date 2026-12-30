//! The list of files in a source, which can be narrowed down to the new or the imported ones.

use std::{path::Path, time::SystemTime};

use adw::{glib, prelude::*};
use jiff::ZonedDateTime;
use picha_core::{database::Withheld, media::MediaKind, scan::MediaFile, source::SourceFile};
use relm4::{
    adw, gtk,
    typed_view::list::{RelmListItem, TypedListView},
};

use crate::{
    details::Selected,
    file_set::{FileSet, Filter, Listed, Marks},
    viewer,
};

pub struct SourceFiles {
    list: TypedListView<FileRow, gtk::MultiSelection>,
    /// The files, where done means imported.
    files: FileSet,
}

impl SourceFiles {
    pub fn new() -> Self {
        let files = FileSet::new();
        let mut list = TypedListView::<FileRow, gtk::MultiSelection>::new();
        let shows = files.predicate();
        list.add_filter(move |row| shows(&row.marks));
        Self { list, files }
    }

    pub fn view(&self) -> &gtk::ListView {
        &self.list.view
    }

    /// Calls `on_change` whenever other files are selected, or none. It can also be called without a change.
    pub fn connect_selected(&self, on_change: impl Fn() + Clone + 'static) {
        let model = &self.list.selection_model;
        model.connect_selection_changed({
            let on_change = on_change.clone();
            move |_, _, _| on_change()
        });
        // A selected file can also go away, which doesn't count as a change of the selection.
        model.connect_items_changed(move |_, _, _, _| on_change());
    }

    /// Calls `on_open` with the position of a file that is double-clicked, or when Enter is pressed on it.
    pub fn connect_open(&self, on_open: impl Fn(u32) + 'static) {
        self.list
            .view
            .connect_activate(move |_, position| on_open(position));
    }

    /// What the viewer has to show to start with the file at `position`: the files that the filter lets through.
    pub fn to_view(&self, position: u32) -> Option<viewer::Init> {
        let path = self.list.get_visible(position)?.borrow().file.path.clone();
        let files = (0..self.list.selection_model.n_items())
            .filter_map(|position| self.list.get_visible(position))
            .map(|row| row.borrow().file.clone());
        viewer::Init::new(files, &path)
    }

    /// As with `to_view`, for the file that is selected.
    pub fn selected_to_view(&self) -> Option<viewer::Init> {
        let positions = self.list.selection_model.selection();
        self.to_view((!positions.is_empty()).then(|| positions.minimum())?)
    }

    /// Selects the file with this path, if it is there, and scrolls to it.
    pub fn reveal(&self, path: &Path) {
        let position = (0..self.list.selection_model.n_items()).find(|position| {
            let row = self.list.get_visible(*position);
            row.is_some_and(|row| row.borrow().file.path == path)
        });
        if let Some(position) = position {
            self.list.selection_model.select_item(position, true);
            self.list
                .view
                .scroll_to(position, gtk::ListScrollFlags::NONE, None);
            self.list.view.grab_focus();
        }
    }

    pub fn has_selection(&self) -> bool {
        !self.list.selection_model.selection().is_empty()
    }

    pub fn selected(&self) -> Vec<Selected> {
        let positions = self.list.selection_model.selection();
        // The number of positions, which always fits as each is a `u32`.
        let count = u32::try_from(positions.size()).unwrap_or(u32::MAX);
        (0..count)
            .filter_map(|index| {
                let row = self.list.get_visible(positions.nth(index))?;
                let row = row.borrow();
                Some(Selected {
                    file: row.file.clone(),
                    is_done: row.marks.is_done.clone(),
                    is_matched: row.marks.is_matched.clone(),
                    withheld: row.marks.withheld.clone(),
                })
            })
            .collect()
    }

    pub fn unselect(&self) {
        self.list.selection_model.unselect_all();
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// How many files haven't been imported.
    pub fn new_files(&self) -> usize {
        self.files.new_files()
    }

    /// How many files weren't copied, as Immich has another version of them.
    pub fn uncopied_files(&self) -> usize {
        self.files.matched_files()
    }

    /// How many files the user chose not to import.
    pub fn declined_files(&self) -> usize {
        self.files.withheld_files()
    }

    pub fn filter(&self) -> Filter {
        self.files.filter()
    }

    /// Whether no file matches the filter.
    pub fn shows_nothing(&self) -> bool {
        self.list.selection_model.n_items() == 0
    }

    /// Chooses which files to show. This also moves out the ones that no longer match, as nothing else does.
    pub fn set_filter(&mut self, filter: Filter) {
        self.files.set_filter(filter);
        self.list.notify_filter_changed(0);
    }

    /// Goes back to the filter that a source opens with.
    pub fn reset_filter(&mut self) {
        self.set_filter(initial_filter(self.new_files()));
    }

    /// Moves out the files that no longer match the filter. If that leaves none, it goes on to `next`.
    pub fn settle(&mut self, next: Filter) {
        self.set_filter(self.filter());
        if self.shows_nothing() {
            self.set_filter(next);
        }
    }

    pub fn clear(&mut self) {
        self.show(Vec::new());
    }

    /// Shows these files instead. If they are the same ones, they keep their places, even if they no longer match.
    pub fn show(&mut self, listed: Vec<SourceFile>) {
        let listed = listed.into_iter().map(|listed| Listed {
            file: listed.file,
            is_done: listed.is_imported,
            is_matched: listed.is_uncopied,
            // Only matters once it is in the library.
            is_unlocated: false,
            withheld: listed.is_declined.then_some(Withheld::ByUser),
            // The list shows when each was modified.
            taken: None,
        });
        // Replacing the rows would scroll back to the top, so it is only done after a change.
        if self.files.replace(listed) {
            self.list.clear();
            self.list
                .extend_from_iter(self.files.iter().map(|(file, marks)| FileRow {
                    file: file.clone(),
                    marks: marks.clone(),
                }));
        }
    }

    pub fn files(&self) -> Vec<MediaFile> {
        self.files.iter().map(|(file, _)| file.clone()).collect()
    }

    /// Says what stands out about a video.
    pub fn set_label(&self, path: &Path, label: String) {
        self.files.set_label(path, label);
    }

    /// Labels a file as imported. It keeps its place until a filter is chosen.
    pub fn mark_imported(&mut self, path: &Path) {
        self.files.mark_done(path);
    }
}

/// The filter to start with, for a source with this many new files.
fn initial_filter(new: usize) -> Filter {
    if new > 0 { Filter::New } else { Filter::All }
}

/// A photo or video in the list.
struct FileRow {
    file: MediaFile,
    /// Done means imported.
    marks: Marks,
}

/// The widgets that show one file, and later on another.
struct FileRowWidgets {
    icon: gtk::Image,
    name: gtk::Label,
    /// Says what stands out about a video.
    special: gtk::Label,
    /// Says that the file is imported.
    mark: gtk::Image,
    /// Says that the user chose not to import it.
    declined: gtk::Image,
    /// Make `special` and the marks follow the file.
    bindings: Vec<glib::Binding>,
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
                // The height of a mark, so that rows without one are as high.
                set_height_request: 22,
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
                    set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                },

                #[name = "special"]
                gtk::Label {
                    set_valign: gtk::Align::Center,
                    // In `style.css`.
                    add_css_class: "special",
                },

                // Takes up the room that is left.
                gtk::Box {
                    set_hexpand: true,
                },

                #[name = "mark"]
                gtk::Image {
                    set_icon_name: Some("object-select-symbolic"),
                    set_tooltip_text: Some("Imported"),
                    // Both are in `style.css`.
                    add_css_class: "mark",
                    add_css_class: "done",
                },

                #[name = "declined"]
                gtk::Image {
                    set_icon_name: Some("media-playback-pause-symbolic"),
                    set_tooltip_text: Some("Not imported, as you chose"),
                    // Both are in `style.css`.
                    add_css_class: "mark",
                    add_css_class: "warning",
                },

                #[name = "modified"]
                gtk::Label {
                    // Lines the dates up, and with that the marks beside them, as each row is laid out by itself.
                    set_width_chars: 20,
                    set_xalign: 1.0,
                    add_css_class: "caption",
                    add_css_class: "dim-label",
                    add_css_class: "numeric",
                },

                #[name = "size"]
                gtk::Label {
                    // Lines the sizes up too.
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
            special,
            mark,
            declined,
            bindings: Vec::new(),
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
            .marks
            .is_done
            .bind_property("value", &widgets.mark, "visible");
        widgets.bindings.push(binding.sync_create().build());
        let binding = self
            .marks
            .withheld
            .bind_property("value", &widgets.declined, "visible")
            .transform_to(|_, reason: &str| Some(!reason.is_empty()));
        widgets.bindings.push(binding.sync_create().build());
        let label = &self.marks.label;
        let binding = label.bind_property("value", &widgets.special, "label");
        widgets.bindings.push(binding.sync_create().build());
        let binding = label
            .bind_property("value", &widgets.special, "visible")
            .transform_to(|_, label: &str| Some(!label.is_empty()));
        widgets.bindings.push(binding.sync_create().build());
    }

    /// Lets go of this file when it is scrolled away, before the widgets show another.
    fn unbind(&mut self, widgets: &mut FileRowWidgets, _root: &mut gtk::Box) {
        for binding in widgets.bindings.drain(..) {
            binding.unbind();
        }
    }
}

/// The date and time in the computer's time zone, or nothing if it is too far off to be real.
pub fn date(time: SystemTime) -> String {
    ZonedDateTime::try_from(time)
        .map_or_default(|time| time.strftime("%-d %b %Y, %H:%M").to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_at_the_new_files_if_there_are_any() {
        assert_eq!(initial_filter(1), Filter::New);
        assert_eq!(initial_filter(0), Filter::All);
    }
}
