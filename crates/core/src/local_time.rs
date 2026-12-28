//! Showing when a photo or video was taken in the time of a place, rather than as an offset from UTC.

use std::path::{Path, PathBuf};

use jiff::{
    ZonedDateTime,
    civil::DateTime,
    tz::{Offset, TimeZone},
};

use crate::{
    database::{Database, DatabaseError},
    geotag,
    metadata::{self, Metadata, MetadataError},
    scan::MediaFile,
};

/// How many files are read at once. Starting `exiftool` takes longer than reading a file with it.
const BATCH: usize = 50;

/// Why it can't be found out when files were taken.
#[derive(Debug, thiserror::Error)]
pub enum LocalTimeError {
    #[error(transparent)]
    Metadata(#[from] MetadataError),
    #[error(transparent)]
    Database(#[from] DatabaseError),
}

/// What a file records about when it was taken.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recorded {
    /// What the camera's clock said.
    pub taken: Option<DateTime>,
    /// How far that clock was from UTC.
    pub offset: Option<Offset>,
    /// The time zone of the place.
    pub zone: Option<TimeZone>,
}

impl Recorded {
    /// The first call for a file with a location loads the time zones of the world, which takes a moment.
    #[must_use]
    pub fn new(metadata: &Metadata) -> Self {
        Self {
            taken: metadata.taken,
            offset: metadata.offset,
            zone: metadata.position.and_then(geotag::zone_at),
        }
    }

    /// Works out the local time, or `None` if no time is recorded. `here` is the time zone of this computer.
    #[must_use]
    pub fn local(self, here: &TimeZone) -> Option<LocalTime> {
        let taken = self.taken?;
        let moment = self
            .offset
            .and_then(|offset| offset.to_timestamp(taken).ok());
        let Some(moment) = moment else {
            return Some(LocalTime {
                time: taken,
                clock: Clock::Camera,
            });
        };
        let time = |zone: &TimeZone| ZonedDateTime::new(moment, zone.clone()).datetime();
        Some(match self.zone {
            Some(zone) => LocalTime {
                time: time(&zone),
                clock: Clock::There(zone),
            },
            None => LocalTime {
                time: time(here),
                clock: Clock::Here(here.clone()),
            },
        })
    }
}

/// When a photo or video was taken, as people would say it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTime {
    pub time: DateTime,
    pub clock: Clock,
}

/// Which clock a [`LocalTime`] is by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clock {
    /// The time in the place it was taken.
    There(TimeZone),
    /// The time where this computer is, as the place isn't known.
    Here(TimeZone),
    /// What the camera said, as its time zone isn't known.
    Camera,
}

/// Finds the local times of `files`, which are in `folder`, and saves what they record. Calls `on_batch` with some of them
/// at a time, until that returns `false`. Those that are known already come first. A file that records no time is left out.
///
/// This can read every file, so it must not run on a thread that has to stay responsive.
///
/// # Errors
///
/// Returns an error if `exiftool` can't be used, or if there is a problem with the database.
pub fn find(
    database: &Database,
    folder: &Path,
    files: &[MediaFile],
    here: &TimeZone,
    mut on_batch: impl FnMut(Vec<(PathBuf, DateTime)>) -> bool,
) -> Result<(), LocalTimeError> {
    read(database, folder, files, |batch| {
        let local = |(file, recorded): (&MediaFile, Recorded)| {
            Some((file.path.clone(), recorded.local(here)?.time))
        };
        on_batch(batch.into_iter().filter_map(local).collect())
    })
}

