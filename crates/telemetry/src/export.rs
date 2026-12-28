//! Writing the GPS points of a recording for other programs.

use std::io::{self, Write};

use serde_json::json;

use crate::{Fix, Recording};

/// Writes the reliable points as a GPX track.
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
    writeln!(file, "<trk><trkseg>")?;
    for point in recording.reliable_gps() {
        writeln!(
            file,
            r#"<trkpt lat="{}" lon="{}"><ele>{}</ele><time>{}</time><hdop>{}</hdop></trkpt>"#,
            point.latitude, point.longitude, point.altitude, point.time, point.dilution
        )?;
    }
    writeln!(file, "</trkseg></trk>")?;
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

/// Writes the reliable points as one line in GeoJSON.
///
/// # Errors
///
/// Returns an error if `file` can't be written to.
pub fn write_geojson(recording: &Recording, file: &mut impl Write) -> io::Result<()> {
    // Longitude comes first, unlike in most other places.
    let places: Vec<[f64; 3]> = recording
        .reliable_gps()
        .map(|point| [point.longitude, point.latitude, point.altitude])
        .collect();
    let times: Vec<String> = recording
        .reliable_gps()
        .map(|point| point.time.to_string())
        .collect();
    let line = json!({
        "type": "Feature",
        // The format has no times of its own. This is where most programs put them.
        "properties": { "coordTimes": times },
        "geometry": { "type": "LineString", "coordinates": places },
    });
    serde_json::to_writer(&mut *file, &line)?;
    writeln!(file)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::GpsPoint;

    /// One reliable point, and one without a fix.
    fn recording() -> Recording {
        let point = GpsPoint {
            video_time: Duration::from_millis(1500),
            time: "2026-01-04T12:00:00.1Z".parse().unwrap(),
            latitude: -1.2864,
            longitude: 36.8172,
            altitude: 1795.0,
            speed: 5.0,
            speed_3d: 5.1,
            dilution: 1.5,
            fix: Fix::ThreeD,
        };
        let lost = GpsPoint {
            fix: Fix::None,
            ..point
        };
        Recording {
            gps: vec![point, lost],
            ..Recording::default()
        }
    }

    fn written(write: impl Fn(&Recording, &mut Vec<u8>) -> io::Result<()>) -> String {
        let mut file = Vec::new();
        write(&recording(), &mut file).unwrap();
        String::from_utf8(file).unwrap()
    }

    #[test]
    fn writes_reliable_points_as_gpx() {
        let gpx = written(write_gpx);
        assert_eq!(gpx.matches("<trkpt").count(), 1);
        let point = r#"<trkpt lat="-1.2864" lon="36.8172"><ele>1795</ele><time>2026-01-04T12:00:00.1Z</time>"#;
        assert!(gpx.contains(point), "{gpx}");
    }

    #[test]
    fn writes_all_points_as_csv() {
        let csv = written(write_csv);
        let lines: Vec<&str> = csv.lines().skip(1).collect();
        let point = "1.500,2026-01-04T12:00:00.1Z,-1.2864,36.8172,1795,5,5.1,1.5";
        assert_eq!(lines, [format!("{point},3d"), format!("{point},none")]);
    }

    #[test]
    fn writes_reliable_points_as_geojson() {
        let line: serde_json::Value = serde_json::from_str(&written(write_geojson)).unwrap();
        let places = &line["geometry"]["coordinates"];
        assert_eq!(*places, json!([[36.8172, -1.2864, 1795.0]]));
        let times = &line["properties"]["coordTimes"];
        assert_eq!(*times, json!(["2026-01-04T12:00:00.1Z"]));
    }
}
