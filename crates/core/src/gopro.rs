//! What the GPS of a GoPro recorded during a video: where and when it was filmed, and the way it went.

use std::{path::Path, time::Duration};

use jiff::{SignedDuration, Timestamp};
pub use picha_telemetry::mp4::Mp4Error;
use picha_telemetry::{GpsPoint, Recording};

use crate::{
    gpx::{Track, TrackPoint},
    metadata::{Location, Position},
};

/// The GPS records up to 18 points a second, but a track only needs one of them.
const TRACK_STEP: SignedDuration = SignedDuration::from_secs(1);
/// How long before or after a frame there has to be a point, to say where the frame was filmed.
const FRAME_REACH: Duration = Duration::from_secs(10);

/// The reliable GPS points of a video. There is at least one.
#[derive(Debug, Clone, PartialEq)]
pub struct Gps {
    points: Vec<GpsPoint>,
}

/// Where and when something was filmed, going by the GPS.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Filmed {
    pub time: Timestamp,
    pub location: Location,
}

impl Gps {
    /// Reads the telemetry of a video. Returns `None` if it has none, or if the GPS never knew where it was.
    ///
    /// This reads from all over the file, so it must not run on a thread that has to stay responsive.
    ///
    /// # Errors
    ///
    /// Returns an error if the file can't be read, or isn't a complete MP4.
    pub fn read(video: &Path) -> Result<Option<Self>, Mp4Error> {
        match Recording::open(video) {
            Ok(recording) => Ok(Self::new(&recording)),
            Err(Mp4Error::NoTelemetry) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn new(recording: &Recording) -> Option<Self> {
        let points = recording.stretches().concat();
        (!points.is_empty()).then_some(Self { points })
    }

    /// When the video started, and the first place that is known.
    ///
    /// Returns `None` only for a time that is out of range.
    #[must_use]
    pub fn start(&self) -> Option<Filmed> {
        let (first, last) = (self.points.first()?, self.points.last()?);
        // The GPS can take a while to find its place. In a time lapse, more time went by than the video shows.
        let shown = last.video_time.saturating_sub(first.video_time);
        let passed = last.time.duration_since(first.time);
        let pace = if shown < Duration::from_secs(1) {
            1.0
        } else {
            (passed.as_secs_f64() / shown.as_secs_f64()).max(0.0)
        };
        let before = SignedDuration::try_from_secs_f64(first.video_time.as_secs_f64() * pace);
        Some(Filmed {
            time: first.time.checked_sub(before.ok()?).ok()?,
            location: location(first),
        })
    }

    /// Where the camera was at this time from the start of the video, or `None` if the GPS didn't know.
    #[must_use]
    pub fn at(&self, position: Duration) -> Option<Location> {
        let split = self
            .points
            .partition_point(|point| point.video_time < position);
        let around = &self.points[split.saturating_sub(1)..self.points.len().min(split + 1)];
        around
            .iter()
            .map(|point| (point.video_time.abs_diff(position), point))
            .min_by_key(|(away, _)| *away)
            .filter(|(away, _)| *away <= FRAME_REACH)
            .map(|(_, point)| location(point))
    }

    /// The way it went, to find out where photos from other cameras were taken.
    #[must_use]
    pub fn track(&self) -> Track {
        let mut points: Vec<TrackPoint> = Vec::new();
        for point in &self.points {
            let is_due = points
                .last()
                .is_none_or(|last| point.time.duration_since(last.time).abs() >= TRACK_STEP);
            if is_due {
                points.push(TrackPoint {
                    time: point.time,
                    location: location(point),
                });
            }
        }
        Track::new(points)
    }
}

fn location(point: &GpsPoint) -> Location {
    Location {
        position: Position {
            latitude: point.latitude,
            longitude: point.longitude,
        },
        elevation: Some(point.altitude),
    }
}

#[cfg(test)]
mod tests {
    use picha_telemetry::Fix;

    use super::*;

    const NOON: Timestamp = Timestamp::constant(1_791_720_000, 0);

    /// A point this many seconds into the video, recorded this many seconds after noon.
    fn point(video: f64, passed: f64, latitude: f64) -> GpsPoint {
        GpsPoint {
            video_time: Duration::from_secs_f64(video),
            time: NOON + SignedDuration::from_secs_f64(passed),
            latitude,
            longitude: 36.8,
            altitude: 1700.0,
            speed: 0.0,
            speed_3d: 0.0,
            dilution: 1.2,
            fix: Fix::ThreeD,
        }
    }

    fn gps(points: Vec<GpsPoint>) -> Option<Gps> {
        Gps::new(&Recording {
            gps: points,
            ..Recording::default()
        })
    }

    #[test]
    fn works_out_the_start_from_the_first_reliable_point() {
        let lost = GpsPoint {
            fix: Fix::None,
            ..point(0.0, -9999.0, 0.0)
        };
        let points = (0..5).map(|n| point(4.0 + f64::from(n), 4.0 + f64::from(n), -1.29));
        let start = gps([lost].into_iter().chain(points).collect())
            .unwrap()
            .start()
            .unwrap();
        assert_eq!(start.time, NOON);
        assert_eq!(start.location, location(&point(4.0, 4.0, -1.29)));
        assert_eq!(gps(vec![lost]), None);
    }

    #[test]
    fn a_time_lapse_starts_earlier_than_its_video_time_says() {
        // Each second of the video shows 10.
        let points = (5..50).map(|n| point(f64::from(n) / 10.0, f64::from(n), -1.29));
        let start = gps(points.collect()).unwrap().start().unwrap();
        assert_eq!(start.time, NOON);
    }

    #[test]
    fn finds_the_place_of_a_frame() {
        let points = (0..4).map(|n| point(f64::from(n), f64::from(n), -1.29 - f64::from(n) * 1e-5));
        let gps = gps(points.collect()).unwrap();
        let latitude = |seconds| Some(gps.at(Duration::from_secs_f64(seconds))?.position.latitude);
        assert_eq!(latitude(0.0), Some(-1.29));
        assert_eq!(latitude(2.2), Some(-1.29 - 2e-5));
        assert_eq!(latitude(12.0), Some(-1.29 - 3e-5));
        assert_eq!(latitude(14.0), None);
    }

    #[test]
    fn a_track_has_a_point_for_each_second() {
        let points = (0..40).map(|n| point(f64::from(n) / 10.0, f64::from(n) / 10.0, -1.29));
        assert_eq!(gps(points.collect()).unwrap().track().points().len(), 4);
    }
}
