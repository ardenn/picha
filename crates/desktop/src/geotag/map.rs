//! The map, with the tracks and the photos on it.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};

use adw::gdk;
use picha_core::{gpx::Track, metadata::Position};
use relm4::{adw, gtk};
use shumate::prelude::*;

/// The most markers to show, as each is a widget.
const MAX_MARKERS: usize = 500;
/// The most points of a track to draw. Going by a watch that records each second, this is a few seconds a point.
const MAX_NODES: usize = 5000;
/// How many pixels wide a tile of the map is.
const TILE: f64 = 256.0;
/// Moving the mouse by less than this counts as a click, in pixels.
const CLICK: f64 = 4.0;

/// How a photo is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Style {
    /// Its location is certain.
    Solid,
    /// Its location was worked out from two points of the track.
    Dashed,
}

/// A photo to show.
pub struct Pin {
    pub photo: usize,
    pub position: Position,
    pub style: Style,
    pub is_selected: bool,
}

/// Something the user did on the map.
#[derive(Debug)]
pub enum Event {
    Clicked(Position),
    /// The marker of these photos was clicked.
    Selected(Vec<usize>),
    /// The marker of these photos was dragged here.
    Moved(Vec<usize>, Position),
}

/// The markers, each with the photos it stands for.
type Markers = Rc<RefCell<Vec<(shumate::Marker, Vec<usize>)>>>;

pub struct PhotoMap {
    pub widget: shumate::SimpleMap,
    map: shumate::Map,
    viewport: shumate::Viewport,
    tracks: Vec<shumate::PathLayer>,
    layer: shumate::MarkerLayer,
    markers: Markers,
    /// Whether a click chooses a place, also on a marker.
    is_picking: Rc<Cell<bool>>,
}

impl PhotoMap {
    pub fn new(on_event: impl Fn(Event) + Clone + 'static) -> Self {
        let widget = new_map();
        let map = widget.map().expect("a simple map has a map");
        let viewport = widget.viewport().expect("a simple map has a viewport");
        let layer = shumate::MarkerLayer::new(&viewport);
        widget.add_overlay_layer(&layer);
        let photo_map = Self {
            widget,
            map,
            viewport,
            tracks: Vec::new(),
            layer,
            markers: Markers::default(),
            is_picking: Rc::default(),
        };
        photo_map.follow_clicks(on_event.clone());
        photo_map.follow_drags(on_event);
        photo_map
    }

    pub fn set_picking(&self, is_picking: bool) {
        self.is_picking.set(is_picking);
        let cursor = is_picking.then_some("crosshair");
        self.widget.set_cursor_from_name(cursor);
    }

    fn follow_clicks(&self, on_event: impl Fn(Event) + 'static) {
        let gesture = gtk::GestureClick::new();
        let (viewport, map) = (self.viewport.clone(), self.map.clone());
        let is_picking = Rc::clone(&self.is_picking);
        gesture.connect_released(move |_, _, x, y| {
            if is_picking.get() {
                on_event(Event::Clicked(position_at(&viewport, &map, x, y)));
            }
        });
        self.map.add_controller(gesture);
    }

    /// Lets markers be clicked and dragged. This listens on the map, as a marker that moves would keep changing how far
    /// the mouse is from it.
    fn follow_drags(&self, on_event: impl Fn(Event) + 'static) {
        let gesture = gtk::GestureDrag::new();
        // Before the map, which would move as a whole.
        gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
        // The marker being dragged, and where on the map it was.
        let dragged: Rc<Cell<Option<(usize, f64, f64)>>> = Rc::default();
        gesture.connect_drag_begin({
            let (dragged, is_picking) = (Rc::clone(&dragged), Rc::clone(&self.is_picking));
            let (viewport, map) = (self.viewport.clone(), self.map.clone());
            let markers = Rc::clone(&self.markers);
            move |gesture, x, y| {
                let markers = markers.borrow();
                let hit = map
                    .pick(x, y, gtk::PickFlags::DEFAULT)
                    .filter(|_| !is_picking.get())
                    .and_then(|hit| {
                        markers.iter().position(|(marker, _)| {
                            hit == *marker.upcast_ref::<gtk::Widget>() || hit.is_ancestor(marker)
                        })
                    });
                dragged.set(hit.map(|index| {
                    let marker = &markers[index].0;
                    let (x, y) = viewport.location_to_widget_coords(
                        &map,
                        marker.latitude(),
                        marker.longitude(),
                    );
                    (index, x, y)
                }));
                // Leaves everything else to the map.
                gesture.set_state(if hit.is_some() {
                    gtk::EventSequenceState::Claimed
                } else {
                    gtk::EventSequenceState::Denied
                });
            }
        });
        gesture.connect_drag_update({
            let dragged = Rc::clone(&dragged);
            let (viewport, map) = (self.viewport.clone(), self.map.clone());
            let markers = Rc::clone(&self.markers);
            move |_, x, y| {
                if let Some((index, from_x, from_y)) = dragged.get()
                    && let Some((marker, _)) = markers.borrow().get(index)
                    && !is_click(x, y)
                {
                    let to = position_at(&viewport, &map, from_x + x, from_y + y);
                    marker.set_location(to.latitude, to.longitude);
                }
            }
        });
        let (viewport, map) = (self.viewport.clone(), self.map.clone());
        let markers = Rc::clone(&self.markers);
        gesture.connect_drag_end(move |_, x, y| {
            let Some((index, from_x, from_y)) = dragged.take() else {
                return;
            };
            // Copied, as what follows replaces the markers.
            let photos = markers
                .borrow()
                .get(index)
                .map(|(_, photos)| photos.clone());
            let Some(photos) = photos else {
                return;
            };
            on_event(if is_click(x, y) {
                Event::Selected(photos)
            } else {
                let to = position_at(&viewport, &map, from_x + x, from_y + y);
                Event::Moved(photos, to)
            });
        });
        self.map.add_controller(gesture);
    }

