//! The map beside a video, with where it was filmed and where the camera is at the moment.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use adw::glib;
use picha_core::metadata::Position;
use picha_telemetry::GpsPoint;
use relm4::{adw, gtk};
use shumate::prelude::*;

use super::{follow::Follow, route::Route};
use crate::geotag::map::{is_click, new_map};

/// How far from the track a click can be, in pixels.
const NEAR: f64 = 40.0;

/// How far reading the telemetry of a video has come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Reading,
    Read,
    Failed,
}

pub struct TrackMap {
    pub widget: gtk::Overlay,
    map: shumate::Map,
    route: Route,
    markers: shumate::MarkerLayer,
    marker: shumate::Marker,
    /// Says why there is no track.
    empty: gtk::Label,
    /// Shows that the track is being read.
    reading: gtk::Box,
    follow: Rc<Follow>,
    points: Rc<RefCell<Vec<GpsPoint>>>,
}

impl TrackMap {
    /// Calls `on_seek` with a time in seconds when the user clicks on the track.
    pub fn new(on_seek: impl Fn(f64) + 'static) -> Self {
        let simple = new_map();
        let map = simple.map().expect("a simple map has a map");
        let viewport = simple.viewport().expect("a simple map has a viewport");
        let markers = shumate::MarkerLayer::new(&viewport);
        simple.add_overlay_layer(&markers);
        let route = Route::new(&map, &viewport, &markers);
        let marker = shumate::Marker::new();
        let dot = gtk::Label::new(None);
        // In `style.css`.
        dot.add_css_class("pin");
        marker.set_child(Some(&dot));

        let empty = gtk::Label::builder()
            .visible(false)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .css_classes(["map-card"])
            .build();
        let reading = gtk::Box::builder()
            .spacing(8)
            .visible(false)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .css_classes(["map-card", "appears-late"])
            .build();
        // Turns for as long as it is there.
        reading.append(&adw::Spinner::new());
        reading.append(&gtk::Label::new(Some("Reading GPS…")));
        let widget = gtk::Overlay::builder()
            .child(&simple)
            // Rounds the corners of the map too.
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["track-map"])
            .width_request(260)
            .build();
        widget.add_overlay(&empty);
        widget.add_overlay(&reading);
        let follow = Follow::new(&map, &viewport);
        widget.add_overlay(&follow.button);
        let points = Rc::default();
        follow_clicks(&map, &viewport, &points, on_seek);
        Self {
            widget,
            map,
            route,
            markers,
            marker,
            empty,
            reading,
            follow,
            points,
        }
    }

    /// Shows this track, from the start. If it is empty, it says why.
    pub fn show(&mut self, stretches: &[Vec<GpsPoint>], progress: Progress) {
        let points = stretches.concat();
        self.route.show(stretches);
        self.markers.remove_all();
        self.empty.set_label(match progress {
            Progress::Failed => "The telemetry can’t be read",
            Progress::Reading | Progress::Read => "No GPS in this video",
        });
        self.empty
            .set_visible(progress != Progress::Reading && points.is_empty());
        self.reading.set_visible(progress == Progress::Reading);
        self.follow.stop();
        let follow = Rc::clone(&self.follow);
        let positions: Vec<_> = points.iter().map(position).collect();
        // The map has no size until it is first shown, and how far to zoom in depends on that.
        self.map.add_tick_callback(move |map, _| {
            if map.width() == 0 {
                return glib::ControlFlow::Continue;
            }
            follow.start(&positions);
            glib::ControlFlow::Break
        });
        if !points.is_empty() {
            self.markers.add_marker(&self.marker);
        }
        self.points.replace(points);
        self.set_position(0.0);
    }

    /// Moves the marker to where the camera was at this time, in seconds.
    pub fn set_position(&self, time: f64) {
        let points = self.points.borrow();
        let passed = points.partition_point(|point| point.video_time.as_secs_f64() <= time);
        // In a gap, that is the last place that is known.
        if let Some(point) = points.get(passed.saturating_sub(1)) {
            self.marker.set_location(point.latitude, point.longitude);
            self.route.move_to(point);
            self.follow.move_to(position(point));
        }
    }
}

fn position(point: &GpsPoint) -> Position {
    Position {
        latitude: point.latitude,
        longitude: point.longitude,
    }
}

