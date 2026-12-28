//! Finding out what is special about a video, such as that it is meant to be played slowly.

use std::path::{Path, PathBuf};

use crate::{
    database::{Database, DatabaseError},
    media::MediaKind,
    metadata::{self, MetadataError},
    scan::MediaFile,
};

/// How many files are read at once. Starting `exiftool` takes longer than reading a video with it.
const BATCH: usize = 50;
/// From this many frames a second, a video is meant to be slowed down. Up to 60 is also used for normal ones.
const SLOW_MOTION: f64 = 99.0;

/// The number GoPro gives a video made in its Burst Slo-Mo mode. It isn't documented, but every such video of a HERO13 has
/// it, and none of the others.
const BURST_SLO_MO: f64 = 36.0;

/// Something that makes a video more than an ordinary one. A video can have several.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Special {
    /// Filmed with enough frames to be played slowly.
    SlowMotion {
        frame_rate: f64,
        /// Whether it is from the mode that GoPro calls Burst Slo-Mo.
        is_burst: bool,
    },
    /// Sped up by a GoPro, which also steadies it.
    TimeWarp {
        /// How many times faster than it was, or `None` if the camera decided that as it went.
        speed: Option<u32>,
    },
    /// Made of photos taken at intervals.
    TimeLapse {
        /// `None` if the camera's way of writing it isn't known.
        pace: Option<Pace>,
    },
    /// Has a track with what the sensors of a GoPro measured.
    Telemetry,
}

/// How fast a time lapse is.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Pace {
    /// How many photos were taken each second. Below 1 if there was more time between them.
    pub photos_per_second: f64,
    /// How many times faster than it was the video plays.
    pub speed: f64,
}

/// What a video says about how it was made.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Traits<'a> {
    pub frame_rate: Option<f64>,
    /// GoPro's `Rate` tag, such as `15X`.
    pub rate: Option<&'a str>,
    /// The number of the mode of a GoPro.
    pub media_type: Option<f64>,
    /// The format of its data track.
    pub data_format: Option<&'a str>,
}