    pub fn show_tracks<'a>(&mut self, tracks: impl Iterator<Item = &'a Track>) {
        for layer in self.tracks.drain(..) {
            self.widget.remove_overlay_layer(&layer);
        }
        for track in tracks {
            let layer = shumate::PathLayer::new(&self.viewport);
            layer.set_stroke_color(Some(&gdk::RGBA::new(0.18, 0.44, 0.45, 1.0)));
            layer.set_stroke_width(4.0);
            let points = track.points();
            for point in points
                .iter()
                .step_by(points.len().div_ceil(MAX_NODES).max(1))
            {
                let Position {
                    latitude,
                    longitude,
                } = point.location.position;
                layer.add_node(&shumate::Coordinate::new_full(latitude, longitude));
            }
            // Below the photos.
            self.widget.insert_overlay_layer_behind(&layer, &self.layer);
            self.tracks.push(layer);
        }
    }

    /// Shows these photos instead of the ones before. Photos in the same place share a marker.
    pub fn show_photos(&self, pins: &[Pin]) {
        self.layer.remove_all();
        let mut markers = Vec::new();
        for (photos, first) in group(pins).into_iter().take(MAX_MARKERS) {
            let label = gtk::Label::new(None);
            if photos.len() > 1 {
                label.set_label(&photos.len().to_string());
            }
            // All are in `style.css`.
            label.add_css_class("pin");
            if first.style == Style::Dashed {
                label.add_css_class("dashed");
            }
            if photos.iter().any(|pin| pin.is_selected) {
                label.add_css_class("selected");
            }
            let marker = shumate::Marker::new();
            marker.set_child(Some(&label));
            marker.set_location(first.position.latitude, first.position.longitude);
            self.layer.add_marker(&marker);
            markers.push((marker, photos.iter().map(|pin| pin.photo).collect()));
        }
        self.markers.replace(markers);
    }

    /// Moves the map so that all of these are visible.
    pub fn fit(&self, positions: &[Position]) {
        fit(&self.map, positions, STREETS);
    }

    /// Moves the map to a place, unless it is already visible.
    pub fn reveal(&self, position: Position) {
        let map = &self.map;
        let Position {
            latitude,
            longitude,
        } = position;
        let (x, y) = self
            .viewport
            .location_to_widget_coords(map, latitude, longitude);
        let is_visible = (0.0..f64::from(map.width())).contains(&x)
            && (0.0..f64::from(map.height())).contains(&y);
        if !is_visible {
            map.go_to(latitude, longitude);
        }
    }
}

/// The zoom level that shows a few streets around a place.
const STREETS: f64 = 16.0;
/// The closest that `OpenStreetMap` has tiles for, which shows a few buildings.
pub const BUILDINGS: f64 = 19.0;

/// Makes a map of the whole world, without a scale.
pub fn new_map() -> shumate::SimpleMap {
    // The usage policy of OpenStreetMap asks programs to say which one they are.
    shumate::functions::set_user_agent(Some(concat!("Picha/", env!("CARGO_PKG_VERSION"))));
    let widget = shumate::SimpleMap::new();
    // Tiles come from openstreetmap.org, and are kept on disk.
    let source = shumate::MapSourceRegistry::with_defaults().by_id(shumate::MAP_SOURCE_OSM_MAPNIK);
    widget.set_map_source(source.as_ref());
    if let Some(scale) = widget.scale() {
        scale.set_visible(false);
    }
    widget
}

