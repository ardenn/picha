//! Writing the GPS points of a recording for other programs.

use std::{
    io::{self, Write},
    path::Path,
};

use serde_json::json;

use crate::{Fix, Recording};

/// A kind of file to write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Where it went, for maps and for geotagging.
    Gpx,
    /// All points, for spreadsheets.
    Csv,
    /// Where it went, for maps.
    GeoJson,
}

impl Format {
    /// Goes by the extension, or returns `None` if it is another one.
    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()?.to_lowercase().as_str() {
            "gpx" => Some(Self::Gpx),
            "csv" => Some(Self::Csv),
            "geojson" | "json" => Some(Self::GeoJson),
            _ => None,
        }
    }

    /// Writes a recording in this format.
    ///
    /// # Errors
    ///
    /// Returns an error if `file` can't be written to.
    pub fn write(self, recording: &Recording, file: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Gpx => write_gpx(recording, file),
            Self::Csv => write_csv(recording, file),
            Self::GeoJson => write_geojson(recording, file),
        }
    }
}

/// Writes where it went as a GPX track, with a segment for each stretch.
///
/// # Errors
///
/// Returns an error if `file` can't be written to.
pub fn write_gpx(recording: &Recording, file: &mut impl Write) -> io::Result<()> {
    writeln!(file, r#"<?xml version="1.0" encoding="UTF-8"?>"#)?;
    writeln!(
        file,
        r#"<gpx version="1.1" creator="Picha" xmlns="http://www.topografix.com/GPX/1/1">"#
    )?;
    writeln!(file, "<trk>")?;
    for stretch in recording.stretches() {
        writeln!(file, "<trkseg>")?;
        for point in stretch {
            writeln!(
                file,
                r#"<trkpt lat="{}" lon="{}"><ele>{}</ele><time>{}</time><hdop>{}</hdop></trkpt>"#,
                point.latitude, point.longitude, point.altitude, point.time, point.dilution
            )?;
        }
        writeln!(file, "</trkseg>")?;
    }
    writeln!(file, "</trk>")?;
    writeln!(file, "</gpx>")
}

/// Writes all points as CSV, with their fix and dilution of precision to tell the unreliable ones by.
///
/// # Errors
///
/// Returns an error if `file` can't be written to.
pub fn write_csv(recording: &Recording, file: &mut impl Write) -> io::Result<()> {
    writeln!(
        file,
        "video_s,time,latitude,longitude,altitude_m,speed_m_s,speed_3d_m_s,dilution,fix"
    )?;
    for point in &recording.gps {
        let fix = match point.fix {
            Fix::None => "none",
            Fix::TwoD => "2d",
            Fix::ThreeD => "3d",
        };
        writeln!(
            file,
            "{:.3},{},{},{},{},{},{},{},{fix}",
            point.video_time.as_secs_f64(),
            point.time,
            point.latitude,
            point.longitude,
            point.altitude,
            point.speed,
            point.speed_3d,
            point.dilution
        )?;
    }
    Ok(())
}

/// Writes where it went as `GeoJSON`, with a line for each stretch.
///
/// # Errors
///
/// Returns an error if `file` can't be written to.
pub fn write_geojson(recording: &Recording, file: &mut impl Write) -> io::Result<()> {
    let stretches = recording.stretches();
    // Longitude comes first, unlike in most other places.
    let lines: Vec<Vec<[f64; 3]>> = stretches
        .iter()
        .map(|stretch| {
            let points = stretch.iter();
            points
                .map(|point| [point.longitude, point.latitude, point.altitude])
                .collect()
        })
        .collect();
    let times: Vec<Vec<String>> = stretches
        .iter()
        .map(|stretch| stretch.iter().map(|point| point.time.to_string()).collect())
        .collect();
    let feature = json!({
        "type": "Feature",
        // The format has no times of its own. This is where most programs put them.
        "properties": { "coordTimes": times },
        "geometry": { "type": "MultiLineString", "coordinates": lines },
    });
    serde_json::to_writer(&mut *file, &feature)?;
    writeln!(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GpsPoint, track::tests::point};

    /// Two stretches, with a point without a fix in between.
    fn recording() -> Recording {
        let lost = GpsPoint {
            fix: Fix::None,
            ..point(5)
        };
        let mut gps: Vec<_> = (0..4).chain(10..14).map(point).collect();
        gps.insert(4, lost);
        Recording {
            gps,
            ..Recording::default()
        }
    }

    fn written(format: Format) -> String {
        let mut file = Vec::new();
        format.write(&recording(), &mut file).unwrap();
        String::from_utf8(file).unwrap()
    }

    #[test]
    fn writes_stretches_as_gpx() {
        let gpx = written(Format::Gpx);
        assert_eq!(gpx.matches("<trkseg>").count(), 2);
        assert_eq!(gpx.matches("<trkpt").count(), 8);
        let point = r#"<trkpt lat="0" lon="36"><ele>100</ele><time>1970-01-01T00:00:00Z</time>"#;
        assert!(gpx.contains(point), "{gpx}");
    }

    #[test]
    fn writes_all_points_as_csv() {
        let csv = written(Format::Csv);
        let lines: Vec<&str> = csv.lines().skip(1).collect();
        assert_eq!(lines.len(), 9);
        assert_eq!(lines[0], "0.000,1970-01-01T00:00:00Z,0,36,100,10,10,1,3d");
        assert!(lines[4].ends_with(",none"), "{csv}");
    }

    #[test]
    fn writes_stretches_as_geojson() {
        let feature: serde_json::Value = serde_json::from_str(&written(Format::GeoJson)).unwrap();
        let lines = feature["geometry"]["coordinates"].as_array().unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0][0], json!([36.0, 0.0, 100.0]));
        let times = &feature["properties"]["coordTimes"];
        assert_eq!(times[1][0], "1970-01-01T00:00:10Z");
    }

    #[test]
    fn goes_by_the_extension() {
        let format = |name: &str| Format::from_path(Path::new(name));
        assert_eq!(format("ride.GPX"), Some(Format::Gpx));
        assert_eq!(format("ride.geojson"), Some(Format::GeoJson));
        assert_eq!(format("GX010001.MP4"), None);
        assert_eq!(format("ride"), None);
    }
}