fn follow_clicks(
    map: &shumate::Map,
    viewport: &shumate::Viewport,
    points: &Rc<RefCell<Vec<GpsPoint>>>,
    on_seek: impl Fn(f64) + 'static,
) {
    let gesture = gtk::GestureClick::new();
    // Dragging the map also ends with the button being released.
    let pressed: Rc<Cell<(f64, f64)>> = Rc::default();
    gesture.connect_pressed({
        let pressed = Rc::clone(&pressed);
        move |_, _, x, y| pressed.set((x, y))
    });
    let (weak, viewport, points) = (map.downgrade(), viewport.clone(), Rc::clone(points));
    gesture.connect_released(move |_, _, x, y| {
        let (from_x, from_y) = pressed.get();
        let Some(map) = weak.upgrade().filter(|_| is_click(x - from_x, y - from_y)) else {
            return;
        };
        let away = |point: &GpsPoint| {
            let (at_x, at_y) =
                viewport.location_to_widget_coords(&map, point.latitude, point.longitude);
            (at_x - x).hypot(at_y - y)
        };
        let nearest = points
            .borrow()
            .iter()
            .map(|point| (away(point), point.video_time.as_secs_f64()))
            .min_by(|(a, _), (b, _)| a.total_cmp(b));
        if let Some((_, time)) = nearest.filter(|(away, _)| *away <= NEAR) {
            on_seek(time);
        }
    });
    map.add_controller(gesture);
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use picha_telemetry::Fix;

    use super::*;

    /// A ride to the north at 10 m/s, with a point for each second.
    fn ride(seconds: u32) -> Vec<GpsPoint> {
        let point = |second: u32| GpsPoint {
            video_time: Duration::from_secs(second.into()),
            time: jiff::Timestamp::UNIX_EPOCH,
            latitude: f64::from(second) * 10.0 / 111_195.0,
            longitude: 36.0,
            altitude: 100.0,
            speed: 10.0,
            speed_3d: 10.0,
            dilution: 1.0,
            fix: Fix::ThreeD,
        };
        (0..seconds).map(point).collect()
    }

    #[test]
    #[ignore = "needs a desktop"]
    fn says_that_there_is_no_gps_only_once_that_is_known() {
        adw::init().unwrap();
        let mut map = TrackMap::new(|_| ());
        let shown = |map: &TrackMap| (map.reading.get_visible(), map.empty.get_visible());
        assert_eq!(shown(&map), (false, false));
        map.show(&[], Progress::Reading);
        assert_eq!(shown(&map), (true, false));
        map.show(&[ride(10)], Progress::Read);
        assert_eq!(shown(&map), (false, false));
        for progress in [Progress::Read, Progress::Failed] {
            map.show(&[], progress);
            assert_eq!(shown(&map), (false, true));
        }
    }

    #[test]
    #[ignore = "needs a desktop"]
    fn shows_the_whole_track_until_the_user_zooms_in() {
        adw::init().unwrap();
        let mut map = TrackMap::new(|_| ());
        let window = adw::Window::builder().content(&map.widget).build();
        window.set_default_size(400, 500);
        window.present();
        let wait = || {
            let start = Instant::now();
            while start.elapsed().as_millis() < 300 {
                glib::MainContext::default().iteration(false);
            }
        };
        let viewport = map.map.viewport().unwrap();
        // How far the middle of the map is from the camera, in degrees.
        let away = |map: &TrackMap| (viewport.latitude() - map.marker.latitude()).abs();
        let button = map.follow.button.clone();

        map.show(&[ride(3000)], Progress::Read);
        wait();
        // The line has to be where the map is.
        let area = map.route.area();
        assert_eq!(
            (area.width(), area.height()),
            (map.map.width(), map.map.height())
        );
        let place = |widget: &gtk::Widget| {
            viewport.location_to_widget_coords(widget, map.marker.latitude(), 36.0)
        };
        assert_eq!(place(area.upcast_ref()), place(map.map.upcast_ref()));
        let (whole, middle) = (viewport.zoom_level(), viewport.latitude());
        for time in [0.0, 1000.0, 2999.0] {
            map.set_position(time);
            wait();
            assert!((viewport.latitude() - middle).abs() < 1e-6);
            assert!((viewport.zoom_level() - whole).abs() < 1e-6);
            assert!(!button.is_visible());
        }

        // The scroll wheel also moves the middle.
        viewport.set_zoom_level(whole + 2.0);
        viewport.set_location(middle + 0.01, 36.0);
        wait();
        assert!(button.is_visible() && button.is_active() && away(&map) < 1e-6);
        map.set_position(1000.0);
        assert!(away(&map) < 1e-6);
        assert!((viewport.zoom_level() - whole - 2.0).abs() < 1e-6);

        // As a drag does.
        viewport.set_location(viewport.latitude() + 0.01, 36.0);
        map.set_position(1001.0);
        assert!(button.is_visible() && !button.is_active() && away(&map) > 0.009);
        button.emit_clicked();
        assert!(button.is_active() && away(&map) < 1e-6);
        assert!((viewport.zoom_level() - whole - 2.0).abs() < 1e-6);

        button.emit_clicked();
        wait();
        assert!(!button.is_visible() && (viewport.zoom_level() - whole).abs() < 1e-6);
        assert!((viewport.latitude() - middle).abs() < 1e-6);

        // Zooming out again does the same.
        viewport.set_zoom_level(whole + 2.0);
        wait();
        viewport.set_zoom_level(whole);
        wait();
        assert!(!button.is_visible() && (viewport.latitude() - middle).abs() < 1e-6);

        // Dragging the whole track away leaves a way back.
        viewport.set_location(middle + 0.01, 36.0);
        map.set_position(1002.0);
        assert!(button.is_visible() && !button.is_active());
        button.emit_clicked();
        assert!(!button.is_visible() && (viewport.latitude() - middle).abs() < 1e-6);
    }
}
