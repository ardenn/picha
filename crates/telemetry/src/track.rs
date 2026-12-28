//! Working out where a recording went, how far and how fast, from GPS points that aren't all right.

use crate::GpsPoint;

/// The mean radius of the Earth, in metres.
const EARTH_RADIUS: f64 = 6_371_000.0;
/// After this many seconds without a point, what follows is a new stretch.
const MAX_GAP: f64 = 2.0;
/// A stretch has to last this many seconds. When the GPS has just found its place again, it can be wrong for a moment.
const MIN_LENGTH: f64 = 2.0;
/// A stretch of this many seconds is right about how fast and how high the camera went. A shorter one has to fit in, as
/// a GPS that hardly receives anything, such as under water, can be wrong for several seconds without contradicting
/// itself.
const TRUSTED_LENGTH: f64 = 10.0;
/// A short stretch can be this many times as fast as the fastest that is trusted, and then `EXTRA_SPEED` more.
const SPEED_FACTOR: f64 = 2.0;
/// In m/s. Otherwise, setting off after standing still would be too fast.
const EXTRA_SPEED: f64 = 3.0;
/// How far a short stretch can be above or below all that is trusted, in metres.
const EXTRA_HEIGHT: f64 = 100.0;
/// How much the speed can differ from the distance between two points, in m/s.
const MAX_DIFFERENCE: f64 = 5.5;
/// The distance only counts once it is this many metres, as the position wanders while standing still.
const MIN_DISTANCE: f64 = 5.0;
/// The same for going up, where the GPS is less precise.
const MIN_CLIMB: f64 = 5.0;

/// What a track comes to.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Totals {
    /// In metres. What is between two stretches doesn't count.
    pub distance: f64,
    /// In m/s.
    pub max_speed: f64,
    /// All the metres that it went up, without those that it went down.
    pub climb: f64,
}

/// Splits points into stretches where each follows from the one before, and leaves out what is too short to trust.
///
/// Two points belong together if the distance between them agrees with the speed, which the GPS measures separately.
pub(crate) fn stretches<'a>(points: impl Iterator<Item = &'a GpsPoint>) -> Vec<Vec<GpsPoint>> {
    let mut stretches: Vec<Vec<GpsPoint>> = Vec::new();
    for point in points {
        match stretches.last_mut() {
            Some(stretch) if stretch.last().is_some_and(|last| follows(last, point)) => {
                stretch.push(*point);
            }
            _ => stretches.push(vec![*point]),
        }
    }
    stretches.retain(|stretch| length(stretch) >= MIN_LENGTH);
    leave_out_unlikely(&mut stretches);
    stretches
}

/// Leaves out short stretches that are much faster, higher or lower than the longer ones. Without any of those, there
/// is nothing to compare with, and all of them stay.
fn leave_out_unlikely(stretches: &mut Vec<Vec<GpsPoint>>) {
    let is_trusted = |stretch: &[GpsPoint]| length(stretch) >= TRUSTED_LENGTH;
    let trusted = stretches.iter().filter(|stretch| is_trusted(stretch));
    let limits = trusted.flatten().fold(None, |limits, point| {
        let (speed, low, high) = limits.unwrap_or((point.speed, point.altitude, point.altitude));
        let speed = point.speed.max(speed);
        Some((speed, point.altitude.min(low), point.altitude.max(high)))
    });
    let Some((speed, low, high)) = limits else {
        return;
    };
    let speeds = ..=speed * SPEED_FACTOR + EXTRA_SPEED;
    let heights = low - EXTRA_HEIGHT..=high + EXTRA_HEIGHT;
    let is_likely =
        |point: &GpsPoint| speeds.contains(&point.speed) && heights.contains(&point.altitude);
    stretches.retain(|stretch| is_trusted(stretch) || stretch.iter().all(is_likely));
}

/// How long a stretch took, in seconds.
fn length(stretch: &[GpsPoint]) -> f64 {
    match stretch {
        [first, .., last] => seconds_between(first, last),
        _ => 0.0,
    }
}

fn follows(last: &GpsPoint, next: &GpsPoint) -> bool {
    // The clock of older cameras jumps a little between packets, even backwards.
    let seconds = seconds_between(last, next).abs();
    let difference = (distance(last, next) - next.speed * seconds).abs();
    seconds <= MAX_GAP && difference <= MAX_DIFFERENCE.max(next.speed / 2.0) * seconds.max(0.1)
}

/// By the clock, as a time lapse has much less video than that.
fn seconds_between(first: &GpsPoint, second: &GpsPoint) -> f64 {
    second.time.duration_since(first.time).as_secs_f64()
}

/// The distance over the ground, in metres.
#[must_use]
pub fn distance(from: &GpsPoint, to: &GpsPoint) -> f64 {
    let half = |from: f64, to: f64| ((to - from).to_radians() / 2.0).sin().powi(2);
    let across = from.latitude.to_radians().cos() * to.latitude.to_radians().cos();
    let share = half(from.latitude, to.latitude) + across * half(from.longitude, to.longitude);
    2.0 * EARTH_RADIUS * share.sqrt().min(1.0).asin()
}

