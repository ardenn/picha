//! A dialog with everything a file says about itself.

use std::path::Path;

use adw::{glib, prelude::*};
use picha_core::{
    exiftool::Exiftool,
    metadata::{self, Tag},
};
use relm4::{adw, gtk};
use tracing::warn;

/// Opens the dialog over the window that `parent` is in, and fills it once the file has been read.
pub fn show(parent: &impl IsA<gtk::Widget>, exiftool: Exiftool, file: &Path) {
    relm4::view! {
        // Shown inside the window, over the rest of it.
        #[name = "dialog"]
        adw::Dialog {
            set_title: "All Tags",
            set_content_width: 560,
            set_content_height: 640,

            #[wrap(Some)]
            set_child = &adw::ToolbarView {
                add_top_bar = &adw::HeaderBar {
                    #[wrap(Some)]
                    set_title_widget = &adw::WindowTitle {
                        set_title: "All Tags",
                        set_subtitle: &file.file_name().unwrap_or_default().to_string_lossy(),
                    },
                },

                add_top_bar = &gtk::Box {
                    set_margin_start: 12,
                    set_margin_end: 12,
                    set_margin_bottom: 6,

                    // Waits a moment after each key before it reports a change.
                    #[name = "search"]
                    gtk::SearchEntry {
                        set_hexpand: true,
                        set_placeholder_text: Some("Search names and values"),
                    },
                },

                // Shows one of its children at a time.
                #[wrap(Some)]
                #[name = "stack"]
                set_content = &gtk::Stack {
                    add_child = &adw::Spinner {
                        set_size_request: (32, 32),
                        set_halign: gtk::Align::Center,
                    },
                    add_named[Some("message")] = &adw::StatusPage {
                        set_icon_name: Some("edit-find-symbolic"),
                        set_title: "No Tags Found",
                    },
                    // A scrolling page of `PreferencesGroup`s.
                    #[name = "page"]
                    add_named[Some("tags")] = &adw::PreferencesPage {},
                },
            },
        }
    }
    // Typing anywhere in the dialog searches.
    search.set_key_capture_widget(Some(&dialog));
    dialog.present(Some(parent));

    let file = file.to_owned();
    glib::spawn_future_local(async move {
        let tags = metadata::read_all(&exiftool, &file)
            .await
            .inspect_err(|error| warn!("no tags: {error:#}"))
            .unwrap_or_default();
        let groups = add_groups(&page, tags);
        let filter = move |search: &str| {
            let search = search.trim().to_lowercase();
            let mut has_any = false;
            for group in &groups {
                has_any |= group.filter(&search);
            }
            stack.set_visible_child_name(if has_any { "tags" } else { "message" });
        };
        filter(&search.text());
        search.connect_search_changed(move |search| filter(&search.text()));
    });
}

/// A group of tags on the page.
struct Group {
    widget: adw::PreferencesGroup,
    /// Each row, with what a search looks through.
    rows: Vec<(adw::ActionRow, String)>,
}

impl Group {
    /// Shows only the rows that match, and returns whether there are any.
    fn filter(&self, search: &str) -> bool {
        let mut has_any = false;
        for (row, text) in &self.rows {
            let matches = text.contains(search);
            row.set_visible(matches);
            has_any |= matches;
        }
        self.widget.set_visible(has_any);
        has_any
    }
}

fn add_groups(page: &adw::PreferencesPage, tags: Vec<Tag>) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    for tag in tags {
        let is_new = groups
            .last()
            .is_none_or(|group| group.widget.title() != tag.group);
        if is_new {
            let widget = adw::PreferencesGroup::builder().title(&tag.group).build();
            page.add(&widget);
            groups.push(Group {
                widget,
                rows: Vec::new(),
            });
        }
        // With this class, a row has a small title above the value.
        let row = adw::ActionRow::builder()
            // Otherwise an `&` or `<` would be taken for formatting.
            .use_markup(false)
            .title(&tag.name)
            .subtitle(&tag.value)
            .subtitle_selectable(true)
            .css_classes(["property"])
            .build();
        if let Some(group) = groups.last_mut() {
            group.widget.add(&row);
            let text = format!("{} {} {}", tag.group, tag.name, tag.value).to_lowercase();
            group.rows.push((row, text));
        }
    }
    groups
}
