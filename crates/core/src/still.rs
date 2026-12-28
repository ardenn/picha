//! Saving one frame of a video as a photo in the import folder.

use std::{
    fs::{self, File},
    io::{self, BufWriter, ErrorKind, Write},
    path::{self, Path, PathBuf},
    time::Duration,
};

use gst::prelude::*;
use image::{
    DynamicImage, ImageBuffer, ImageError, Rgb, RgbImage,
    codecs::png::{CompressionType, FilterType, PngEncoder},
    metadata::Orientation,
};
use jiff::{SignedDuration, ZonedDateTime, civil::Date};
use reqwest::Url;
use tempfile::TempPath;

use crate::{
    edit::plan::write_offset,
    exiftool::{Exiftool, ExiftoolError},
    metadata::{self, Metadata, MetadataError},
    scan::MediaFile,
    sync::run_blocking,
};

/// How long opening a video or finding a frame can take before something must be wrong.
const TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(20);

/// Comes between the name of the video and the number of the frame.
const MARK: &str = "_frame";

/// Why a frame wasn't saved.
#[derive(Debug, thiserror::Error)]
pub enum StillError {
    #[error("this frame is already saved as {}", .0.display())]
    Exists(PathBuf),
    #[error("could not read a frame of {}: {reason}", video.display())]
    Read { video: PathBuf, reason: String },
    #[error(transparent)]
    Metadata(#[from] MetadataError),
    #[error("could not save {}", path.display())]
    Save { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Exiftool(#[from] ExiftoolError),
    #[error("`exiftool` could not write the time and place: {0}")]
    Write(String),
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
/// It goes beside the video if that is in `import_folder`, and otherwise in the folder for today, as with an import. It gets the camera and
/// location of the video, and the time at which the frame was filmed.
///
/// # Errors
///
/// Returns an error if the frame was saved before, if the video can't be read, or if the photo can't be written. No
/// unfinished photo is left behind.
pub async fn save(
    exiftool: &Exiftool,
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
    let image = run_blocking(move || read_frame(&video, still.position)).await?;
    let folder = path.parent().unwrap_or(import_folder).to_owned();
    let photo = run_blocking(move || write_png(&image, &folder))
        .await
        .map_err(failed)?;

    let mut options = vec!["-overwrite_original".to_owned()];
    options.extend(tags(&metadata, still.position));
    let options: Vec<_> = options.iter().map(String::as_str).collect();
    let answer = exiftool.run(&options, &[&photo]).await?;
    if !answer.is_ok {
        return Err(StillError::Write(answer.messages));
    }

    // `exiftool` has replaced the file, so it has to be opened again. With the time of the video, the library shows them
    // together.
    File::options()
        .write(true)
        .open(&photo)
        .and_then(|file| {
            file.set_modified(still.video.modified)?;
            file.sync_all()
        })
        .map_err(failed)?;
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
    let stem = path.file_stem().and_then(|stem| stem.to_str());
    let parts = stem.and_then(|stem| stem.rsplit_once(MARK));
    path.extension().is_some_and(|extension| extension == "png")
        && parts.is_some_and(|(video, frame)| {
            !video.is_empty()
                && !frame.is_empty()
                && frame.bytes().all(|byte| byte.is_ascii_digit())
        })
}

/// Where the photo goes, such as `2026-12-28/GX010171_frame170.png`.
fn path_for(import_folder: &Path, still: &Still, today: Date) -> PathBuf {
    let video = &still.video;
    let folder = match video.path.parent() {
        Some(folder) if folder.starts_with(import_folder) => folder.to_owned(),
        _ => import_folder.join(today.to_string()),
    };
    let mut name = video.path.file_stem().unwrap_or_default().to_owned();
    name.push(format!("{MARK}{}.png", still.frame));
    folder.join(name)
}

/// Decodes the frame that is shown at `position`, the right way up.
fn read_frame(video: &Path, position: Duration) -> Result<DynamicImage, StillError> {
    let error = |reason: String| StillError::Read {
        video: video.to_owned(),
        reason,
    };
    gst::init().map_err(|source| error(source.to_string()))?;
    let url = path::absolute(video)
        .ok()
        .and_then(|path| Url::from_file_path(path).ok())
        .ok_or_else(|| error("its path can't be used".to_owned()))?;
    // Picks the format that loses nothing: the first for 8 bits, and the second for more. By default, `videoconvert` would
    // also add a faint pattern to hide rounding.
    let pipeline = gst::parse::launch(
        "uridecodebin name=source ! videoconvert dither=none chroma-resampler=cubic \
         ! video/x-raw,format={RGB,RGBA64_LE} ! appsink name=sink sync=false",
    )
    .map_err(|source| error(source.to_string()))?
    .downcast::<gst::Pipeline>()
    .map_err(|_| error("no pipeline".to_owned()))?;
    let pipeline = Running(pipeline);
    let find = |name| {
        pipeline
            .0
            .by_name(name)
            .ok_or_else(|| error(format!("no {name}")))
    };
    find("source")?.set_property("uri", url.as_str());
    let sink = find("sink")?
        .downcast::<gst_app::AppSink>()
        .map_err(|_| error("no sink".to_owned()))?;

    // Paused, it decodes one frame and waits.
    let wait = || {
        let (result, ..) = pipeline.0.state(TIMEOUT);
        match result {
            Ok(gst::StateChangeSuccess::Async) => Err(error("it took too long".to_owned())),
            Ok(_) => Ok(()),
            Err(_) => Err(error(pipeline.reason())),
        }
    };
    // If this fails, waiting for it does too.
    let _ = pipeline.0.set_state(gst::State::Paused);
    wait()?;
    let position = gst::ClockTime::try_from(position)
        .map_err(|_| error("the position is too far".to_owned()))?;
    pipeline
        .0
        .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, position)
        .map_err(|source| error(source.to_string()))?;
    wait()?;
    let sample = sink
        .try_pull_preroll(TIMEOUT)
        .ok_or_else(|| error("there is no frame there".to_owned()))?;
    let mut image =
        to_image(&sample).ok_or_else(|| error("the frame has an unknown layout".to_owned()))?;
    image.apply_orientation(orientation(&sink));
    Ok(image)
}

/// Stops when it is dropped. GStreamer complains about a pipeline that is freed while it runs.
struct Running(gst::Pipeline);

impl Running {
    /// The error that made it stop.
    fn reason(&self) -> String {
        let message = self
            .0
            .bus()
            .and_then(|bus| bus.pop_filtered(&[gst::MessageType::Error]));
        match message.as_ref().map(|message| message.view()) {
            Some(gst::MessageView::Error(error)) => error.error().to_string(),
            _ => "unknown error".to_owned(),
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

/// How to turn the frames of a video to get them the right way up. Phones film upright videos lying on their side.
fn orientation(sink: &gst_app::AppSink) -> Orientation {
    let mut orientation = Orientation::NoTransforms;
    let Some(pad) = sink.static_pad("sink") else {
        return orientation;
    };
    // The video as a whole and each track in it can have tags.
    pad.sticky_events_foreach(|event| {
        if let gst::EventView::Tag(event) = event.view()
            && let Some(tag) = event.tag().get::<gst::tags::ImageOrientation>()
        {
            orientation = match tag.get() {
                "rotate-90" => Orientation::Rotate90,
                "rotate-180" => Orientation::Rotate180,
                "rotate-270" => Orientation::Rotate270,
                "flip-rotate-0" => Orientation::FlipHorizontal,
                "flip-rotate-90" => Orientation::Rotate90FlipH,
                "flip-rotate-180" => Orientation::FlipVertical,
                "flip-rotate-270" => Orientation::Rotate270FlipH,
                _ => Orientation::NoTransforms,
            };
        }
        std::ops::ControlFlow::Continue(gst::EventForeachAction::Keep)
    });
    orientation
}

fn to_image(sample: &gst::Sample) -> Option<DynamicImage> {
    let caps = sample.caps()?.structure(0)?;
    let width = u32::try_from(caps.get::<i32>("width").ok()?).ok()?;
    let height = u32::try_from(caps.get::<i32>("height").ok()?).ok()?;
    let columns = usize::try_from(width).ok()?;
    let data = sample.buffer()?.map_readable().ok()?;
    match caps.get::<&str>("format").ok()? {
        "RGB" => {
            let row = columns * 3;
            // GStreamer fills up each row of pixels to a multiple of four bytes.
            let rows = data.chunks_exact(row.next_multiple_of(4));
            let pixels = rows.map(|line| &line[..row]).collect::<Vec<_>>().concat();
            RgbImage::from_raw(width, height, pixels).map(Into::into)
        }
        "RGBA64_LE" => {
            // Two bytes for each colour. The last is how see-through it is, which a video isn't.
            let pixels = data.chunks_exact(8).flat_map(|pixel| {
                [0, 2, 4].map(|byte| u16::from_le_bytes([pixel[byte], pixel[byte + 1]]))
            });
            ImageBuffer::<Rgb<u16>, _>::from_raw(width, height, pixels.collect()).map(Into::into)
        }
        _ => None,
    }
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

/// What to tell `exiftool` to write, for a frame at `position` in a video that says this about itself.
fn tags(video: &Metadata, position: Duration) -> Vec<String> {
    let mut tags = Vec::new();
    // The model alone if the video doesn't give the make, as with a GoPro.
    if let Some(camera) = &video.camera {
        tags.push(format!("-IFD0:Model={camera}"));
    }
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
    if let Some(position) = video.position {
        let north = if position.latitude < 0.0 { 'S' } else { 'N' };
        let east = if position.longitude < 0.0 { 'W' } else { 'E' };
        tags.push(format!("-GPS:GPSLatitude={}", position.latitude.abs()));
        tags.push(format!("-GPS:GPSLatitudeRef={north}"));
        tags.push(format!("-GPS:GPSLongitude={}", position.longitude.abs()));
        tags.push(format!("-GPS:GPSLongitudeRef={east}"));
    }
    tags
}

#[cfg(test)]
mod tests {
    use std::{process::Command, time::SystemTime};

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
            save(&self.exiftool, &self.photos(), still).await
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
        let image = read_frame(&path, Duration::from_millis(500)).unwrap();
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
        let image = read_frame(&path, Duration::from_millis(500))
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
        let tags = tags(&video, Duration::from_millis(1418));
        assert!(tags.contains(&"-ExifIFD:DateTimeOriginal=2026:11:15 20:36:00".to_owned()));
        assert!(tags.contains(&"-ExifIFD:SubSecTimeOriginal=418".to_owned()));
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
