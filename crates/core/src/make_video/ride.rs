//! What to show at each moment of a video, going by its GPS.

use picha_telemetry::{GpsPoint, track::distance};

/// The speed is the average of what the GPS measured within this many seconds, as single values jump about. This and
/// the two below are as seen by someone who watches, so they span more of a ride that is shown faster.
const SMOOTHING: f64 = 0.5;
/// The GPS counts as lost this many seconds after its last point. Shorter gaps aren't worth showing.
const PATIENCE: f64 = 1.0;
/// The numbers only change this many times a second, so that they can be read.
const CHANGES: f64 = 2.0;
/// The distance only counts once it is this many metres, as in [`picha_telemetry::track::totals`].
const MIN_DISTANCE: f64 = 5.0;
/// How far the camera has to move to tell which way it goes, in metres.
const MIN_LEG: f64 = 8.0;
/// The arc ends at this speed or more, in km/h, so that it stays still for a camera that does.
const LEAST_TOP: f64 = 10.0;
/// Of a shorter way than this, in metres, only the errors of the GPS would be seen.
const MIN_EXTENT: f64 = 30.0;

/// Where a camera went during a video.
#[derive(Debug)]
pub(super) struct Ride {
    /// Parts without a gap. Each has at least one node, and there is at least one part.
    pub stretches: Vec<Vec<Node>>,
    /// The highest speed, in km/h.
    pub top: f64,
    /// How many times as fast the ride is shown.
    pace: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Node {
    /// In seconds from the start of the video.
    pub time: f64,
    pub place: Place,
    /// In km/h.
    speed: f64,
    /// In metres.
    altitude: f64,
    /// How far it has gone since the start, in metres.
    distance: f64,
    /// In degrees, clockwise from north. `None` until it has moved.
    heading: Option<f64>,
}

/// In metres to the east and to the north of the first point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Place {
    pub east: f64,
    pub north: f64,
}

/// What to show at one moment.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Moment {
    /// In seconds from the start of the video.
    pub time: f64,
    /// The last known place, or `None` before the first.
    pub place: Option<Place>,
    /// How far along the arc the speed is, from 0 to 1. `None` while the GPS is lost.
    pub speed: Option<f64>,
    pub texts: Texts,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Texts {
    pub speed: String,
    pub heading: String,
    pub distance: String,
    pub altitude: String,
}

impl Ride {
    /// Prepares a ride that is shown `speed` times as fast. Returns `None` if there are no points.
    pub fn new(stretches: &[Vec<GpsPoint>], speed: u32) -> Option<Self> {
        let pace = f64::from(speed);
        let first = *stretches.iter().flatten().next()?;
        let mut gone = 0.0;
        let mut heading = None;
        let stretches: Vec<Vec<Node>> = stretches
            .iter()
            .filter(|stretch| !stretch.is_empty())
            .map(|stretch| {
                let (mut counted, mut turned) = (stretch[0], stretch[0]);
                let speeds = smooth_speeds(stretch, SMOOTHING * pace);
                let nodes = stretch.iter().zip(speeds).map(|(point, speed)| {
                    let moved = distance(&counted, point);
                    if moved >= MIN_DISTANCE {
                        gone += moved;
                        counted = *point;
                    }
                    if distance(&turned, point) >= MIN_LEG {
                        let leg = place(&turned, point);
                        heading = Some(leg.east.atan2(leg.north).to_degrees().rem_euclid(360.0));
                        turned = *point;
                    }
                    Node {
                        time: point.video_time.as_secs_f64(),
                        place: place(&first, point),
                        speed,
                        altitude: point.altitude,
                        distance: gone,
                        heading,
                    }
                });
                nodes.collect()
            })
            .collect();
        let speeds = stretches.iter().flatten().map(|node| node.speed);
        let top = speeds.fold(LEAST_TOP, f64::max);
        Some(Self {
            stretches,
            top,
            pace,
        })
    }

    /// The most southern and western place, and the most northern and eastern one. `None` if the camera hardly moved.
    pub fn bounds(&self) -> Option<(Place, Place)> {
        let mut places = self.stretches.iter().flatten().map(|node| node.place);
        let first = places.next()?;
        let (low, high) = places.fold((first, first), |(low, high), place| {
            (
                Place {
                    east: low.east.min(place.east),
                    north: low.north.min(place.north),
                },
                Place {
                    east: high.east.max(place.east),
                    north: high.north.max(place.north),
                },
            )
        });
        let extent = (high.east - low.east).hypot(high.north - low.north);
        (extent >= MIN_EXTENT).then_some((low, high))
    }

