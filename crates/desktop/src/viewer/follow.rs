//! Keeps the map beside a video on where the camera is, until the user moves the map.

use std::{cell::Cell, rc::Rc};

use picha_core::metadata::Position;
use picha_telemetry::{GpsPoint, track::distance};
use relm4::gtk;
use shumate::prelude::*;

use crate::geotag::map::{BUILDINGS, fit};

/// While following, the map shows about as much as the camera passes in this many seconds of the video.
const SECONDS_ACROSS: f64 = 30.0;
/// The closest to zoom in while following, so that there is something to see around someone who walks.
const CLOSEST: f64 = 18.0;
/// Points that are further apart than this, in seconds, say nothing about how fast the camera moved.
const MAX_GAP: f64 = 2.0;
/// The distance around the equator, in metres.
const EQUATOR: f64 = 40_075_017.0;
/// The size of a tile, in pixels. At zoom level 0, one shows the whole world.
const TILE: f64 = 256.0;

#[derive(Clone)]
pub struct Follow {
    /// Chosen while the map follows. Only there if the track is too long to see it well as a whole.
    pub button: gtk::ToggleButton,
    map: shumate::Map,
    viewport: shumate::Viewport,
    route: Rc<Route>,
}

#[derive(Default)]
struct Route {
    corners: Cell<Option<[Position; 2]>>,
    /// In metres for each second of the video.
    pace: Cell<f64>,
    /// Where the camera is.
    here: Cell<Option<Position>>,
    /// The place and the zoom level that this last left the map at. If it is elsewhere, the user has moved it.
    view: Cell<Option<(Position, f64)>>,
}

impl Follow {
    pub fn new(map: &shumate::Map, viewport: &shumate::Viewport) -> Self {
        let button = gtk::ToggleButton::builder()
            .icon_name("find-location-symbolic")
            .tooltip_text("Follow the Camera")
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .margin_start(6)
            .margin_top(6)
            .css_classes(["osd", "follow"])
            .focus_on_click(false)
            .visible(false)
            .build();
        let follow = Self {
            button,
            map: map.clone(),
            viewport: viewport.clone(),
            route: Rc::default(),
        };
        // Unlike `toggled`, this is only about the user.
        follow.button.connect_clicked({
            let (map, viewport) = (map.downgrade(), viewport.clone());
            let route = Rc::clone(&follow.route);
            move |button| {
                if let Some(map) = map.upgrade() {
                    let button = button.clone();
                    let (viewport, route) = (viewport.clone(), Rc::clone(&route));
                    Self {
                        button,
                        map,
                        viewport,
                        route,
                    }
                    .arrange();
                }
            }
        });
        follow
    }

    /// Starts to follow along this track. The map has to have a size by now.
    pub fn start(&self, points: &[GpsPoint]) {
        let route = &self.route;
        route.corners.set(corners(points));
        route.pace.set(pace(points));
        self.show_whole();
        let is_long = self.zoom() > self.viewport.zoom_level();
        self.button.set_visible(is_long);
        self.button.set_active(is_long);
        self.arrange();
    }

    /// There is no track to follow any more.
    pub fn stop(&self) {
        self.button.set_visible(false);
        self.button.set_active(false);
        self.route.here.set(None);
        self.route.corners.set(None);
    }

    /// The camera is here now.
    pub fn move_to(&self, here: Position) {
        self.route.here.set(Some(here));
        if !self.button.is_active() {
            return;
        }
        let zoom = self.viewport.zoom_level();
        let is_moved = self.route.view.get().is_some_and(|(centre, last)| {
            // Zooming in on the pointer moves the map too, but doesn't mean that the user wants to look elsewhere.
            centre != self.centre() && (zoom - last).abs() < f64::EPSILON
        });
        if is_moved {
            self.button.set_active(false);
        } else {
            self.centre_on(here);
        }
    }

    /// Shows the place of the camera or the whole track, depending on the button.
    fn arrange(&self) {
        if self.button.is_active() {
            if let Some(here) = self.route.here.get() {
                self.viewport.set_zoom_level(self.zoom());
                self.centre_on(here);
            }
        } else {
            self.show_whole();
        }
    }

