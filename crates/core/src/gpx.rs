//! Reading where someone has been, from the GPX files that watches, phones and GPS loggers write.

use std::{
    fs::File,
    io::{self, BufReader, Read},
    path::{Path, PathBuf},
};

use jiff::{Timestamp, civil::DateTime, tz::TimeZone};
use walkdir::WalkDir;
use xml::{EventReader, reader::XmlEvent};

use crate::metadata::{Location, Position};

#[derive(Debug, thiserror::Error)]
pub enum GpxError {
    #[error("could not open {}", path.display())]
    Open { path: PathBuf, source: io::Error },
    #[error("{} is not a valid GPX file", path.display())]
    Invalid {
        path: PathBuf,
        // In a box, as it is much larger than the others.
        source: Box<xml::reader::Error>,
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
    let points = read_points(BufReader::new(file)).map_err(|source| GpxError::Invalid {
        path: path.to_owned(),
        source: Box::new(source),
    })?;
    let track = Track::new(points);
    if track.points.is_empty() {
        return Err(GpxError::NoTimes(path.to_owned()));
    }
    Ok(track)
}

/// Reads the points of all tracks that have a time and a place. Everything else in the file is skipped, as loggers add
/// things of their own.
fn read_points(file: impl Read) -> Result<Vec<TrackPoint>, xml::reader::Error> {
    let mut points = Vec::new();
    // The elements around the current position, from the outside in.
    let mut path: Vec<String> = Vec::new();
    let mut point = RawPoint::default();
    for event in EventReader::new(file) {
        match event? {
            XmlEvent::StartElement {
                name, attributes, ..
            } => {
                if name.local_name == "trkpt" {
                    let value = |name| {
                        let attribute = attributes
                            .iter()
                            .find(|other| other.name.local_name == name);
                        attribute.map(|attribute| attribute.value.clone())
                    };
                    point = RawPoint {
                        latitude: value("lat"),
                        longitude: value("lon"),
                        ..RawPoint::default()
                    };
                }
                path.push(name.local_name);
            }
            XmlEvent::Characters(text) => {
                // Only directly in a point, as extensions can use the same names.
                if let [.., parent, name] = path.as_slice()
                    && parent == "trkpt"
                {
                    match name.as_str() {
                        "time" => point.time = Some(text),
                        "ele" => point.elevation = Some(text),
                        _ => {}
                    }
                }
            }
            XmlEvent::EndElement { name } => {
                path.pop();
                if name.local_name == "trkpt" {
                    points.extend(std::mem::take(&mut point).parse());
                }
            }
            _ => {}
        }
    }
    Ok(points)
}

/// A point as it is written in the file.
#[derive(Default)]
struct RawPoint {
    latitude: Option<String>,
    longitude: Option<String>,
    elevation: Option<String>,
    time: Option<String>,
}

impl RawPoint {
    fn parse(self) -> Option<TrackPoint> {
        let number = |text: Option<String>| {
            let number = text?.trim().parse::<f64>().ok()?;
            number.is_finite().then_some(number)
        };
        let position = Position {
            latitude: number(self.latitude).filter(|latitude| latitude.abs() <= 90.0)?,
            longitude: number(self.longitude).filter(|longitude| longitude.abs() <= 180.0)?,
        };
        Some(TrackPoint {
            time: parse_time(self.time?.trim())?,
            location: Location {
                position,
                elevation: number(self.elevation),
            },
        })
    }
}

/// Reads a time, which is in UTC if it doesn't say otherwise.
fn parse_time(text: &str) -> Option<Timestamp> {
    let without_zone = || {
        let time: DateTime = text.parse().ok()?;
        TimeZone::UTC.to_timestamp(time).ok()
    };
    text.parse().ok().or_else(without_zone)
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
    fn skips_what_it_does_not_know() {
        // `course` and `speed` are how `GPSLogger` writes points while moving.
        let text = r#"<gpx version="1.0" creator="GPSLogger 138" xmlns="http://www.topografix.com/GPX/1/0">
            <wpt lat="5" lon="5"><time>2026-11-19T10:00:00Z</time></wpt>
            <trk><trkseg>
            <trkpt lat="13.8" lon="-61.05"><ele>2.5</ele><time>2026-11-19T17:25:58Z</time><course>81.5</course>
              <speed>1.2</speed><geoidheight>-39.0</geoidheight><hdop>0.9</hdop>
              <extensions><time>1999-01-01T00:00:00Z</time><ele>7</ele></extensions></trkpt>
            <trkpt lat="13.9" lon="-61.05"><ele>NaN</ele><time>2026-11-19T17:26:58</time></trkpt>
            <trkpt lat="NaN" lon="-61.05"><time>2026-11-19T17:27:58Z</time></trkpt>
            <trkpt lat="13.9" lon="-61.05"><time>yesterday</time></trkpt>
            </trkseg></trk></gpx>"#;
        let track = read_text(text).unwrap();
        let read = track.points().iter().map(|point| {
            let location = point.location;
            let time = point.time.to_string();
            (time, location.position.latitude, location.elevation)
        });
        let expected = [
            ("2026-11-19T17:25:58Z".to_owned(), 13.8, Some(2.5)),
            ("2026-11-19T17:26:58Z".to_owned(), 13.9, None),
        ];
        assert_eq!(read.collect::<Vec<_>>(), expected);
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