    /// What to show at `time`, in seconds from the start of the original.
    pub fn at(&self, time: f64) -> Moment {
        let now = self.find(time);
        let step = self.pace / CHANGES;
        let steady = (time / step).floor() * step;
        // The first number shouldn't wait for the next change.
        let read = self.find(steady).or(now);
        // Neither may show something that the other says is lost.
        let known = now.filter(|(_, is_known)| *is_known).and(read);
        let or_dash = |text: Option<String>| text.unwrap_or_else(|| "–".to_owned());
        let shown = known.map(|(node, _)| node);
        Moment {
            time,
            place: now.map(|(node, _)| node.place),
            speed: now
                .filter(|(_, is_known)| *is_known)
                .map(|(node, _)| (node.speed / self.top).clamp(0.0, 1.0)),
            texts: Texts {
                speed: or_dash(shown.map(|node| format!("{:.0}", node.speed))),
                heading: match shown {
                    Some(node) => node.heading.map_or_default(write_heading).into(),
                    None => "–".to_owned(),
                },
                distance: write_distance(read.map_or(0.0, |(node, _)| node.distance)),
                altitude: or_dash(shown.map(|node| write_metres(node.altitude))),
            },
        }
    }

    /// Where the camera was, and whether the GPS knew that. `None` before the first point.
    fn find(&self, time: f64) -> Option<(Node, bool)> {
        let patience = PATIENCE * self.pace;
        let started = self
            .stretches
            .partition_point(|stretch| stretch[0].time <= time);
        let Some(stretch) = started.checked_sub(1).map(|last| &self.stretches[last]) else {
            let first = self.stretches[0][0];
            return (first.time - time <= patience).then_some((first, true));
        };
        let passed = stretch.partition_point(|node| node.time <= time);
        let last = stretch[passed - 1];
        Some(match stretch.get(passed) {
            Some(next) => (between(&last, next, time), true),
            None => (last, time - last.time <= patience),
        })
    }
}

/// What it was at a time between two points.
fn between(last: &Node, next: &Node, time: f64) -> Node {
    let share = (time - last.time) / (next.time - last.time);
    let mix = |from: f64, to: f64| from + (to - from) * share;
    Node {
        time,
        place: Place {
            east: mix(last.place.east, next.place.east),
            north: mix(last.place.north, next.place.north),
        },
        speed: mix(last.speed, next.speed),
        altitude: mix(last.altitude, next.altitude),
        ..*last
    }
}

/// The speeds in km/h, each averaged with those up to `reach` seconds away.
fn smooth_speeds(stretch: &[GpsPoint], reach: f64) -> Vec<f64> {
    let time = |point: &GpsPoint| point.video_time.as_secs_f64();
    let (mut start, mut end, mut sum) = (0, 0, 0.0);
    let mut speeds = Vec::with_capacity(stretch.len());
    for point in stretch {
        while end < stretch.len() && time(&stretch[end]) <= time(point) + reach {
            sum += stretch[end].speed;
            end += 1;
        }
        while time(&stretch[start]) < time(point) - reach {
            sum -= stretch[start].speed;
            start += 1;
        }
        #[expect(clippy::cast_precision_loss, reason = "there are only a few")]
        let count = (end - start) as f64;
        speeds.push((sum / count * 3.6).max(0.0));
    }
    speeds
}

/// Where `point` is from `origin`. Only right for places within some hundreds of kilometres.
fn place(origin: &GpsPoint, point: &GpsPoint) -> Place {
    /// How many metres a degree of latitude is.
    const DEGREE: f64 = 111_195.0;
    // The short way round, also across the date line.
    let east = (point.longitude - origin.longitude + 180.0).rem_euclid(360.0) - 180.0;
    Place {
        east: east * DEGREE * origin.latitude.to_radians().cos(),
        north: (point.latitude - origin.latitude) * DEGREE,
    }
}

fn write_heading(degrees: f64) -> &'static str {
    const NAMES: [&str; 8] = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let index = (degrees.rem_euclid(360.0) / 45.0).round() as usize;
    NAMES[index % NAMES.len()]
}

fn write_distance(metres: f64) -> String {
    // What would be rounded to 1000 m is a kilometre.
    if metres < 999.5 {
        write_metres(metres)
    } else {
        format!("{:.1} km", metres / 1000.0)
    }
}

fn write_metres(metres: f64) -> String {
    let sign = if metres <= -0.5 { "−" } else { "" };
    format!("{sign}{:.0} m", metres.abs())
}

#[cfg(test)]
pub(super) mod tests {
    use std::time::Duration;

    use jiff::{SignedDuration, Timestamp};
    use picha_telemetry::{Fix, track::totals};

    use super::*;