/// Finds what `files` record about when they were taken, in the same way as [`find`].
///
/// # Errors
///
/// Returns an error if `exiftool` can't be used, or if there is a problem with the database.
pub fn read<'a>(
    database: &Database,
    folder: &Path,
    files: &'a [MediaFile],
    mut on_batch: impl FnMut(Vec<(&'a MediaFile, Recorded)>) -> bool,
) -> Result<(), LocalTimeError> {
    let mut known = Vec::new();
    let mut unknown = Vec::new();
    for file in files {
        match database.saved_time(folder, file)? {
            Some(recorded) => known.push((file, recorded)),
            None => unknown.push(file),
        }
    }
    if !on_batch(known) {
        return Ok(());
    }
    for batch in unknown.chunks(BATCH) {
        let paths: Vec<&Path> = batch.iter().map(|file| file.path.as_path()).collect();
        let mut read = metadata::times(&paths)?;
        let mut found = Vec::new();
        for &file in batch {
            // Isn't there if the file couldn't be opened, so that is tried again next time.
            if let Some(recorded) = file.path.to_str().and_then(|path| read.remove(path)) {
                database.save_time(folder, file, &recorded)?;
                found.push((file, recorded));
            }
        }
        if !on_batch(found) {
            break;
        }
    }
    Ok(())
}

/// When a file was last modified, by the clock of this computer. Stands in for when it was taken if that isn't known, as
/// cameras set it too. `None` if it is too far off to be real.
#[must_use]
pub fn modified(file: &MediaFile) -> Option<DateTime> {
    let time = ZonedDateTime::try_from(file.modified).ok()?;
    Some(time.datetime())
}

/// The place that a time zone is named after, such as "Buenos Aires" for `America/Argentina/Buenos_Aires`. Those at sea
/// and `UTC` aren't named after one.
#[must_use]
pub fn place(zone: &TimeZone) -> Option<String> {
    let (area, place) = zone.iana_name()?.rsplit_once('/')?;
    (area != "Etc").then(|| place.replace('_', " "))
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use image::RgbImage;
    use jiff::civil::date;

    use super::*;
    use crate::{metadata::Position, scan::scan};

    fn zone(name: &str) -> TimeZone {
        TimeZone::get(name).unwrap()
    }

    /// Filmed in Barbados by a camera that was still on another time.
    fn swim() -> Metadata {
        Metadata {
            taken: Some(date(2026, 11, 15).at(20, 35, 50, 0)),
            offset: Offset::from_seconds(3600).ok(),
            position: Some(Position {
                latitude: 13.0969,
                longitude: -59.6145,
            }),
            ..Metadata::default()
        }
    }

    fn work_out(metadata: &Metadata, here: &TimeZone) -> Option<LocalTime> {
        Recorded::new(metadata).local(here)
    }

    #[test]
    fn finds_and_remembers_when_files_were_taken() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        for name in ["swim.jpg", "plain.jpg"] {
            RgbImage::new(6, 4).save(path(name)).unwrap();
        }
        let written = Command::new("exiftool")
            .args(["-q", "-overwrite_original"])
            .args(["-DateTimeOriginal=2026:11:16 02:35:50"])
            .args(["-OffsetTimeOriginal=+01:00"])
            .args(["-GPSLatitude=13.0969", "-GPSLatitudeRef=N"])
            .args(["-GPSLongitude=59.6145", "-GPSLongitudeRef=W"])
            .arg(path("swim.jpg"))
            .status()
            .unwrap();
        assert!(written.success());

        let database = Database::open(&path("state.db")).unwrap();
        let files: Vec<_> = scan(folder.path()).map(Result::unwrap).collect();
        let find = || {
            let mut batches = Vec::new();
            find(&database, folder.path(), &files, &TimeZone::UTC, |batch| {
                batches.push(batch);
                true
            })
            .unwrap();
            batches
        };
        // Still the evening before in Barbados.
        let found = vec![(path("swim.jpg"), date(2026, 11, 15).at(21, 35, 50, 0))];
        assert_eq!(find(), [vec![], found.clone()]);
        assert_eq!(find(), [found]);
    }

    #[test]
    fn prefers_the_time_of_the_place() {
        let local = work_out(&swim(), &zone("Europe/London")).unwrap();
        assert_eq!(local.time, date(2026, 11, 15).at(15, 35, 50, 0));
        assert_eq!(local.clock, Clock::There(zone("America/Barbados")));
    }

    #[test]
    fn uses_the_time_here_without_a_place() {
        let mut metadata = swim();
        metadata.position = None;
        let local = work_out(&metadata, &zone("Europe/London")).unwrap();
        assert_eq!(local.time, date(2026, 11, 15).at(19, 35, 50, 0));
        assert_eq!(local.clock, Clock::Here(zone("Europe/London")));
        // In summer, London is an hour ahead of UTC.
        metadata.taken = Some(date(2026, 7, 15).at(20, 35, 50, 0));
        let local = work_out(&metadata, &zone("Europe/London")).unwrap();
        assert_eq!(local.time, date(2026, 7, 15).at(20, 35, 50, 0));
    }

    #[test]
    fn keeps_the_time_of_a_camera_without_a_time_zone() {
        let mut metadata = swim();
        metadata.offset = None;
        let local = work_out(&metadata, &zone("Europe/London")).unwrap();
        assert_eq!(Some(local.time), metadata.taken);
        assert_eq!(local.clock, Clock::Camera);
        metadata.taken = None;
        assert_eq!(work_out(&metadata, &zone("Europe/London")), None);
    }

    #[test]
    fn names_the_place_of_a_time_zone() {
        let name = |name| place(&zone(name));
        assert_eq!(name("America/Barbados").as_deref(), Some("Barbados"));
        assert_eq!(
            name("America/Argentina/Buenos_Aires").as_deref(),
            Some("Buenos Aires")
        );
        assert_eq!(name("Etc/GMT+3"), None);
        assert_eq!(place(&TimeZone::UTC), None);
    }
}
