//! Reading where someone has been, from the GPX files that watches, phones and GPS loggers write.

use std::{
    fs::File,
    io::{self, BufReader},
    path::{Path, PathBuf},
};

use jiff::Timestamp;
use walkdir::WalkDir;

use crate::metadata::{Location, Position};

#[derive(Debug, thiserror::Error)]
pub enum GpxError {
    #[error("could not open {}", path.display())]
    Open { path: PathBuf, source: io::Error },
    #[error("{} is not a valid GPX file", path.display())]
    Invalid {
        path: PathBuf,
        source: gpx::errors::GpxError,
    },
    /// Such as a route that was planned rather than recorded.
    #[error("{} doesn't say when anyone was where", .0.display())]
    NoTimes(PathBuf),
}

/// Where someone was at one moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackPoint {
    pub time: Timestamp,
    pub location: Location,
}

/// Where someone was over time.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Track {
    /// Each is later than the one before.
    points: Vec<TrackPoint>,
}

impl Track {
    /// Puts the points in order. Of several at the same moment, only the first counts.
    #[must_use]
    pub fn new(mut points: Vec<TrackPoint>) -> Self {
        points.sort_by_key(|point| point.time);
        points.dedup_by_key(|point| point.time);
        Self { points }
    }

    /// Joins tracks into one, which may overlap or have time between them.
    #[must_use]
    pub fn merge<'a>(tracks: impl IntoIterator<Item = &'a Self>) -> Self {
        let points = tracks.into_iter().flat_map(|track| &track.points);
        Self::new(points.copied().collect())
    }

    #[must_use]
    pub fn points(&self) -> &[TrackPoint] {
        &self.points
    }

    /// The point closest in time to this moment, or `None` if the track is empty.
    #[must_use]
    pub fn nearest(&self, time: Timestamp) -> Option<&TrackPoint> {
        let split = self.points.partition_point(|point| point.time < time);
        let around = &self.points[split.saturating_sub(1)..self.points.len().min(split + 1)];
        around
            .iter()
            .min_by_key(|point| time.duration_since(point.time).abs())
    }

    /// When it starts and ends, or `None` if it is empty.
    #[must_use]
    pub fn span(&self) -> Option<(Timestamp, Timestamp)> {
        Some((self.points.first()?.time, self.points.last()?.time))
    }
}

/// Reads all tracks in a GPX file as one. Points without a time are left out.
///
/// # Errors
///
/// Returns an error if the file can't be read, isn't GPX, or has no points with a time.
pub fn read(path: &Path) -> Result<Track, GpxError> {
    let file = File::open(path).map_err(|source| GpxError::Open {
        path: path.to_owned(),
        source,
    })?;
    let gpx = gpx::read(BufReader::new(file)).map_err(|source| GpxError::Invalid {
        path: path.to_owned(),
        source,
    })?;
    let segments = gpx.tracks.iter().flat_map(|track| &track.segments);
    let points = segments.flat_map(|segment| &segment.points);
    let track = Track::new(points.filter_map(track_point).collect());
    if track.points.is_empty() {
        return Err(GpxError::NoTimes(path.to_owned()));
    }
    Ok(track)
}

fn track_point(point: &gpx::Waypoint) -> Option<TrackPoint> {
    let time = point.time?.format().ok()?.parse().ok()?;
    let place = point.point();
    Some(TrackPoint {
        time,
        location: Location {
            position: Position {
                latitude: place.y(),
                longitude: place.x(),
            },
            elevation: point.elevation.filter(|elevation| elevation.is_finite()),
        },
    })
}

/// Finds the GPX files in these folders and their subfolders. A folder that can't be read counts as empty.
#[must_use]
pub fn find(folders: &[PathBuf]) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = folders
        .iter()
        .flat_map(|folder| WalkDir::new(folder).into_iter().filter_map(Result::ok))
        .filter(|entry| entry.file_type().is_file() && is_gpx(entry.path()))
        .map(walkdir::DirEntry::into_path)
        .collect();
    files.sort();
    // One folder can be inside another.
    files.dedup();
    files
}

fn is_gpx(path: &Path) -> bool {
    path.extension()
        .is_some_and(|end| end.eq_ignore_ascii_case("gpx"))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn read_text(text: &str) -> Result<Track, GpxError> {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.gpx");
        fs::write(&path, text).unwrap();
        read(&path)
    }

    /// As the Android app `GPSLogger` writes them, but with the segments out of order.
    const LOGGED: &str = r#"<?xml version="1.0" encoding="UTF-8" ?>
        <gpx version="1.0" creator="GPSLogger 138" xmlns="http://www.topografix.com/GPX/1/0">
        <time>2026-10-11T06:00:00.270Z</time><trk><name>20261011</name>
        <trkseg><trkpt lat="-1.2921" lon="36.8219"><ele>1912.5</ele><time>2026-10-11T07:00:00.500Z</time><src>gps</src></trkpt></trkseg>
        <trkseg>
          <trkpt lat="-1.2900" lon="36.8000"><time>2026-10-11T09:00:00+03:00</time><src>network</src></trkpt>
          <trkpt lat="-1.3000" lon="36.8100"></trkpt>
        </trkseg></trk></gpx>"#;

    #[test]
    fn reads_the_points_with_a_time_in_order() {
        let track = read_text(LOGGED).unwrap();
        let expected = [
            ("2026-10-11T06:00:00Z", -1.29, 36.8, None),
            ("2026-10-11T07:00:00.5Z", -1.2921, 36.8219, Some(1912.5)),
        ];
        let expected = expected.map(|(time, latitude, longitude, elevation)| TrackPoint {
            time: time.parse().unwrap(),
            location: Location {
                position: Position {
                    latitude,
                    longitude,
                },
                elevation,
            },
        });
        assert_eq!(track.points(), expected);
        assert_eq!(track.span(), Some((expected[0].time, expected[1].time)));
        assert_eq!(Track::merge([&track, &track]), track);
    }

    #[test]
    fn says_what_is_wrong_with_a_file() {
        let planned = r#"<gpx version="1.1" creator="me" xmlns="http://www.topografix.com/GPX/1/1"><trk><trkseg>
            <trkpt lat="1" lon="2"></trkpt></trkseg></trk></gpx>"#;
        assert!(matches!(read_text(planned), Err(GpxError::NoTimes(_))));
        assert!(matches!(read_text("hello"), Err(GpxError::Invalid { .. })));
        let missing = read(Path::new("/nowhere/a.gpx"));
        assert!(matches!(missing, Err(GpxError::Open { .. })));
    }

    #[test]
    fn finds_each_file_once() {
        let folder = tempfile::tempdir().unwrap();
        let inner = folder.path().join("2026");
        fs::create_dir(&inner).unwrap();
        for name in ["b.GPX", "2026/a.gpx", "notes.txt"] {
            fs::write(folder.path().join(name), "").unwrap();
        }
        let folders = [folder.path().to_owned(), inner.clone(), "/nowhere".into()];
        let expected = [inner.join("a.gpx"), folder.path().join("b.GPX")];
        assert_eq!(find(&folders), expected);
    }
}