    /// A point of a ride to the north at 10 m/s, this many tenths of a second into it.
    fn point(tenths: u32) -> GpsPoint {
        GpsPoint {
            video_time: Duration::from_millis(u64::from(tenths) * 100),
            time: Timestamp::UNIX_EPOCH + SignedDuration::from_millis(i64::from(tenths) * 100),
            latitude: 13.0 + f64::from(tenths) / 111_195.0,
            longitude: -59.5,
            altitude: 20.0,
            speed: 10.0,
            speed_3d: 10.0,
            fix: Fix::ThreeD,
            dilution: 1.0,
        }
    }

    /// Goes for 20 seconds, with nothing between 8 and 12, and starts after 3.
    pub fn stretches() -> Vec<Vec<GpsPoint>> {
        vec![
            (30..=80).map(point).collect(),
            (120..=200).map(point).collect(),
        ]
    }

    fn ride() -> Ride {
        Ride::new(&stretches(), 1).unwrap()
    }

    #[test]
    fn shows_what_the_gps_knew() {
        let moment = ride().at(7.25);
        assert_eq!(moment.speed, Some(1.0));
        let north = moment.place.unwrap().north;
        assert!((north - 42.5).abs() < 0.1, "{north}");
        let Texts {
            speed,
            heading,
            distance,
            altitude,
        } = moment.texts;
        assert_eq!(
            [speed, heading, distance, altitude],
            ["36", "N", "36 m", "20 m"]
        );
    }

    #[test]
    fn shows_only_the_distance_while_the_gps_is_lost() {
        let ride = ride();
        assert!(ride.at(8.9).speed.is_some());
        let lost = ride.at(10.0);
        assert_eq!(lost.speed, None);
        assert_eq!(lost.place, ride.at(8.0).place);
        assert_eq!(lost.texts.speed, "–");
        assert_eq!(lost.texts.heading, "–");
        assert_eq!(lost.texts.altitude, "–");
        assert_eq!(lost.texts.distance, "48 m");
        assert_eq!(ride.at(12.1).texts.speed, "36");
    }

    #[test]
    fn a_faster_ride_changes_as_often_for_whoever_watches() {
        // Goes back and forth between 0 and 20 m/s every second.
        let mut stretch: Vec<_> = (0..=600).map(point).collect();
        for (point, tenths) in stretch.iter_mut().zip(0..) {
            point.speed = if tenths / 10 % 2 == 0 { 0.0 } else { 20.0 };
        }
        let spread = |speed| {
            let ride = Ride::new(&[stretch.clone()], speed).unwrap();
            let speeds: Vec<_> = (100..500)
                .map(|tenths| ride.at(f64::from(tenths) / 10.0).speed.unwrap() * ride.top)
                .collect();
            speeds.iter().copied().fold(0.0, f64::max) - speeds.iter().copied().fold(99.0, f64::min)
        };
        assert!(
            spread(1) > 50.0 && spread(8) < 10.0,
            "{} {}",
            spread(1),
            spread(8)
        );

        let ride = Ride::new(&stretches(), 8).unwrap();
        let distance = |time| ride.at(time).texts.distance;
        assert_eq!(distance(4.0), distance(7.9));
        assert_ne!(distance(4.0), distance(8.0));
        // A gap of 4 seconds passes in half a second.
        assert!(ride.at(10.0).speed.is_some());
    }

    #[test]
    fn knows_nothing_before_the_first_point() {
        let early = ride().at(1.0);
        assert_eq!((early.place, early.speed), (None, None));
        assert_eq!(early.texts.distance, "0 m");
        assert_eq!(ride().at(2.5).texts.speed, "36");
    }

    #[test]
    fn ends_with_the_same_distance_as_the_totals() {
        let expected = totals(&stretches()).unwrap().distance;
        let ride = ride();
        let last = ride.stretches.last().unwrap().last().unwrap();
        assert!((last.distance - expected).abs() < 1e-9);
    }

    #[test]
    fn has_no_outline_of_a_camera_that_stays() {
        assert!(ride().bounds().is_some());
        let still = Ride::new(&[(0..=20).map(point).collect()], 1).unwrap();
        assert!(still.bounds().is_none());
        assert!(Ride::new(&[], 1).is_none());
    }

    #[test]
    fn writes_values_as_they_are_read() {
        assert_eq!(write_distance(999.7), "1.0 km");
        assert_eq!(write_metres(-1.3), "−1 m");
        assert_eq!(write_metres(-0.2), "0 m");
        assert_eq!(
            [350.0, 22.4, 22.6, 225.0].map(write_heading),
            ["N", "N", "NE", "SW"]
        );
    }
}