/// Moves a map so that all of these are visible, but zooms in no further than `closest`.
pub fn fit(map: &shumate::Map, positions: &[Position], closest: f64) {
    let (Some((south_west, north_east)), Some(viewport)) = (bounds(positions), map.viewport())
    else {
        return;
    };
    // It has no size before it is first shown.
    let size = |pixels: i32, default: f64| {
        if pixels > 0 {
            f64::from(pixels)
        } else {
            default
        }
    };
    let (width, height) = (size(map.width(), 600.0), size(map.height(), 600.0));
    let zoom = zoom_for(south_west, north_east, width, height).min(closest);
    viewport.set_zoom_level(zoom);
    map.center_on(
        f64::midpoint(south_west.latitude, north_east.latitude),
        f64::midpoint(south_west.longitude, north_east.longitude),
    );
}

/// Whether a drag this far across and down is really a click.
pub fn is_click(x: f64, y: f64) -> bool {
    x.hypot(y) < CLICK
}

fn position_at(viewport: &shumate::Viewport, map: &shumate::Map, x: f64, y: f64) -> Position {
    let (latitude, longitude) = viewport.widget_coords_to_location(map, x, y);
    Position {
        latitude,
        longitude,
    }
}

/// Puts photos within about 10 metres of each other together. Each group comes with the photo that decides where it is
/// and how it looks. Groups with a selected photo come first, as there can be too many to show.
fn group(pins: &[Pin]) -> Vec<(Vec<&Pin>, &Pin)> {
    let key = |pin: &Pin| {
        let round = |degrees: f64| format!("{degrees:.4}");
        let position = pin.position;
        (
            round(position.latitude),
            round(position.longitude),
            pin.style,
        )
    };
    let mut groups: BTreeMap<_, Vec<&Pin>> = BTreeMap::new();
    for pin in pins {
        groups.entry(key(pin)).or_default().push(pin);
    }
    let mut groups: Vec<_> = groups
        .into_values()
        .filter_map(|photos| {
            let first = *photos.first()?;
            Some((photos, first))
        })
        .collect();
    groups.sort_by_key(|(photos, _)| !photos.iter().any(|pin| pin.is_selected));
    groups
}

/// The south-west and north-east corners of the area that holds all of these.
pub fn bounds(positions: &[Position]) -> Option<(Position, Position)> {
    let first = *positions.first()?;
    let corners = positions.iter().fold((first, first), |(low, high), next| {
        (
            Position {
                latitude: low.latitude.min(next.latitude),
                longitude: low.longitude.min(next.longitude),
            },
            Position {
                latitude: high.latitude.max(next.latitude),
                longitude: high.longitude.max(next.longitude),
            },
        )
    });
    Some(corners)
}

/// How far to zoom in for an area to fill most of a map with this size. Each level doubles the size of everything.
fn zoom_for(south_west: Position, north_east: Position, width: f64, height: f64) -> f64 {
    let middle = f64::midpoint(south_west.latitude, north_east.latitude);
    let across = (north_east.longitude - south_west.longitude) / 360.0;
    // Away from the equator, the map stretches things in both directions.
    let up =
        (north_east.latitude - south_west.latitude) / (360.0 * middle.to_radians().cos().max(0.05));
    let level = |pixels: f64, share: f64| (0.8 * pixels / (TILE * share)).log2();
    level(width, across)
        .min(level(height, up))
        .clamp(2.0, BUILDINGS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(latitude: f64, longitude: f64) -> Position {
        Position {
            latitude,
            longitude,
        }
    }

    #[test]
    fn groups_photos_in_the_same_place() {
        let pin = |photo, latitude, is_selected| Pin {
            photo,
            position: place(latitude, 36.0),
            style: Style::Solid,
            is_selected,
        };
        let pins = [
            pin(0, 1.0, false),
            pin(1, 1.000_001, false),
            pin(2, 2.0, true),
        ];
        let photos: Vec<Vec<usize>> = group(&pins)
            .iter()
            .map(|(photos, _)| photos.iter().map(|pin| pin.photo).collect())
            .collect();
        assert_eq!(photos, [vec![2], vec![0, 1]]);
    }

    #[test]
    fn zooms_to_fit() {
        let positions = [place(1.0, 36.0), place(-1.0, 38.0), place(0.0, 37.0)];
        let (low, high) = bounds(&positions).unwrap();
        assert_eq!((low, high), (place(-1.0, 36.0), place(1.0, 38.0)));
        let zoom = zoom_for(low, high, 600.0, 600.0);
        assert!((8.0..9.0).contains(&zoom), "{zoom}");
        // A single place isn't enlarged for ever.
        let zoom = zoom_for(low, low, 600.0, 600.0);
        assert!((zoom - BUILDINGS).abs() < 0.01, "{zoom}");
        assert_eq!(bounds(&[]), None);
    }
}
