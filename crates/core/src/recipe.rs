//! The ways in which Picha makes a new photo or video from another.

use std::{
    ffi::OsString,
    io,
    iter::once,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use crate::{
    database::{Database, DatabaseError},
    hash::{Checksum, hash_file},
    scan::MediaFile,
    sync::run_blocking,
};

/// Why it isn't known which file another is made from.
#[derive(Debug, thiserror::Error)]
pub enum OriginalError {
    #[error("could not read {}", path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Database(#[from] DatabaseError),
}

/// How a file was made. The database keeps this as JSON, so its names must never change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Recipe {
    /// A copy of a video.
    Video {
        /// How many times as fast it plays.
        speed: u32,
        /// Whether its telemetry is drawn on top.
        telemetry: bool,
    },
    /// One frame of a video, as a photo.
    Frame {
        /// Its number, counting from 0.
        number: u32,
    },
}

/// What a new video takes over from its original: the camera, and what people wrote about it. The time and place aren't
/// here, as they need more care.
///
/// Left out on purpose are serial numbers, settings of the camera that needn't hold for the new video, and IDs. With
/// the ID of a Live Photo, Immich would take the new video for the moving part of that photo.
///
/// Each is where to write, then what to read. If two write to the same place, the last one that the original has wins.
pub(crate) const FOR_VIDEO: [&str; 21] = [
    "-Keys:Make<Make",
    "-Keys:Model<Model",
    "-Keys:AndroidMake<AndroidMake",
    "-Keys:AndroidModel<AndroidModel",
    // As in the photos of a GoPro.
    "-Keys:Software<FirmwareVersion",
    "-Keys:Software<Software",
    "-XMP-exifEX:LensModel<LensModel",
    "-XMP-exif:FocalLengthIn35mmFormat<FocalLengthIn35mmFormat",
    "-Keys:Title<Title",
    "-Keys:Description<Description",
    "-Keys:Comment<Comment",
    "-Keys:Artist<Artist",
    "-Keys:Author<Author",
    "-Keys:Copyright<Copyright",
    "-Keys:Keywords<Keys:Keywords",
    "-XMP-dc:Subject<XMP-dc:Subject",
    "-XMP-lr:HierarchicalSubject<XMP-lr:HierarchicalSubject",
    "-XMP-digiKam:TagsList<XMP-digiKam:TagsList",
    "-XMP-xmp:Rating<Rating",
    "-Keys:LocationName<LocationName",
    "-Keys:LocationAccuracyHorizontal<LocationAccuracyHorizontal",
];

/// What a photo takes over from its video, as with [`FOR_VIDEO`].
pub(crate) const FOR_PHOTO: [&str; 15] = [
    "-IFD0:Make<Make",
    "-IFD0:Model<Model",
    "-IFD0:Software<FirmwareVersion",
    "-IFD0:Software<Software",
    "-ExifIFD:LensModel<LensModel",
    "-ExifIFD:FocalLengthIn35mmFormat<FocalLengthIn35mmFormat",
    "-IFD0:Artist<Author",
    "-IFD0:Artist<Artist",
    "-IFD0:Copyright<Copyright",
    "-XMP-dc:Title<Title",
    "-XMP-dc:Description<Description",
    "-XMP-dc:Subject<XMP-dc:Subject",
    "-XMP-lr:HierarchicalSubject<XMP-lr:HierarchicalSubject",
    "-XMP-digiKam:TagsList<XMP-digiKam:TagsList",
    "-XMP-xmp:Rating<Rating",
];

/// Tells `exiftool` to copy metadata from this file. What to copy has to follow.
///
/// `path` has to be absolute.
pub(crate) fn copy_from(path: &Path) -> [OsString; 2] {
    // `exiftool` replaces codes such as `%f` in this name, and has no way to escape them. `%0f` stands for no letters
    // at all, so it only keeps the `%` before it from being read as the start of a code.
    let mut name = Vec::new();
    for &byte in path.as_os_str().as_bytes() {
        name.push(byte);
        if byte == b'%' {
            name.extend(b"%0f");
        }
    }
    ["-TagsFromFile".into(), OsString::from_vec(name)]
}

