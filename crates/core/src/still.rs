//! Saving one frame of a video as a photo in the import folder.

use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, BufWriter, ErrorKind, Write},
    path::{self, Path, PathBuf},
    time::Duration,
};

use image::{
    DynamicImage, ImageError,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};
use jiff::{SignedDuration, ZonedDateTime, civil::Date};
use tempfile::TempPath;

use crate::{
    database::{Database, DatabaseError, MadeFile},
    edit::plan::write_offset,
    exiftool::{Exiftool, ExiftoolError},
    frame::{self, FrameError},
    gopro::Gps,
    hash::hash_file,
    media::MediaKind,
    metadata::{self, Location, Metadata, MetadataError},
    recipe::{self, OriginalError, Recipe},
    scan::MediaFile,
    sync::run_blocking,
};

/// Comes between the name of the video and the number of the frame.
const MARK: &str = "_frame";

/// Why a frame wasn't saved.
#[derive(Debug, thiserror::Error)]
pub enum StillError {
    #[error("this frame is already saved as {}", .0.display())]
    Exists(PathBuf),
    #[error(transparent)]
    Read(#[from] FrameError),
    #[error(transparent)]
    Metadata(#[from] MetadataError),
    #[error("could not save {}", path.display())]
    Save { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Exiftool(#[from] ExiftoolError),
    #[error("`exiftool` could not write the time and place: {0}")]
    Write(String),
    #[error(transparent)]
    Original(#[from] OriginalError),
    #[error(transparent)]
    Database(#[from] DatabaseError),
}

/// A frame to save.
#[derive(Debug, Clone)]
pub struct Still {
    pub video: MediaFile,
    /// Its number, counting from 0. Only used for the name of the photo.
    pub frame: u32,
    /// Any time while it is shown, from the start of the video. Its middle is safest.
    pub position: Duration,
}

/// Saves a frame as a PNG in full resolution, and returns its path. PNG loses nothing, unlike JPEG.
/// A video with more than 8 bits for each colour gives a PNG with 16.
///
/// It goes beside the video if that is in `import_folder`, and otherwise in the folder for today, as with an import. It
/// gets the camera of the video, and the time and place at which the frame was filmed. The place is that of the whole
/// video if there is no GPS to tell more.
///
/// The database links it to the video, and holds it back from uploads until the user includes it.
///
/// # Errors
///
/// Returns an error if the frame was saved before, if the video can't be read, or if the photo can't be written or
/// recorded. No
/// unfinished photo is left behind.
pub async fn save(
    exiftool: &Exiftool,
    mut database: Database,
    import_folder: &Path,
    still: Still,
) -> Result<PathBuf, StillError> {
    let path = path_for(import_folder, &still, ZonedDateTime::now().date());
    if path.exists() {
        return Err(StillError::Exists(path));
    }
    let metadata = metadata::read(exiftool, &still.video.path).await?;
    let failed = |source| StillError::Save {
        path: path.clone(),
        source,
    };

    let video = still.video.path.clone();
    let (image, location) = run_blocking(move || {
        let gps = Gps::read(&video).ok().flatten();
        let location = gps.and_then(|gps| gps.at(still.position));
        frame::exact(&video, still.position).map(|image| (image, location))
    })
    .await?;
    let location = location.or_else(|| {
        Some(Location {
            position: metadata.position?,
            elevation: None,
        })
    });
    let folder = path.parent().unwrap_or(import_folder).to_owned();
    let photo = run_blocking(move || write_png(&image, &folder))
        .await
        .map_err(failed)?;

    let original = path::absolute(&still.video.path).map_err(failed)?;
    let mut options: Vec<OsString> = vec!["-overwrite_original".into()];
    let tags = tags(&metadata, still.position, location);
    options.extend(tags.into_iter().map(OsString::from));
    options.extend(recipe::copy_from(&original));
    options.extend(recipe::FOR_PHOTO.map(OsString::from));
    let answer = exiftool.run(&options, &[&photo]).await?;
    if !answer.is_ok {
        return Err(StillError::Write(answer.messages));
    }

    // `exiftool` has replaced the file, so it has to be opened again. With the time of the video, the library shows
    // them together.
    File::options()
        .write(true)
        .open(&photo)
        .and_then(|file| {
            file.set_modified(still.video.modified)?;
            file.sync_all()
        })
        .map_err(failed)?;
    let (photo, checksum, size) = run_blocking(move || {
        let checksum = hash_file(&photo)?;
        let size = fs::metadata(&photo)?.len();
        Ok((photo, checksum, size))
    })
    .await
    .map_err(failed)?;
    let made = MadeFile {
        checksum,
        source: recipe::checksum(&mut database, import_folder, &still.video).await?,
        recipe: Recipe::Frame {
            number: still.frame,
        },
    };
    let file = MediaFile {
        path: path.clone(),
        kind: MediaKind::Photo,
        size,
        modified: still.video.modified,
    };
    // Recorded before it gets its name, so that it never looks like one to upload.
    database.record_made(import_folder, &file, &made)?;
    match photo.persist_noclobber(&path) {
        Ok(()) => Ok(path),
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
            Err(StillError::Exists(path))
        }
        Err(error) => Err(failed(error.error)),
    }
}

/// Whether this is a photo that [`save`] made, going by its name.
#[must_use]
pub fn is_still(path: &Path) -> bool {
    source(path).is_some()
}

/// The name of the video that a photo by [`save`] is from, without its extension, and the number of the frame.
fn source(still: &Path) -> Option<(&str, u32)> {
    if still.extension()? != "png" {
        return None;
    }
    let (video, frame) = still.file_stem()?.to_str()?.rsplit_once(MARK)?;
    let is_number = !frame.is_empty() && frame.bytes().all(|byte| byte.is_ascii_digit());
    (is_number && !video.is_empty()).then_some((video, frame.parse().ok()?))
}

/// Finds out where a photo that [`save`] made was filmed, from the GPS of its video.
///
/// Returns `None` if the video isn't beside it any more, or if its GPS didn't know.
pub async fn find_location(exiftool: &Exiftool, still: &Path) -> Option<Location> {
    let (name, frame) = source(still)?;
    let folder = fs::read_dir(still.parent()?).ok()?;
    let video = folder.filter_map(Result::ok).find_map(|entry| {
        let path = entry.path();
        let is_it = path.file_stem()? == name && MediaKind::from_path(&path)? == MediaKind::Video;
        is_it.then_some(path)
    })?;
    let frame_rate = metadata::read(exiftool, &video).await.ok()?.frame_rate?;
    let position = Duration::try_from_secs_f64((f64::from(frame) + 0.5) / frame_rate).ok()?;
    run_blocking(move || Gps::read(&video).ok()??.at(position)).await
}

/// Where the photo goes, such as `2026-12-28/GX010171_frame170.png`.
fn path_for(import_folder: &Path, still: &Still, today: Date) -> PathBuf {
    let video = &still.video;
    let folder = recipe::folder_for(import_folder, &video.path, today);
    let mut name = video.path.file_stem().unwrap_or_default().to_owned();
    name.push(format!("{MARK}{}.png", still.frame));
    folder.join(name)
}

/// Writes a PNG in `folder` under a temporary name, which starts with a dot so that a scan skips it.
fn write_png(image: &DynamicImage, folder: &Path) -> io::Result<TempPath> {
    fs::create_dir_all(folder)?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".picha-").suffix(".png");
    // Temporary files are normally private, but a photo should get the same permissions as any other new file.
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    let file = builder.tempfile_in(folder)?;
    let mut writer = BufWriter::new(&file);
    image
        .write_with_encoder(PngEncoder::new_with_quality(
            &mut writer,
            CompressionType::Default,
            FilterType::Adaptive,
        ))
        .map_err(|error| match error {
            ImageError::IoError(error) => error,
            error => io::Error::other(error),
        })?;
    writer.flush()?;
    drop(writer);
    Ok(file.into_temp_path())
}

/// What to tell `exiftool` about the time and place, for a frame at `position` in a video that says this about itself.
fn tags(video: &Metadata, position: Duration, location: Option<Location>) -> Vec<String> {
    let mut tags = Vec::new();
    let taken = video.taken.and_then(|start| {
        let position = SignedDuration::try_from(position).ok()?;
        start.checked_add(position).ok()
    });
    if let Some(taken) = taken {
        let time = taken.strftime("%Y:%m:%d %H:%M:%S");
        // Tells apart frames from the same second.
        let milliseconds = taken.strftime("%3f");
        for tag in ["DateTimeOriginal", "CreateDate"] {
            tags.push(format!("-ExifIFD:{tag}={time}"));
        }
        for tag in ["SubSecTimeOriginal", "SubSecTimeDigitized"] {
            tags.push(format!("-ExifIFD:{tag}={milliseconds}"));
        }
        if let Some(offset) = video.offset {
            for tag in ["OffsetTimeOriginal", "OffsetTimeDigitized"] {
                tags.push(format!("-ExifIFD:{tag}={}", write_offset(offset)));
            }
        }
    }
    if let Some(Location {
        position,
        elevation,
    }) = location
    {
        let north = if position.latitude < 0.0 { 'S' } else { 'N' };
        let east = if position.longitude < 0.0 { 'W' } else { 'E' };
        tags.push(format!("-GPS:GPSLatitude={}", position.latitude.abs()));
        tags.push(format!("-GPS:GPSLatitudeRef={north}"));
        tags.push(format!("-GPS:GPSLongitude={}", position.longitude.abs()));
        tags.push(format!("-GPS:GPSLongitudeRef={east}"));
        if let Some(elevation) = elevation {
            let side = u8::from(elevation < 0.0);
            tags.push(format!("-GPS:GPSAltitude={:.1}", elevation.abs()));
            // As a number, which is 1 below sea level.
            tags.push(format!("-GPS:GPSAltitudeRef#={side}"));
        }
    }
    tags
}

#[cfg(test)]
mod tests {
    use std::{process::Command, slice, time::SystemTime};

    use jiff::civil::date;
    use tempfile::TempDir;

    use super::*;
    use crate::{media::MediaKind, metadata::Position};

    /// How many levels of grey each frame of the test video is lighter than the one before.
    const STEP: i32 = 7;

    struct Setup {
        root: TempDir,
        exiftool: Exiftool,
    }

    impl Setup {
        fn new() -> Self {
            let (exiftool, task) = Exiftool::new();
            tokio::spawn(task);
            Self {
                root: tempfile::tempdir().unwrap(),
                exiftool,
            }
        }

        fn database(&self) -> Database {
            Database::open(&self.root.path().join("state.db")).unwrap()
        }

        fn photos(&self) -> PathBuf {
            self.root.path().join("photos")
        }

        /// Makes a video of one second in the import folder, with 30 frames that get lighter one by one.
        fn video(&self) -> MediaFile {
            let path = self.photos().join("trip/a b.mp4");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let source = "color=black:size=66x48:rate=30:duration=1,geq=lum='16+N*6':cb=128:cr=128";
            let made = Command::new("ffmpeg")
                .args(["-v", "error", "-f", "lavfi", "-i", source])
                .args(["-c:v", "mpeg4", "-q:v", "1", "-pix_fmt", "yuv420p"])
                .arg(&path)
                .status()
                .unwrap();
            assert!(made.success());
            let tagged = Command::new("exiftool")
                .args(["-q", "-overwrite_original", "-Keys:Model=HERO13 Black"])
                .args(["-Keys:CreationDate=2026:11:15 20:35:59-04:00"])
                .args(["-Keys:GPSCoordinates=13.0969, -59.6145"])
                .arg(&path)
                .status()
                .unwrap();
            assert!(tagged.success());
            let modified = SystemTime::UNIX_EPOCH + Duration::from_hours(500_000);
            let file = File::options().write(true).open(&path).unwrap();
            file.set_modified(modified).unwrap();
            MediaFile {
                size: file.metadata().unwrap().len(),
                path,
                kind: MediaKind::Video,
                modified,
            }
        }

        async fn save(&self, video: &MediaFile, frame: u32) -> Result<PathBuf, StillError> {
            let still = Still {
                video: video.clone(),
                frame,
                position: Duration::from_secs_f64((f64::from(frame) + 0.5) / 30.0),
            };
            save(&self.exiftool, self.database(), &self.photos(), still).await
        }
    }

    #[tokio::test]
    async fn saves_exactly_the_frame_that_was_asked_for() {
        let setup = Setup::new();
        let video = setup.video();
        for frame in [0, 11, 12, 29] {
            let path = setup.save(&video, frame).await.unwrap();
            let image = image::open(path).unwrap().into_rgb8();
            assert_eq!((image.width(), image.height()), (66, 48));
            for pixel in [image.get_pixel(0, 0), image.get_pixel(65, 47)] {
                let grey = i32::from(pixel.0[0]);
                let expected = i32::try_from(frame).unwrap() * STEP;
                assert!((grey - expected).abs() <= STEP / 2, "{frame}: {grey}");
            }
        }
    }

    /// Makes a video in the import folder with other options for `ffmpeg`.
    fn encode(setup: &Setup, name: &str, options: &[&str]) -> PathBuf {
        let path = setup.root.path().join(name);
        let made = Command::new("ffmpeg")
            .args(["-v", "error"])
            .args(options)
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        path
    }

    #[tokio::test]
    async fn keeps_the_finer_shades_of_a_10_bit_video() {
        let setup = Setup::new();
        // Neighbouring columns are one level apart out of 1024, which 8 bits can't tell apart.
        let source = "color=black:size=64x48:rate=30:duration=1,format=yuv422p10le,geq=lum='400+X/2':cb=512:cr=512";
        let options = [
            "-f",
            "lavfi",
            "-i",
            source,
            "-c:v",
            "prores_ks",
            "-profile:v",
            "3",
        ];
        let path = encode(&setup, "ten.mov", &options);
        let image = frame::exact(&path, Duration::from_millis(500)).unwrap();
        let DynamicImage::ImageRgb16(image) = image else {
            panic!("it should have 16 bits");
        };
        let shades: std::collections::HashSet<_> = image
            .rows()
            .next()
            .unwrap()
            .map(|pixel| pixel.0[0])
            .collect();
        assert!(shades.len() > 20, "{shades:?}");
    }

    #[tokio::test]
    async fn turns_an_upright_video_the_right_way_up() {
        let setup = Setup::new();
        let source = "color=red:size=64x48:rate=30:duration=1,drawbox=w=32:color=blue:t=fill";
        let options = ["-f", "lavfi", "-i", source, "-c:v", "mpeg4", "-q:v", "1"];
        let flat = encode(&setup, "flat.mp4", &options);
        let flat = flat.to_str().unwrap();
        // Says to turn it a quarter clockwise.
        let options = ["-display_rotation:v:0", "-90", "-i", flat, "-c", "copy"];
        let path = encode(&setup, "upright.mp4", &options);
        let image = frame::exact(&path, Duration::from_millis(500))
            .unwrap()
            .into_rgb8();
        assert_eq!((image.width(), image.height()), (48, 64));
        // What was on the left is now at the top.
        assert!(
            image.get_pixel(24, 5).0[2] > 200,
            "{:?}",
            image.get_pixel(24, 5)
        );
        assert!(
            image.get_pixel(24, 58).0[0] > 200,
            "{:?}",
            image.get_pixel(24, 58)
        );
    }

    #[tokio::test]
    async fn describes_the_photo_like_the_video() {
        let setup = Setup::new();
        let video = setup.video();
        let path = setup.save(&video, 29).await.unwrap();
        assert_eq!(path, setup.photos().join("trip/a b_frame29.png"));
        assert_eq!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            video.modified
        );
        let found = metadata::read(&setup.exiftool, &path).await.unwrap();
        assert_eq!(found.camera.as_deref(), Some("HERO13 Black"));
        assert_eq!(found.taken, Some(date(2026, 11, 15).at(20, 35, 59, 0)));
        assert_eq!(found.offset.map(jiff::tz::Offset::seconds), Some(-4 * 3600));
        let Position {
            latitude,
            longitude,
        } = found.position.unwrap();
        assert!((latitude - 13.0969).abs() < 1e-4 && (longitude + 59.6145).abs() < 1e-4);
    }

    #[tokio::test]
    async fn remembers_which_video_it_is_from() {
        let setup = Setup::new();
        let video = setup.video();
        let path = setup.save(&video, 11).await.unwrap();
        let made = setup.database().made_files().unwrap();
        let expected = MadeFile {
            checksum: hash_file(&path).unwrap(),
            source: hash_file(&video.path).unwrap(),
            recipe: Recipe::Frame { number: 11 },
        };
        assert_eq!(made, slice::from_ref(&expected));

        // Found by how it looks, without reading it again.
        let look = fs::metadata(&path).unwrap();
        let file = MediaFile {
            path,
            kind: MediaKind::Photo,
            size: look.len(),
            modified: look.modified().unwrap(),
        };
        let checksum = setup.database().saved_checksum(&setup.photos(), &file);
        assert_eq!(checksum.unwrap(), Some(expected.checksum));
    }

    #[tokio::test]
    async fn saves_each_frame_once_and_leaves_nothing_unfinished() {
        let setup = Setup::new();
        let video = setup.video();
        setup.save(&video, 3).await.unwrap();
        let again = setup.save(&video, 3).await.unwrap_err();
        assert!(matches!(again, StillError::Exists(_)), "{again}");

        let damaged = MediaFile {
            path: setup.photos().join("trip/damaged.mp4"),
            ..video
        };
        fs::write(&damaged.path, "not a video").unwrap();
        let error = setup.save(&damaged, 0).await.unwrap_err();
        assert!(!matches!(error, StillError::Exists(_)), "{error}");
        assert_eq!(
            fs::read_dir(setup.photos().join("trip")).unwrap().count(),
            3
        );
    }

    #[test]
    fn counts_the_time_from_the_start_of_the_video() {
        let video = Metadata {
            taken: Some(date(2026, 11, 15).at(20, 35, 59, 0)),
            ..Metadata::default()
        };
        let location = Location {
            position: Position {
                latitude: 13.10,
                longitude: -59.59,
            },
            elevation: Some(-1.3),
        };
        let tags = tags(&video, Duration::from_millis(1418), Some(location));
        assert!(tags.contains(&"-ExifIFD:DateTimeOriginal=2026:11:15 20:36:00".to_owned()));
        assert!(tags.contains(&"-ExifIFD:SubSecTimeOriginal=418".to_owned()));
        assert!(tags.contains(&"-GPS:GPSAltitude=1.3".to_owned()));
        assert!(tags.contains(&"-GPS:GPSAltitudeRef#=1".to_owned()));
    }

    #[test]
    fn recognises_a_saved_frame_by_its_name() {
        assert!(is_still(Path::new("/photos/a/GX010171_frame170.png")));
        for other in [
            "GX010171.MP4",
            "GX010171_frame170.jpg",
            "GX010171_frame.png",
            "_frame170.png",
            "GX010171_frame170-edited.png",
        ] {
            assert!(!is_still(Path::new(other)), "{other}");
        }
    }

    #[test]
    fn a_frame_from_a_card_goes_in_the_folder_for_today() {
        let still = Still {
            video: MediaFile {
                path: "/card/DCIM/GX010171.MP4".into(),
                kind: MediaKind::Video,
                size: 1,
                modified: SystemTime::UNIX_EPOCH,
            },
            frame: 170,
            position: Duration::ZERO,
        };
        assert_eq!(
            path_for(Path::new("/photos"), &still, date(2026, 12, 28)),
            Path::new("/photos/2026-12-28/GX010171_frame170.png")
        );
    }
}