/// Why it can't be found out what is special about videos.
#[derive(Debug, thiserror::Error)]
pub enum SpecialError {
    #[error(transparent)]
    Metadata(#[from] MetadataError),
    #[error(transparent)]
    Database(#[from] DatabaseError),
}

/// Whether a video with this many frames a second is meant to be played slowly.
#[must_use]
pub fn is_slow_motion(frame_rate: f64) -> bool {
    frame_rate >= SLOW_MOTION
}

/// Works out what is special about a video.
pub(crate) fn identify(traits: Traits) -> Vec<Special> {
    let slow_motion = traits
        .frame_rate
        .filter(|frame_rate| is_slow_motion(*frame_rate))
        .map(|frame_rate| Special::SlowMotion {
            frame_rate,
            is_burst: traits.media_type == Some(BURST_SLO_MO),
        });
    let rate = traits
        .rate
        .and_then(|rate| parse_rate(rate, traits.frame_rate));
    let telemetry = (traits.data_format == Some("gpmd")).then_some(Special::Telemetry);
    [slow_motion, rate, telemetry]
        .into_iter()
        .flatten()
        .collect()
}

/// Reads a value such as `15X`, `AUTO` or `2_1SEC`, which is 2 photos in 1 second. It is `OFF` in an ordinary video.
fn parse_rate(rate: &str, frame_rate: Option<f64>) -> Option<Special> {
    if rate == "AUTO" {
        return Some(Special::TimeWarp { speed: None });
    }
    if let Some(speed) = rate.strip_suffix('X') {
        let speed = Some(speed.parse().ok()?);
        return Some(Special::TimeWarp { speed });
    }
    if let Some(interval) = rate.strip_suffix("SEC") {
        let pace = parse_pace(interval, frame_rate);
        return Some(Special::TimeLapse { pace });
    }
    let is_interval = ["MIN", "HOUR"].iter().any(|unit| rate.ends_with(unit));
    is_interval.then_some(Special::TimeLapse { pace: None })
}

/// Reads a number of photos and the seconds they take, as in `2_1`.
fn parse_pace(interval: &str, frame_rate: Option<f64>) -> Option<Pace> {
    let (photos, seconds) = interval.split_once('_')?;
    let (photos, seconds): (u32, u32) = (photos.parse().ok()?, seconds.parse().ok()?);
    if photos == 0 || seconds == 0 {
        return None;
    }
    let photos_per_second = f64::from(photos) / f64::from(seconds);
    Some(Pace {
        photos_per_second,
        speed: frame_rate? / photos_per_second,
    })
}

/// Finds out what is special about each of the videos among `files`, which are in `folder`, and saves it. Calls
/// `on_batch` with some of them at a time, until that returns `false`. Those that are known already come first.
///
/// This can read every video, so it must not run on a thread that has to stay responsive.
///
/// # Errors
///
/// Returns an error if `exiftool` can't be used, or if there is a problem with the database.
pub fn find(
    database: &Database,
    folder: &Path,
    files: &[MediaFile],
    mut on_batch: impl FnMut(Vec<(PathBuf, Vec<Special>)>) -> bool,
) -> Result<(), SpecialError> {
    let mut known = Vec::new();
    let mut unknown = Vec::new();
    for file in files.iter().filter(|file| file.kind == MediaKind::Video) {
        match database.saved_specials(folder, file)? {
            Some(specials) => known.push((file.path.clone(), specials)),
            None => unknown.push(file),
        }
    }
    if !on_batch(known) {
        return Ok(());
    }
    for batch in unknown.chunks(BATCH) {
        let paths: Vec<&Path> = batch.iter().map(|file| file.path.as_path()).collect();
        let mut read = metadata::specials(&paths)?;
        let mut found = Vec::new();
        for file in batch {
            // Isn't there if the file couldn't be opened, so that is tried again next time.
            if let Some(specials) = file.path.to_str().and_then(|path| read.remove(path)) {
                database.save_specials(folder, file, &specials)?;
                found.push((file.path.clone(), specials));
            }
        }
        if !on_batch(found) {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{fs, process::Command};

    use super::*;
    use crate::scan::scan;

    #[test]
    fn reads_the_rates_of_a_gopro() {
        let parse = |rate| parse_rate(rate, Some(30.0));
        let warp = |speed| Some(Special::TimeWarp { speed });
        assert_eq!(parse("AUTO"), warp(None));
        assert_eq!(parse("15X"), warp(Some(15)));
        let pace = Pace {
            photos_per_second: 2.0,
            speed: 15.0,
        };
        let lapse = |pace| Some(Special::TimeLapse { pace });
        assert_eq!(parse("2_1SEC"), lapse(Some(pace)));
        for unclear in ["0_5SEC", "5SEC", "1MIN"] {
            assert_eq!(parse(unclear), lapse(None), "{unclear}");
        }
        for other in ["OFF", "", "X", "something new"] {
            assert_eq!(parse(other), None, "{other}");
        }
    }

    #[test]
    fn a_video_can_be_special_in_several_ways() {
        let frame_rate = 119.88;
        let traits = Traits {
            frame_rate: Some(frame_rate),
            rate: Some("OFF"),
            media_type: Some(36.0),
            data_format: Some("gpmd"),
        };
        let slow = |is_burst| Special::SlowMotion {
            frame_rate,
            is_burst,
        };
        assert_eq!(identify(traits), [slow(true), Special::Telemetry]);
        let other_camera = Traits {
            frame_rate: Some(frame_rate),
            ..Traits::default()
        };
        assert_eq!(identify(other_camera), [slow(false)]);
        let ordinary = Traits {
            frame_rate: Some(59.94),
            data_format: Some("mebx"),
            ..Traits::default()
        };
        assert_eq!(identify(ordinary), []);
    }

    #[test]
    fn finds_and_remembers_what_is_special() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        for (name, rate) in [("fast.mp4", 120), ("plain.mp4", 30)] {
            let made = Command::new("ffmpeg")
                .args(["-v", "error", "-f", "lavfi", "-i"])
                .arg(format!("color=red:size=64x48:rate={rate}:duration=0.2"))
                .args(["-c:v", "mpeg4"])
                .arg(path(name))
                .status()
                .unwrap();
            assert!(made.success());
        }
        fs::write(path("damaged.mp4"), "not a video").unwrap();
        fs::write(path("photo.jpg"), "not a video either").unwrap();

        let database = Database::open(&path("state.db")).unwrap();
        let files: Vec<_> = scan(folder.path()).map(Result::unwrap).collect();
        let find_all = || {
            let mut batches = Vec::new();
            find(&database, folder.path(), &files, |mut batch| {
                batch.sort_by(|a, b| a.0.cmp(&b.0));
                batches.push(batch);
                true
            })
            .unwrap();
            batches
        };
        let found = vec![
            (path("damaged.mp4"), vec![]),
            (
                path("fast.mp4"),
                vec![Special::SlowMotion {
                    frame_rate: 120.0,
                    is_burst: false,
                }],
            ),
            (path("plain.mp4"), vec![]),
        ];
        assert_eq!(find_all(), [vec![], found.clone()]);
        // Nothing is read the second time.
        assert_eq!(find_all(), [found]);
    }
}
