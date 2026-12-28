//! Finding the photos and videos that have no location, as Immich can't put those on its map.

use std::path::{Path, PathBuf};

use crate::{
    database::{Database, DatabaseError},
    gopro::Gps,
    media::MediaKind,
    metadata::{self, MetadataError},
    scan::MediaFile,
};

/// How many files are read at once. Starting `exiftool` takes longer than reading a photo with it.
pub(crate) const BATCH: usize = 50;

/// Why it can't be found out which photos have a location.
#[derive(Debug, thiserror::Error)]
pub enum LocationError {
    #[error(transparent)]
    Metadata(#[from] MetadataError),
    #[error(transparent)]
    Database(#[from] DatabaseError),
}

/// Whether a file of this kind should have a location. A video only if its own GPS knows it, as few cameras record
/// where their videos were filmed. Without a fix at the start, a `GoPro` leaves it out, and Immich reads zeros.
#[must_use]
pub fn is_expected(kind: MediaKind) -> bool {
    match kind {
        MediaKind::Photo | MediaKind::Raw | MediaKind::Video => true,
        MediaKind::Sidecar => false,
    }
}

/// Reads whether each of these photos in `folder` has a location, and saves it. Calls `on_batch` with the ones that
/// have none, a few photos at a time, until that returns `false`.
///
/// This reads every file, so it must not run on a thread that has to stay responsive.
///
/// # Errors
///
/// Returns an error if `exiftool` can't be used, or if the database can't be changed.
pub fn find_missing(
    database: &Database,
    folder: &Path,
    photos: &[MediaFile],
    mut on_batch: impl FnMut(Vec<PathBuf>) -> bool,
) -> Result<(), LocationError> {
    for batch in photos.chunks(BATCH) {
        let found = read(batch)?;
        save(database, folder, &found)?;
        if !on_batch(missing(found)) {
            break;
        }
    }
    Ok(())
}

/// A photo or video, and whether it has a location. That is `None` if it can't be read. For a video that has none and
/// doesn't need one, it is `true`.
pub(crate) type Found = (MediaFile, Option<bool>);

pub(crate) fn read(photos: &[MediaFile]) -> Result<Vec<Found>, MetadataError> {
    let paths: Vec<&Path> = photos.iter().map(|photo| photo.path.as_path()).collect();
    let located = metadata::have_position(&paths)?;
    let found = photos.iter().map(|photo| {
        let has_location = photo.path.to_str().and_then(|path| located.get(path));
        let has_location = match (photo.kind, has_location) {
            (MediaKind::Video, Some(true)) => Some(true),
            (MediaKind::Video, _) => Some(!matches!(Gps::read(&photo.path), Ok(Some(_)))),
            _ => has_location.copied(),
        };
        (photo.clone(), has_location)
    });
    Ok(found.collect())
}

pub(crate) fn save(
    database: &Database,
    folder: &Path,
    found: &[Found],
) -> Result<(), DatabaseError> {
    for (photo, has_location) in found {
        if let Some(has_location) = has_location {
            database.save_location(folder, photo, *has_location)?;
        }
    }
    Ok(())
}

/// The photos without a location. One that can't be read counts too, as Immich won't find a location in it either.
pub(crate) fn missing(found: Vec<Found>) -> Vec<PathBuf> {
    found
        .into_iter()
        .filter(|(_, has_location)| *has_location != Some(true))
        .map(|(photo, _)| photo.path)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::{fs, process::Command};

    use image::RgbImage;

    use super::*;
    use crate::scan::scan;

    #[test]
    fn finds_and_remembers_the_photos_without_a_location() {
        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        for name in ["located.jpg", "plain.jpg"] {
            RgbImage::new(6, 4).save(path(name)).unwrap();
        }
        fs::write(path("damaged.jpg"), "not a photo").unwrap();
        let written = Command::new("exiftool")
            .args(["-q", "-overwrite_original"])
            .args(["-GPSLatitude=1.25", "-GPSLatitudeRef=S"])
            .args(["-GPSLongitude=36.75", "-GPSLongitudeRef=E"])
            .arg(path("located.jpg"))
            .status()
            .unwrap();
        assert!(written.success());

        let database = Database::open(&path("state.db")).unwrap();
        let photos: Vec<_> = scan(folder.path()).map(Result::unwrap).collect();
        let mut missing = Vec::new();
        find_missing(&database, folder.path(), &photos, |batch| {
            missing.extend(batch);
            true
        })
        .unwrap();

        assert_eq!(missing, [path("damaged.jpg"), path("plain.jpg")]);
        let saved: Vec<_> = photos
            .iter()
            .map(|photo| database.saved_location(folder.path(), photo).unwrap())
            .collect();
        assert_eq!(saved, [Some(false), Some(true), Some(false)]);
    }

    #[test]
    fn a_photo_that_is_gone_counts_as_missing() {
        let gone = MediaFile {
            path: "/nowhere/a.jpg".into(),
            kind: MediaKind::Photo,
            size: 1,
            modified: std::time::UNIX_EPOCH,
        };
        let found = vec![(gone.clone(), None)];
        assert_eq!(missing(found), [gone.path]);
    }
}