/// Adds up stretches, or returns `None` if there are none.
#[must_use]
pub fn totals(stretches: &[Vec<GpsPoint>]) -> Option<Totals> {
    if stretches.is_empty() {
        return None;
    }
    let mut totals = Totals::default();
    for stretch in stretches {
        let Some(mut place) = stretch.first() else {
            continue;
        };
        let mut lowest = place.altitude;
        for point in stretch {
            totals.max_speed = totals.max_speed.max(point.speed);
            let moved = distance(place, point);
            if moved >= MIN_DISTANCE {
                totals.distance += moved;
                place = point;
            }
            if point.altitude - lowest >= MIN_CLIMB {
                totals.climb += point.altitude - lowest;
                lowest = point.altitude;
            }
            lowest = lowest.min(point.altitude);
        }
    }
    Some(totals)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Duration;

    use jiff::{SignedDuration, Timestamp};

    use super::*;
    use crate::Fix;

    /// A point this many seconds into a ride to the north, at 10 m/s.
    pub(crate) fn point(seconds: u32) -> GpsPoint {
        GpsPoint {
            video_time: Duration::from_secs(seconds.into()),
            time: Timestamp::UNIX_EPOCH + SignedDuration::from_secs(seconds.into()),
            latitude: f64::from(seconds) * 10.0 / 111_195.0,
            longitude: 36.0,
            altitude: 100.0,
            speed: 10.0,
            speed_3d: 10.0,
            dilution: 1.0,
            fix: Fix::ThreeD,
        }
    }

    fn lengths(points: &[GpsPoint]) -> Vec<usize> {
        stretches(points.iter()).iter().map(Vec::len).collect()
    }

    #[test]
    fn measures_distances() {
        assert!((distance(&point(0), &point(10)) - 100.0).abs() < 0.1);
        assert!(distance(&point(3), &point(3)).abs() < 1e-6);
    }

    #[test]
    fn splits_where_the_gps_was_lost() {
        let points: Vec<_> = (0..5).chain(20..30).map(point).collect();
        assert_eq!(lengths(&points), [5, 10]);
    }

    #[test]
    fn leaves_out_a_moment_of_nonsense() {
        // Comes back with a speed that isn't right, and then jumps to where it really is.
        let mut wrong = [20, 21].map(point);
        for point in &mut wrong {
            point.speed = 75.0;
            point.longitude += 0.1;
        }
        let points: Vec<_> = (0..5)
            .map(point)
            .chain(wrong)
            .chain((22..30).map(point))
            .collect();
        assert_eq!(lengths(&points), [5, 8]);
        assert_eq!(lengths(&[point(0)]), [0; 0]);
    }

    #[test]
    fn a_clock_that_jumps_a_little_is_no_gap() {
        let mut points: Vec<_> = (0..6).map(point).collect();
        let mut back = points[2];
        back.time -= SignedDuration::from_millis(10);
        points.insert(3, back);
        assert_eq!(lengths(&points), [7]);
    }

    /// Points for each second, at this speed and altitude.
    fn ride(seconds: std::ops::Range<u32>, speed: f64, altitude: f64) -> Vec<GpsPoint> {
        let ride = seconds.map(|second| GpsPoint {
            latitude: f64::from(second) * speed / 111_195.0,
            altitude,
            speed,
            ..point(second)
        });
        ride.collect()
    }

    #[test]
    fn a_short_stretch_has_to_fit_in_with_the_long_ones() {
        let with = |short: Vec<GpsPoint>| lengths(&[ride(0..20, 2.0, 5.0), short].concat());
        assert_eq!(with(ride(60..66, 6.0, 5.0)), [20, 6]);
        assert_eq!(with(ride(60..66, 50.0, 5.0)), [20]);
        assert_eq!(with(ride(60..66, 2.0, 1500.0)), [20]);
        assert_eq!(with(ride(60..66, 2.0, -400.0)), [20]);
        // This is long enough to be right.
        assert_eq!(with(ride(60..80, 50.0, 1500.0)), [20, 20]);
        // There is nothing to compare these with.
        let short = [ride(0..5, 2.0, 5.0), ride(60..66, 50.0, 1500.0)].concat();
        assert_eq!(lengths(&short), [5, 6]);
    }

    #[test]
    fn adds_up_the_stretches() {
        let mut points: Vec<_> = (0..5).chain(20..30).map(point).collect();
        // Goes up by 8 metres, down by 20 and up by 6, with some noise.
        let altitudes = [
            100, 104, 108, 107, 108, 88, 90, 87, 88, 91, 94, 93, 94, 94, 94,
        ];
        for (point, altitude) in points.iter_mut().zip(altitudes) {
            point.altitude = altitude.into();
        }
        let totals = totals(&stretches(points.iter())).unwrap();
        assert!((totals.distance - 130.0).abs() < 0.5, "{totals:?}");
        assert!((totals.max_speed - 10.0).abs() < 1e-9);
        assert!((totals.climb - 15.0).abs() < 1e-9, "{totals:?}");
    }

    #[test]
    fn standing_still_is_no_distance() {
        let points: Vec<_> = (0..60)
            .map(|seconds| GpsPoint {
                latitude: f64::from(seconds % 2) * 2.0 / 111_195.0,
                speed: 0.1,
                ..point(seconds)
            })
            .collect();
        let totals = totals(&stretches(points.iter())).unwrap();
        assert!(totals.distance.abs() < 1e-9);
    }
}
