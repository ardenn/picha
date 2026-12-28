//! `picha telemetry`.

use std::{
    fs::File,
    io::{self, BufWriter, Write},
    path::Path,
};

use anyhow::{Context, bail};
use picha_telemetry::{Recording, chapters::find_chapters, export};

type Export = fn(&Recording, &mut BufWriter<File>) -> io::Result<()>;

pub fn run(
    video: &Path,
    gpx: Option<&Path>,
    csv: Option<&Path>,
    geojson: Option<&Path>,
) -> anyhow::Result<()> {
    let chapters =
        find_chapters(video).with_context(|| format!("could not look for {}", video.display()))?;
    let mut recording = Recording::default();
    for chapter in &chapters {
        let next = Recording::open(chapter)
            .with_context(|| format!("could not read {}", chapter.display()))?;
        recording.append(next);
    }
    println!("{}", describe(&recording, chapters.len()));

    let tracks = [
        (gpx, export::write_gpx as Export),
        (geojson, export::write_geojson),
    ];
    for (path, write) in tracks {
        let Some(path) = path else { continue };
        // Neither format can have a line with fewer points.
        if recording.reliable_gps().nth(1).is_none() {
            bail!("the camera never knew where it was, so there is no track to save");
        }
        save(&recording, path, write)?;
    }
    if let Some(path) = csv {
        save(&recording, path, export::write_csv)?;
    }
    Ok(())
}

fn save(recording: &Recording, path: &Path, write: Export) -> anyhow::Result<()> {
    // Fails if there is a file already, which could even be the video.
    let file =
        File::create_new(path).with_context(|| format!("could not create {}", path.display()))?;
    let mut file = BufWriter::new(file);
    write(recording, &mut file)
        .and_then(|()| file.flush())
        .with_context(|| format!("could not write {}", path.display()))?;
    println!("Saved {}", path.display());
    Ok(())
}

fn describe(recording: &Recording, chapters: usize) -> String {
    let camera = recording.camera.as_deref().unwrap_or("Unknown camera");
    let seconds = recording.duration.as_secs();
    let length = format!("{} min {} s", seconds / 60, seconds % 60);
    let mut lines = vec![match chapters {
        1 => format!("{camera}, {length}"),
        _ => format!("{camera}, {length} in {chapters} chapters"),
    }];

    let reliable: Vec<_> = recording.reliable_gps().collect();
    let all = recording.gps.len();
    lines.push(format!("GPS points: {all}, {} reliable", reliable.len()));
    if let [first, .., last] = reliable[..] {
        lines.push(format!("From {:.0} to {:.0}", first.time, last.time));
    }

    let readings = recording.acceleration.len();
    lines.push(format!("Accelerometer readings: {readings}"));
    let readings = recording.rotation.len();
    lines.push(format!("Gyroscope readings: {readings}"));
    let damaged = recording.damaged_packets;
    if damaged > 0 {
        lines.push(format!("Damaged packets, only read in part: {damaged}"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn never_replaces_a_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("ride.csv");
        save(&Recording::default(), &path, export::write_csv).unwrap();
        fs::write(&path, "something else").unwrap();
        save(&Recording::default(), &path, export::write_csv).unwrap_err();
        assert_eq!(fs::read_to_string(&path).unwrap(), "something else");
    }

    #[test]
    fn describes_a_recording_without_gps() {
        let recording = Recording {
            camera: Some("HERO13 Black".into()),
            duration: std::time::Duration::from_secs(754),
            ..Recording::default()
        };
        let expected = "HERO13 Black, 12 min 34 s in 2 chapters\nGPS points: 0, 0 reliable\n\
            Accelerometer readings: 0\nGyroscope readings: 0";
        assert_eq!(describe(&recording, 2), expected);
    }
}
