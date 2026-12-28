//! The line on the map beside a video. It is broken where the GPS didn't know where it was.

use std::{cell::RefCell, rc::Rc};

use picha_telemetry::GpsPoint;
use relm4::gtk::{self, cairo};
use shumate::prelude::*;

/// About the most points of the track to draw.
const MAX_NODES: usize = 1500;
const WIDTH: f64 = 4.0;
/// How long the parts of a broken line are, and what is between them, in pixels.
const DASHES: [f64; 2] = [6.0, 6.0];
/// How opaque the part is that hasn't been played yet.
const AHEAD: f64 = 0.4;

/// A place in degrees, and when the camera was there, in seconds from the start of the video.
#[derive(Clone, Copy)]
struct Node {
    time: f64,
    latitude: f64,
    longitude: f64,
}

pub struct Route {
    area: gtk::DrawingArea,
    /// Shared with the function that GTK calls to draw it.
    contents: Rc<RefCell<Contents>>,
}

#[derive(Default)]
struct Contents {
    /// Parts without a gap, each with at least one node.
    stretches: Vec<Vec<Node>>,
    /// Where the camera is. What is before it is drawn as played.
    here: Option<Node>,
}

impl Route {
    /// Adds the line to a map, below this layer.
    pub fn new(
        map: &shumate::Map,
        viewport: &shumate::Viewport,
        above: &shumate::MarkerLayer,
    ) -> Self {
        let contents: Rc<RefCell<Contents>> = Rc::default();
        // A widget to draw on. Clicks go to the map.
        let area = gtk::DrawingArea::builder().can_target(false).build();
        area.set_draw_func({
            let (viewport, contents) = (viewport.clone(), Rc::clone(&contents));
            move |area, context, _, _| {
                let on_map = |node: &Node| {
                    viewport.location_to_widget_coords(area, node.latitude, node.longitude)
                };
                // Only fails if the surface is gone, and then there is nothing to see either.
                let _ = contents.borrow().draw(context, on_map);
            }
        });
        // `shumate::PathLayer` can only draw a line without gaps. The map gives anything inside it its own size.
        area.insert_before(map, Some(above));
        for property in ["latitude", "longitude", "zoom-level", "rotation"] {
            let area = area.downgrade();
            viewport.connect_notify_local(Some(property), move |_, _| {
                if let Some(area) = area.upgrade() {
                    area.queue_draw();
                }
            });
        }
        Self { area, contents }
    }

    pub fn show(&self, stretches: &[Vec<GpsPoint>]) {
        let count: usize = stretches.iter().map(Vec::len).sum();
        let step = count.div_ceil(MAX_NODES).max(1);
        let stretches = stretches.iter().filter_map(|stretch| {
            let last = stretch.last()?;
            let mut nodes: Vec<_> = stretch.iter().step_by(step).map(node).collect();
            // A gap starts exactly where the GPS was lost.
            nodes.push(node(last));
            Some(nodes)
        });
        self.contents.replace(Contents {
            stretches: stretches.collect(),
            here: None,
        });
        self.area.queue_draw();
    }

    /// The camera is at this point now.
    pub fn move_to(&self, point: &GpsPoint) {
        self.contents.borrow_mut().here = Some(node(point));
        self.area.queue_draw();
    }

    #[cfg(test)]
    pub fn area(&self) -> &gtk::DrawingArea {
        &self.area
    }
}

fn node(point: &GpsPoint) -> Node {
    Node {
        time: point.video_time.as_secs_f64(),
        latitude: point.latitude,
        longitude: point.longitude,
    }
}

impl Contents {
    fn draw(
        &self,
        context: &cairo::Context,
        on_map: impl Fn(&Node) -> (f64, f64),
    ) -> Result<(), cairo::Error> {
        context.set_line_width(WIDTH);
        context.set_line_join(cairo::LineJoin::Round);
        let stroke = |lines: &[Vec<Node>], opacity: f64| {
            for line in lines {
                context.new_sub_path();
                for node in line {
                    let (x, y) = on_map(node);
                    context.line_to(x, y);
                }
            }
            context.set_source_rgba(0.18, 0.44, 0.45, opacity);
            context.stroke()
        };
        let played = self.played();
        for (stretches, opacity) in [(&self.stretches, AHEAD), (&played, 1.0)] {
            context.set_line_cap(cairo::LineCap::Round);
            context.set_dash(&[], 0.0);
            stroke(stretches, opacity)?;
            context.set_line_cap(cairo::LineCap::Butt);
            context.set_dash(&DASHES, 0.0);
            stroke(&gaps(stretches), opacity)?;
        }
        Ok(())
    }

    /// The stretches up to where the camera is.
    fn played(&self) -> Vec<Vec<Node>> {
        let Some(here) = self.here else {
            return Vec::new();
        };
        let started = self
            .stretches
            .iter()
            .filter(|stretch| stretch.first().is_some_and(|first| first.time <= here.time));
        let mut played: Vec<Vec<Node>> = started
            .map(|stretch| {
                let nodes = stretch.iter().take_while(|node| node.time <= here.time);
                nodes.copied().collect()
            })
            .collect();
        // There can be points between the last node and the camera.
        if let Some(stretch) = played.last_mut() {
            stretch.push(here);
        }
        played
    }
}

/// The lines from the end of each stretch to the start of the next.
fn gaps(stretches: &[Vec<Node>]) -> Vec<Vec<Node>> {
    let ends = stretches.windows(2).filter_map(|pair| {
        let [before, after] = pair else { return None };
        Some(vec![*before.last()?, *after.first()?])
    });
    ends.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stretch(times: std::ops::Range<u32>) -> Vec<Node> {
        let node = |time| Node {
            time,
            latitude: time,
            longitude: 36.0,
        };
        times.map(f64::from).map(node).collect()
    }

    fn times(lines: &[Vec<Node>]) -> Vec<Vec<f64>> {
        let times = |line: &Vec<Node>| line.iter().map(|node| node.time).collect();
        lines.iter().map(times).collect()
    }

    #[test]
    fn joins_stretches_with_gaps() {
        let stretches = [stretch(0..3), stretch(10..12), stretch(20..21)];
        assert_eq!(times(&gaps(&stretches)), [[2.0, 10.0], [11.0, 20.0]]);
        assert!(gaps(&stretches[..1]).is_empty());
        assert!(gaps(&[]).is_empty());
    }

    #[test]
    fn a_gap_is_played_once_the_camera_is_past_it() {
        let played = |time: f64| {
            let here = Some(Node {
                time,
                latitude: time,
                longitude: 36.0,
            });
            let stretches = vec![stretch(0..3), stretch(10..12)];
            times(&Contents { stretches, here }.played())
        };
        assert_eq!(played(1.5), [vec![0.0, 1.0, 1.5]]);
        assert_eq!(played(2.0), [vec![0.0, 1.0, 2.0, 2.0]]);
        assert_eq!(played(10.0), [vec![0.0, 1.0, 2.0], vec![10.0, 10.0]]);
    }
}