/// The checksum of a file in the import folder or a source, from when it was last read.
pub(crate) fn saved_checksum(
    database: &Database,
    import_folder: &Path,
    file: &MediaFile,
) -> Result<Option<Checksum>, DatabaseError> {
    let sources = database.sources()?.into_iter().map(|source| source.folder);
    for folder in once(import_folder.to_owned()).chain(sources) {
        if let Some(checksum) = database.saved_checksum(&folder, file)? {
            return Ok(Some(checksum));
        }
    }
    Ok(None)
}

/// The checksum of a file, which is read if that wasn't done before.
pub(crate) async fn checksum(
    database: &mut Database,
    import_folder: &Path,
    file: &MediaFile,
) -> Result<Checksum, OriginalError> {
    if let Some(checksum) = saved_checksum(database, import_folder, file)? {
        return Ok(checksum);
    }
    let path = file.path.clone();
    let checksum = run_blocking(move || hash_file(&path))
        .await
        .map_err(|source| OriginalError::Read {
            path: file.path.clone(),
            source,
        })?;
    let sources = database.sources()?.into_iter().map(|source| source.folder);
    let folder = once(import_folder.to_owned())
        .chain(sources)
        .find(|folder| file.path.starts_with(folder));
    if let Some(folder) = folder {
        database.save_checksum(&folder, file, &checksum)?;
    }
    Ok(checksum)
}

/// The folder for a file that is made from this one: that of the original if it is in the import folder, and otherwise
/// the one for today, as with an import.
pub(crate) fn folder_for(import_folder: &Path, original: &Path, today: Date) -> PathBuf {
    match original.parent() {
        Some(folder) if folder.starts_with(import_folder) => folder.to_owned(),
        _ => import_folder.join(today.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn exiftool(options: &[OsString], file: &Path) -> String {
        let output = Command::new("exiftool")
            .args(["-q", "-overwrite_original"])
            .args(options)
            .arg(file)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn video(folder: &Path, name: &str, tags: &[&str]) -> PathBuf {
        let path = folder.join(name);
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i"])
            .args(["color=red:size=64x48:rate=5:duration=1", "-c:v", "mpeg4"])
            .arg(folder.join("new.mp4"))
            .status()
            .unwrap();
        assert!(made.success());
        std::fs::rename(folder.join("new.mp4"), &path).unwrap();
        if !tags.is_empty() {
            let tags: Vec<_> = tags.iter().map(OsString::from).collect();
            exiftool(&tags, &path);
        }
        path
    }

    #[test]
    fn a_video_takes_over_what_still_holds() {
        let folder = tempfile::tempdir().unwrap();
        let tags = [
            "-Keys:Make=Apple",
            "-Keys:Model=iPhone 15",
            "-Keys:Software=18.1",
            "-Keys:ContentIdentifier=an ID",
            "-Keys:Title=Blåbär\nand more",
            "-UserData:SerialNumber=123",
            "-XMP-exifEX:LensModel=back camera",
            "-XMP-dc:Subject=beach",
            "-XMP-dc:Subject=sea",
            "-XMP-xmp:Rating=4",
        ];
        // Would be read as codes if they weren't kept apart.
        let original = video(folder.path(), "50%d %%f%.mp4", &tags);
        let new = video(folder.path(), "copy.mp4", &[]);
        let mut options = copy_from(&original).to_vec();
        options.extend(FOR_VIDEO.map(OsString::from));
        exiftool(&options, &new);

        let read = |tag: &str| exiftool(&["-s3".into(), tag.into()], &new);
        for (tag, expected) in [
            ("-Make", "Apple"),
            ("-Model", "iPhone 15"),
            ("-Software", "18.1"),
            ("-Title", "Blåbär.and more"),
            ("-LensModel", "back camera"),
            ("-Subject", "beach, sea"),
            ("-Rating", "4"),
            ("-ContentIdentifier", ""),
            ("-SerialNumber", ""),
        ] {
            assert_eq!(read(tag).trim(), expected, "{tag}");
        }
    }
}
