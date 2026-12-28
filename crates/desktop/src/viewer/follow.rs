//! What the map beside a video shows: the whole track, or once the user zooms in, the place where the camera is.

use std::{cell::Cell, rc::Rc};

use adw::glib;
use picha_core::metadata::Position;
use relm4::{adw, gtk};
use shumate::prelude::*;

use crate::geotag::map::{BUILDINGS, bounds, fit};

/// Zoom levels that differ less than this are the same.
const SAME_ZOOM: f64 = 0.01;

pub struct Follow {
    /// Chosen while the map follows the camera. Hidden while it shows the whole track.
    pub button: gtk::ToggleButton,
    map: shumate::Map,
    viewport: shumate::Viewport,
    /// The south-west and the north-east of the track.
    corners: Cell<Option<(Position, Position)>>,
    /// The zoom level that shows the whole track.
    whole_zoom: Cell<f64>,
    /// Where the camera is.
    here: Cell<Option<Position>>,
    /// The place and the zoom level that this last left the map at. If it is elsewhere, the user has moved it.
    view: Cell<Option<(Position, f64)>>,
}

impl Follow {
    pub fn new(map: &shumate::Map, viewport: &shumate::Viewport) -> Rc<Self> {
        let button = gtk::ToggleButton::builder()
            .icon_name("find-location-symbolic")
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .margin_start(6)
            .margin_top(6)
            .css_classes(["osd", "follow"])
            .focus_on_click(false)
            .visible(false)
            .build();
        button.connect_active_notify(|button| {
            button.set_tooltip_text(Some(if button.is_active() {
                "Show the Whole Track"
            } else {
                "Follow the Camera"
            }));
        });
        let follow = Rc::new(Self {
            button,
            map: map.clone(),
            viewport: viewport.clone(),
            corners: Cell::default(),
            whole_zoom: Cell::default(),
            here: Cell::default(),
            view: Cell::default(),
        });
        // Unlike `toggled`, this is only about the user.
        follow.button.connect_clicked({
            let follow = Rc::downgrade(&follow);
            move |button| {
                if let Some(follow) = follow.upgrade() {
                    if button.is_active() && follow.is_close() {
                        follow.centre_on_camera();
                    } else {
                        follow.show_whole();
                    }
                }
            }
        });
        viewport.connect_zoom_level_notify({
            let follow = Rc::downgrade(&follow);
            move |_| {
                let follow = follow.clone();
                // The map still has to move to where the pointer is.
                glib::idle_add_local_once(move || {
                    if let Some(follow) = follow.upgrade() {
                        follow.zoomed();
                    }
                });
            }
        });
        follow
    }

    /// Shows this track as a whole. The map has to have a size by now.
    pub fn start(&self, track: &[Position]) {
        self.corners.set(bounds(track));
        self.show_whole();
    }

    /// There is no track any more.
    pub fn stop(&self) {
        self.corners.set(None);
        self.here.set(None);
        self.hide_button();
    }

    /// The camera is here now.
    pub fn move_to(&self, here: Position) {
        self.here.set(Some(here));
        if self.corners.get().is_none() {
            return;
        }
        let zoom = self.viewport.zoom_level();
        let is_moved = self.view.get().is_some_and(|(centre, last)| {
            // Zooming in on the pointer moves the map too, but doesn't mean that the user wants to look elsewhere.
            centre != self.centre() && (zoom - last).abs() < SAME_ZOOM
        });
        if is_moved {
            self.button.set_active(false);
            // It is the way back.
            self.button.set_visible(true);
        } else if self.button.is_active() {
            self.centre_on_camera();
        }
    }

    /// The zoom level has changed, by the user or by this.
    fn zoomed(&self) {
        let Some((low, high)) = self.corners.get() else {
            return;
        };
        if self.is_close() {
            if !self.button.is_visible() {
                self.button.set_visible(true);
                self.button.set_active(true);
            }
            if self.button.is_active() {
                self.centre_on_camera();
            }
        } else if self.button.is_active() {
            self.hide_button();
            self.centre_on(Position {
                latitude: f64::midpoint(low.latitude, high.latitude),
                longitude: f64::midpoint(low.longitude, high.longitude),
            });
        }
    }

    /// Whether the map is too close to show the whole track.
    fn is_close(&self) -> bool {
        self.viewport.zoom_level() > self.whole_zoom.get() + SAME_ZOOM
    }

    fn show_whole(&self) {
        self.hide_button();
        if let Some((low, high)) = self.corners.get() {
            // Many videos stay within a few metres.
            fit(&self.map, &[low, high], BUILDINGS);
            self.whole_zoom.set(self.viewport.zoom_level());
            self.remember_view();
        }
    }

    fn hide_button(&self) {
        self.button.set_active(false);
        self.button.set_visible(false);
    }

    fn centre_on_camera(&self) {
        if let Some(here) = self.here.get() {
            self.centre_on(here);
        }
    }

    fn centre_on(&self, place: Position) {
        self.viewport.set_location(place.latitude, place.longitude);
        self.remember_view();
    }

    /// Reads it back, as the map can have changed it a little.
    fn remember_view(&self) {
        let view = (self.centre(), self.viewport.zoom_level());
        self.view.set(Some(view));
    }

    fn centre(&self) -> Position {
        Position {
            latitude: self.viewport.latitude(),
            longitude: self.viewport.longitude(),
        }
    }
}