    fn show_whole(&self) {
        if let Some(corners) = self.route.corners.get() {
            // Many videos stay within a few metres.
            fit(&self.map, &corners, BUILDINGS);
        }
    }

    fn centre_on(&self, place: Position) {
        self.viewport.set_location(place.latitude, place.longitude);
        // The map can have changed it a little.
        let view = (self.centre(), self.viewport.zoom_level());
        self.route.view.set(Some(view));
    }

    fn centre(&self) -> Position {
        Position {
            latitude: self.viewport.latitude(),
            longitude: self.viewport.longitude(),
        }
    }

    fn zoom(&self) -> f64 {
        let latitude = self
            .route
            .corners
            .get()
            .map_or(0.0, |[low, _]| low.latitude);
        let size = self.map.width().min(self.map.height());
        zoom_for(self.route.pace.get(), latitude, size.into())
    }
}

/// How far to zoom in at this pace, for a map with this many pixels.
fn zoom_for(pace: f64, latitude: f64, size: f64) -> f64 {
    let metres = (pace * SECONDS_ACROSS).max(1.0);
    let around = EQUATOR * latitude.to_radians().cos().max(0.05);
    (size.max(1.0) * around / (TILE * metres))
        .log2()
        .clamp(2.0, CLOSEST)
}

/// The south-west and the north-east of the smallest area with all of these.
fn corners(points: &[GpsPoint]) -> Option<[Position; 2]> {
    let first = position(points.first()?);
    Some(
        points
            .iter()
            .map(position)
            .fold([first; 2], |[low, high], next| {
                let low = Position {
                    latitude: low.latitude.min(next.latitude),
                    longitude: low.longitude.min(next.longitude),
                };
                let high = Position {
                    latitude: high.latitude.max(next.latitude),
                    longitude: high.longitude.max(next.longitude),
                };
                [low, high]
            }),
    )
}

/// How fast the camera moves over the map while the video plays, in m/s. If the video is sped up, so is this.
///
/// Three quarters of the time it is slower, so waiting somewhere hardly counts, and neither do a few wrong points.
fn pace(points: &[GpsPoint]) -> f64 {
    let mut paces: Vec<_> = points
        .windows(2)
        .filter_map(|pair| {
            let [last, next] = pair else { return None };
            let seconds = next.video_time.as_secs_f64() - last.video_time.as_secs_f64();
            (seconds > 0.0 && seconds <= MAX_GAP).then(|| distance(last, next) / seconds)
        })
        .collect();
    paces.sort_by(f64::total_cmp);
    paces.get(paces.len() * 3 / 4).copied().unwrap_or_default()
}

pub fn position(point: &GpsPoint) -> Position {
    Position {
        latitude: point.latitude,
        longitude: point.longitude,
    }
}

#[cfg(test)]
pub mod tests {
    use std::time::Duration;

    use picha_telemetry::Fix;

    use super::*;

    /// A ride to the north at 10 m/s, with a point for each second.
    pub fn ride(seconds: u32) -> Vec<GpsPoint> {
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
    fn measures_the_pace_in_the_video() {
        assert!((pace(&ride(100)) - 10.0).abs() < 0.1);
        let mut warped = ride(100);
        for point in &mut warped {
            point.video_time /= 15;
        }
        assert!((pace(&warped) - 150.0).abs() < 1.0);
        // The first half of the time in one place, then on.
        let mut waiting = ride(100);
        for point in &mut waiting[..50] {
            point.latitude = 0.0;
        }
        assert!((pace(&waiting) - 10.0).abs() < 0.1);
        assert!(pace(&ride(1)).abs() < f64::EPSILON);
        assert!(pace(&[]).abs() < f64::EPSILON);
    }

    #[test]
    fn zooms_out_for_a_fast_ride() {
        // 300 m over 400 pixels.
        let zoom = zoom_for(10.0, 0.0, 400.0);
        assert!((17.0..18.0).contains(&zoom), "{zoom}");
        // Twice as fast is one level further away.
        assert!((zoom - zoom_for(20.0, 0.0, 400.0) - 1.0).abs() < 0.01);
        assert!((zoom_for(0.0, 0.0, 400.0) - CLOSEST).abs() < 0.01);
    }
}
