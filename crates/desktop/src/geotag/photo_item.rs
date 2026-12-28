//! A photo in the list on the page.

use std::{path::Path, rc::Rc};

use adw::{glib, prelude::*};
use picha_core::scan::MediaFile;
use relm4::{
    RelmWidgetExt, adw,
    binding::{Binding, StringBinding},
    gtk,
    typed_view::list::RelmListItem,
};

use crate::thumbnails::Thumbnails;

pub struct PhotoItem {
    pub file: MediaFile,
    /// The import folder.
    pub folder: Rc<Path>,
    pub thumbnails: Thumbnails,
    /// When it was taken, after the correction.
    pub time: StringBinding,
    /// Where it goes, in a few words.
    pub badge: StringBinding,
}

pub struct PhotoWidgets {
    item: gtk::ListItem,
    picture: gtk::Picture,
    name: gtk::Label,
    time: gtk::Label,
    badge: gtk::Label,
    /// Make the labels follow the photo.
    bindings: Vec<glib::Binding>,
    /// Waits for the thumbnail.
    waiting: Option<glib::JoinHandle<()>>,
}

impl RelmListItem for PhotoItem {
    type Root = gtk::Box;
    type Widgets = PhotoWidgets;

    fn setup(item: &gtk::ListItem) -> (gtk::Box, PhotoWidgets) {
        relm4::view! {
            root = gtk::Box {
                set_spacing: 12,
                set_margin_vertical: 4,

                #[name = "picture"]
                gtk::Picture {
                    set_size_request: (44, 32),
                    // Rounds the corners.
                    set_overflow: gtk::Overflow::Hidden,
                    add_css_class: "card",
                    // Fills the space, cutting off what doesn't fit.
                    set_content_fit: gtk::ContentFit::Cover,
                },

                gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,
                    set_hexpand: true,

                    #[name = "name"]
                    gtk::Label {
                        set_xalign: 0.0,
                        set_ellipsize: gtk::pango::EllipsizeMode::Middle,
                    },
                    #[name = "time"]
                    gtk::Label {
                        set_xalign: 0.0,
                        set_ellipsize: gtk::pango::EllipsizeMode::End,
                        add_css_class: "caption",
                        add_css_class: "dim-label",
                        add_css_class: "numeric",
                    },
                },

                #[name = "badge"]
                gtk::Label {
                    set_valign: gtk::Align::Center,
                },
            }
        }
        let widgets = PhotoWidgets {
            item: item.clone(),
            picture,
            name,
            time,
            badge,
            bindings: Vec::new(),
            waiting: None,
        };
        (root, widgets)
    }

    fn bind(&mut self, widgets: &mut PhotoWidgets, _root: &mut gtk::Box) {
        let name = self.file.path.file_name().unwrap_or_default();
        widgets.name.set_label(&name.to_string_lossy());
        let follow = |binding: &StringBinding, label: &gtk::Label| {
            binding
                .bind_property(StringBinding::property_name(), label, "label")
                .sync_create()
                .build()
        };
        let colour = self
            .badge
            .bind_property(
                StringBinding::property_name(),
                &widgets.badge,
                "css-classes",
            )
            .transform_to(|_, text: String| Some(vec!["badge".to_owned(), class(&text).to_owned()]))
            .sync_create()
            .build();
        widgets.bindings = vec![
            follow(&self.time, &widgets.time),
            follow(&self.badge, &widgets.badge),
            colour,
        ];

        let position = widgets.item.position();
        let receiver = self.thumbnails.request(&self.folder, &self.file, position);
        let picture = widgets.picture.clone();
        widgets.waiting = Some(glib::spawn_future_local(async move {
            if let Ok(texture) = receiver.await {
                picture.set_paintable(Some(&texture));
            }
        }));
    }

    fn unbind(&mut self, widgets: &mut PhotoWidgets, _root: &mut gtk::Box) {
        if let Some(waiting) = widgets.waiting.take() {
            // Drops the receiver, which withdraws the request.
            waiting.abort();
        }
        for binding in widgets.bindings.drain(..) {
            binding.unbind();
        }
        widgets.picture.set_paintable(adw::gdk::Paintable::NONE);
    }
}

/// The class in `style.css` for a badge with this text.
fn class(badge: &str) -> &'static str {
    match badge.split(' ').next() {
        Some("Exact" | "Placed" | "Has" | "From") => "good",
        Some("Interpolated") => "fair",
        _ => "bad",
    }
}
