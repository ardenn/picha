//! `picha telemetry`.

use std::{
    fs::File,
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, bail};
use picha_core::{
    CancellationToken,
    exiftool::Exiftool,
    make_video::{self, Colours, NewVideo},
};
use picha_telemetry::{Recording, chapters::find_chapters, export::Format, track::totals};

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

    // Only CSV has the points where the camera wasn't sure.
    if (gpx.is_some() || geojson.is_some()) && recording.stretches().is_empty() {
        bail!("the camera never knew where it was, so there is no track to save");
    }
    let files = [
        (gpx, Format::Gpx),
        (geojson, Format::GeoJson),
        (csv, Format::Csv),
    ];
    for (path, format) in files {
        if let Some(path) = path {
            save(&recording, path, format)?;
        }
    }
    Ok(())
}

pub async fn save_overlay(video: PathBuf, copy: PathBuf) -> anyhow::Result<()> {
    let (exiftool, task) = Exiftool::new();
    tokio::spawn(task);
    let new = NewVideo {
        video,
        copy: copy.clone(),
        replace: false,
        speed: 1,
        telemetry: Some(Colours::default()),
    };
    let on_progress = |done: f64| {
        // Only for the user to see, so it doesn't matter if it fails.
        let mut output = io::stderr();
        let _ = write!(output, "\rMaking the copy: {:.0}%", done * 100.0);
        let _ = output.flush();
    };
    let cancel = CancellationToken::new();
    tokio::spawn({
        let cancel = cancel.clone();
        async move {
            // Stopping at once would leave an unfinished copy behind, which can be huge.
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel.cancel();
            }
        }
    });
    let result = make_video::save(&exiftool, new, on_progress, cancel).await;
    eprintln!();
    result.context("could not save the video with its telemetry")?;
    println!("Saved {}", copy.display());
    Ok(())
}

fn save(recording: &Recording, path: &Path, format: Format) -> anyhow::Result<()> {
    // Fails if there is a file already, which could even be the video.
    let file =
        File::create_new(path).with_context(|| format!("could not create {}", path.display()))?;
    let mut file = BufWriter::new(file);
    format
        .write(recording, &mut file)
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

    let stretches = recording.stretches();
    let reliable: Vec<_> = stretches.iter().flatten().collect();
    let all = recording.gps.len();
    lines.push(format!("GPS points: {all}, {} reliable", reliable.len()));
    if let [first, .., last] = reliable[..] {
        lines.push(format!("From {:.0} to {:.0}", first.time, last.time));
    }
    if let Some(totals) = totals(&stretches) {
        lines.push(format!("Distance: {:.1} km", totals.distance / 1000.0));
        lines.push(format!("Highest speed: {:.1} km/h", totals.max_speed * 3.6));
        lines.push(format!("Elevation gain: {:.0} m", totals.climb));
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
        save(&Recording::default(), &path, Format::Csv).unwrap();
        fs::write(&path, "something else").unwrap();
        save(&Recording::default(), &path, Format::Csv).unwrap_err();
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
