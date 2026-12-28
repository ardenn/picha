//! Making a copy of a video with its telemetry on top. The video itself is only read.

mod draw;
mod ride;

use std::{
    fmt::Write,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use gst::prelude::*;
use image::{RgbImage, imageops::FilterType, metadata::Orientation};
use jiff::SignedDuration;
use picha_telemetry::Recording;
use tempfile::TempPath;
use tokio_util::sync::CancellationToken;

use draw::Panel;
pub use draw::{Colour, Colours};
use ride::Ride;

use crate::{
    edit::plan::{
        QUICKTIME_TIME, VIDEO_LOCATION, VIDEO_TIME, video_location, write_offset, write_time,
    },
    exiftool::{Exiftool, ExiftoolError},
    frame::{self, Format, FrameError, Running},
    gopro::Mp4Error,
    metadata::{self, Location, Metadata, MetadataError},
    sync::run_blocking,
};

const PANELS: [Panel; 2] = [Panel::Outline, Panel::Readings];
/// The overlay changes at most about this many times a second, also in videos with more frames.
const MAX_CHANGES: i32 = 31;
/// How often to report the progress, and to look whether to stop.
const REPORT_EVERY: gst::ClockTime = gst::ClockTime::from_mseconds(200);

/// Why a copy wasn't made.
#[derive(Debug, thiserror::Error)]
pub enum OverlayError {
    #[error("the camera never knew where it was, so there is nothing to show")]
    NoTrack,
    #[error("there is already a file at {}", .0.display())]
    Exists(PathBuf),
    #[error("the copy can't replace the video itself")]
    SameFile,
    #[error("GStreamer has nothing that can make a video of {width} × {height}")]
    NoEncoder { width: i32, height: i32 },
    #[error("it was cancelled")]
    Cancelled,
    #[error("could not read the telemetry")]
    Telemetry(#[from] Mp4Error),
    #[error(transparent)]
    Read(#[from] FrameError),
    #[error("could not make the video: {0}")]
    Make(String),
    #[error("could not save {}", path.display())]
    Save { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Metadata(#[from] MetadataError),
    #[error(transparent)]
    Exiftool(#[from] ExiftoolError),
    #[error("`exiftool` could not write the time and place: {0}")]
    Write(String),
}

/// A copy to make.
#[derive(Debug, Clone)]
pub struct Overlay {
    /// The original, straight from a camera that records its telemetry.
    pub video: PathBuf,
    /// Where the copy goes, as an MP4.
    pub copy: PathBuf,
    /// Whether it may take the place of a file that is there already.
    pub replace: bool,
    pub colours: Colours,
}

/// Makes a copy of a video with its speed, altitude, distance and way on top. It has the size, frame rate, sound, time
/// and place of the original, but no telemetry of its own.
///
/// `on_progress` gets how much is done, from 0 to 1, a few times a second.
///
/// # Errors
///
/// Returns an error if the video can't be read or has no GPS track, if the copy can't be made or saved, or if it was
/// cancelled. No unfinished copy is left behind.
pub async fn save(
    exiftool: &Exiftool,
    overlay: Overlay,
    on_progress: impl FnMut(f64) + Send + 'static,
    cancel: CancellationToken,
) -> Result<(), OverlayError> {
    if is_same_file(&overlay.video, &overlay.copy) {
        return Err(OverlayError::SameFile);
    }
    if !overlay.replace && overlay.copy.exists() {
        return Err(OverlayError::Exists(overlay.copy));
    }
    let metadata = metadata::read(exiftool, &overlay.video).await?;
    let path = overlay.copy.clone();
    let failed = |source| OverlayError::Save {
        path: path.clone(),
        source,
    };
    let temporary = temporary(&overlay.copy).map_err(failed)?;

    let (video, colours) = (overlay.video.clone(), overlay.colours);
    let stop = cancel.clone();
    let temporary = run_blocking(move || {
        let format = frame::format(&video)?;
        let encoder = Encoder::find(&format)?;
        let ride = Ride::new(&Recording::open(&video)?.stretches()).ok_or(OverlayError::NoTrack)?;
        make(
            &video,
            &temporary,
            &format,
            encoder,
            ride,
            colours,
            on_progress,
            &stop,
        )?;
        Ok::<_, OverlayError>(temporary)
    })
    .await?;

    let mut options = vec!["-overwrite_original".to_owned()];
    options.extend(tags(&metadata));
    let options: Vec<_> = options.iter().map(String::as_str).collect();
    let answer = exiftool.run(&options, &[&temporary]).await?;
    if !answer.is_ok {
        return Err(OverlayError::Write(answer.messages));
    }
    if cancel.is_cancelled() {
        return Err(OverlayError::Cancelled);
    }

    let modified = fs::metadata(&overlay.video).and_then(|metadata| metadata.modified());
    // `exiftool` has replaced the file, so it has to be opened again.
    let file = fs::File::options().write(true).open(&temporary);
    file.and_then(|file| {
        file.set_modified(modified?)?;
        file.sync_all()
    })
    .map_err(failed)?;
    if overlay.replace {
        temporary
            .persist(&path)
            .map_err(|error| failed(error.error))
    } else {
        temporary.persist_noclobber(&path).map_err(|error| {
            if error.error.kind() == io::ErrorKind::AlreadyExists {
                OverlayError::Exists(path.clone())
            } else {
                failed(error.error)
            }
        })
    }
}

fn is_same_file(video: &Path, copy: &Path) -> bool {
    match (video.canonicalize(), copy.canonicalize()) {
        (Ok(video), Ok(copy)) => video == copy,
        _ => false,
    }
}

/// Makes an empty file beside the copy. Its name starts with a dot, so that a scan skips it.
fn temporary(copy: &Path) -> io::Result<TempPath> {
    let folder = copy
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty());
    let mut builder = tempfile::Builder::new();
    builder.prefix(".picha-").suffix(".mp4");
    // Temporary files are normally private, but a video should get the same permissions as any other new file.
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    let file = builder.tempfile_in(folder.unwrap_or(Path::new(".")))?;
    Ok(file.into_temp_path())
}

/// What to tell `exiftool` to write, for a copy of a video that says this about itself.
fn tags(video: &Metadata) -> Vec<String> {
    let mut tags = Vec::new();
    if let Some(camera) = &video.camera {
        tags.push(format!("-Keys:Model={camera}"));
    }
    if let Some(taken) = video.taken {
        let time = write_time(taken);
        if let Some(offset) = video.offset {
            tags.push(format!("-{VIDEO_TIME}={time}{}", write_offset(offset)));
        }
        // In UTC if possible, as the standard has it.
        let utc = video.offset.and_then(|offset| {
            let since = SignedDuration::from_secs(offset.seconds().into());
            taken.checked_sub(since).ok()
        });
        // The `#` has it stored as it is. Otherwise `exiftool` would take it for the time zone of this computer.
        let time = write_time(utc.unwrap_or(taken));
        tags.push(format!("-{QUICKTIME_TIME}#={time}"));
    }
    if let Some(position) = video.position {
        let location = video_location(Location {
            position,
            elevation: None,
        });
        tags.push(format!("-{VIDEO_LOCATION}={location}"));
    }
    tags
}

/// A frame of a video, to show what its copy will look like.
#[derive(Debug)]
pub struct Preview {
    frame: RgbImage,
    ride: Ride,
    /// In seconds.
    time: f64,
}

impl Preview {
    /// Reads the frame that is shown at `position`, with its longest side at most `side` pixels.
    ///
    /// This decodes video, so it must not run on a thread that has to stay responsive.
    ///
    /// # Errors
    ///
    /// Returns an error if the video can't be read, or has no GPS track.
    pub fn open(video: &Path, position: Duration, side: u32) -> Result<Self, OverlayError> {
        let ride = Ride::new(&Recording::open(video)?.stretches()).ok_or(OverlayError::NoTrack)?;
        // At the very end, there is no frame.
        let frame = frame::exact(video, position).or_else(|_| frame::early(video, side))?;
        let frame = if frame.width().max(frame.height()) > side {
            frame.resize(side, side, FilterType::Triangle)
        } else {
            frame
        };
        Ok(Self {
            frame: frame.into_rgb8(),
            ride,
            time: position.as_secs_f64(),
        })
    }

    /// Draws the telemetry on the frame.
    ///
    /// # Errors
    ///
    /// Returns an error if there isn't enough memory.
    pub fn draw(&self, colours: Colours) -> Result<RgbImage, OverlayError> {
        let failed = |_| OverlayError::Make("the preview is too large".to_owned());
        let size = |length: u32| i32::try_from(length).map_err(failed);
        let size = (size(self.frame.width())?, size(self.frame.height())?);
        let moment = self.ride.at(self.time);
        let mut image = self.frame.clone();
        for panel in PANELS {
            let area = panel.area(size.0, size.1);
            let pixels = draw::draw(panel, size, &self.ride, &moment, colours)
                .map_err(|error| OverlayError::Make(error.to_string()))?;
            let columns = area.x..area.x + area.width;
            let places =
                (area.y..area.y + area.height).flat_map(|y| columns.clone().map(move |x| (x, y)));
            for ((x, y), [blue, green, red, opacity]) in places.zip(pixels.as_chunks::<4>().0) {
                let pixel = image.get_pixel_mut(x.unsigned_abs(), y.unsigned_abs());
                for (below, above) in pixel.0.iter_mut().zip([red, green, blue]) {
                    let rest = u16::from(*below) * u16::from(255 - opacity) / 255;
                    *below = above.saturating_add(u8::try_from(rest).unwrap_or(u8::MAX));
                }
            }
        }
        Ok(image)
    }
}

/// Something that makes a compressed video.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Encoder {
    /// The element of `GStreamer`.
    name: &'static str,
    /// Its settings, and what has to come after it.
    options: &'static str,
    /// Whether it runs on the graphics chip, and takes frames that are already there.
    is_hardware: bool,
    max_width: i32,
}

impl Encoder {
    /// The best comes first. With a constant quality, a busy video gets a larger file rather than a worse picture.
    const ALL: [Self; 4] = [
        Self {
            name: "vah265enc",
            options: "rate-control=cqp qpi=22 qpp=24 ! h265parse",
            is_hardware: true,
            max_width: 8192,
        },
        Self {
            name: "vah264enc",
            options: "rate-control=cqp qpi=20 qpp=22 ! h264parse",
            is_hardware: true,
            max_width: 4096,
        },
        Self {
            name: "x264enc",
            options: "pass=quant quantizer=20 speed-preset=veryfast ! h264parse",
            is_hardware: false,
            max_width: 8192,
        },
        Self {
            name: "openh264enc",
            options: "rate-control=bitrate bitrate=45000000 ! h264parse",
            is_hardware: false,
            max_width: 3840,
        },
    ];

    fn find(format: &Format) -> Result<Self, OverlayError> {
        let Format { width, height, .. } = *format;
        // The first use of GStreamer, reading the format, has already prepared it.
        Self::ALL
            .into_iter()
            .filter(|encoder| width.max(height) <= encoder.max_width)
            .find(|encoder| gst::ElementFactory::find(encoder.name).is_some())
            .ok_or(OverlayError::NoEncoder { width, height })
    }
}

/// Describes the pipeline, for a video whose frames have this size once they are the right way up.
fn describe(format: &Format, encoder: Encoder, (width, height): (i32, i32)) -> String {
    let Encoder {
        name,
        options,
        is_hardware,
        ..
    } = encoder;
    let turn = match (format.orientation, is_hardware) {
        (Orientation::NoTransforms, _) => "",
        (_, true) => "! vapostproc video-direction=auto",
        (_, false) => "! videoflip video-direction=auto",
    };
    // The frames stay in the memory of the graphics chip all the way.
    let (mixer, layout) = match (is_hardware, format.is_deep) {
        (true, true) => (
            "vacompositor",
            "video/x-raw(memory:VAMemory),format=P010_10LE",
        ),
        (true, false) => ("vacompositor", "video/x-raw(memory:VAMemory),format=NV12"),
        (false, _) => ("compositor", "video/x-raw"),
    };
    let convert = if is_hardware { "" } else { "! videoconvert" };
    let colorimetry = match &format.colorimetry {
        Some(colorimetry) if is_hardware => format!(",colorimetry={colorimetry}"),
        _ => String::new(),
    };
    let rate = format.rate;
    let places = PANELS.iter().zip(1..).map(|(panel, pad)| {
        let area = panel.area(width, height);
        // The last picture stays until the end of the video.
        format!(
            "sink_{pad}::xpos={} sink_{pad}::ypos={} sink_{pad}::zorder={pad} \
             sink_{pad}::repeat-after-eos=true ",
            area.x, area.y
        )
    });
    let places: String = places.collect();
    let mut text = format!(
        "{mixer} name=mix {places} \
         ! {layout},width={width},height={height},framerate={rate}{colorimetry} \
         ! queue {convert} ! {name} {options} ! queue ! mp4mux name=mux ! filesink name=sink \
         filesrc name=source ! qtdemux name=demux \
         demux.video_0 ! queue ! decodebin {turn} ! queue ! mix.sink_0 "
    );
    if format.has_sound {
        // Copied as it is.
        text += "demux.audio_0 ! queue ! mux. ";
    }
    for index in 0..PANELS.len() {
        // Writing to a string can't fail.
        let _ = write!(
            text,
            "appsrc name=panel{index} format=time ! queue max-size-buffers=3 ! mix.sink_{} ",
            index + 1
        );
    }
    text
}

/// Makes the copy, and returns once it is complete.
#[expect(clippy::too_many_arguments)]
fn make(
    video: &Path,
    copy: &Path,
    format: &Format,
    encoder: Encoder,
    ride: Ride,
    colours: Colours,
    mut on_progress: impl FnMut(f64),
    cancel: &CancellationToken,
) -> Result<(), OverlayError> {
    let failed = |error: &dyn std::fmt::Display| OverlayError::Make(error.to_string());
    let is_sideways = matches!(
        format.orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    );
    let size = if is_sideways {
        (format.height, format.width)
    } else {
        (format.width, format.height)
    };
    let pipeline = gst::parse::launch(&describe(format, encoder, size))
        .map_err(|error| failed(&error))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| failed(&"no pipeline"))?;
    let pipeline = Running(pipeline);
    let find = |name: &str| {
        pipeline
            .by_name(name)
            .ok_or_else(|| failed(&format!("no {name}")))
    };
    find("source")?.set_property("location", video);
    find("sink")?.set_property("location", copy);
    let length = format.length;
    let ride = Arc::new(ride);
    for (index, panel) in PANELS.into_iter().enumerate() {
        let source = find(&format!("panel{index}"))?
            .downcast::<gst_app::AppSrc>()
            .map_err(|_| failed(&"no source"))?;
        let ride = Arc::clone(&ride);
        let draw = move |time| draw::draw(panel, size, &ride, &ride.at(time), colours);
        feed(&source, panel.area(size.0, size.1), format, draw);
    }

    let bus = pipeline.bus().ok_or_else(|| failed(&"no bus"))?;
    if pipeline.set_state(gst::State::Playing).is_err() {
        return Err(failed(&pipeline.reason()));
    }
    let wanted = [gst::MessageType::Eos, gst::MessageType::Error];
    loop {
        if cancel.is_cancelled() {
            return Err(OverlayError::Cancelled);
        }
        let message = bus.timed_pop_filtered(REPORT_EVERY, &wanted);
        match message.as_ref().map(|message| message.view()) {
            Some(gst::MessageView::Eos(_)) => return Ok(()),
            Some(gst::MessageView::Error(error)) => return Err(failed(&error.error())),
            _ => {
                if let Some(position) = pipeline.query_position::<gst::ClockTime>() {
                    let done = Duration::from(position).as_secs_f64() / length.as_secs_f64();
                    on_progress(done.clamp(0.0, 1.0));
                }
            }
        }
    }
}

/// Has a source of the pipeline ask for each picture of a panel when it needs it. `draw` gets the time in seconds.
fn feed(
    source: &gst_app::AppSrc,
    area: draw::Area,
    format: &Format,
    draw: impl Fn(f64) -> Result<Vec<u8>, cairo::Error> + Send + 'static,
) {
    let rate = change_rate(format.rate);
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", "BGRA")
        .field("width", area.width)
        .field("height", area.height)
        .field("framerate", rate)
        .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
        .build();
    source.set_caps(Some(&caps));
    // In billionths of a second, from the number of a picture.
    let start = move |index: u64| {
        let (numerator, denominator) = (i64::from(rate.numer()), i64::from(rate.denom()));
        gst::ClockTime::SECOND
            .mul_div_floor(index * denominator.unsigned_abs(), numerator.unsigned_abs())
            .unwrap_or(gst::ClockTime::ZERO)
    };
    let length = format.length;
    let mut index = 0;
    let need_data = move |source: &gst_app::AppSrc, _| {
        let (from, to) = (start(index), start(index + 1));
        // A picture that lasts longer than the video would make the copy longer too.
        if index > 0 && Duration::from(to) > length {
            let _ = source.end_of_stream();
            return;
        }
        match draw(Duration::from(from).as_secs_f64()) {
            Ok(pixels) => {
                let mut buffer = gst::Buffer::from_mut_slice(pixels);
                if let Some(buffer) = buffer.get_mut() {
                    buffer.set_pts(from);
                    buffer.set_duration(to - from);
                }
                // Only fails once the pipeline stops.
                let _ = source.push_buffer(buffer);
            }
            Err(error) => {
                gst::element_error!(source, gst::StreamError::Failed, ("{error}"));
            }
        }
        index += 1;
    };
    let callbacks = gst_app::AppSrcCallbacks::builder().need_data(need_data);
    source.set_callbacks(callbacks.build());
}

/// How often to change the overlay: with every frame of the video, or with every second or third, and so on.
fn change_rate(video: gst::Fraction) -> gst::Fraction {
    let (numerator, denominator) = (video.numer(), video.denom());
    if numerator <= 0 || denominator <= 0 {
        // The video doesn't say how many frames it has.
        return gst::Fraction::new(30, 1);
    }
    let frames = (numerator - 1) / (MAX_CHANGES * denominator) + 1;
    gst::Fraction::new(numerator, denominator * frames)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use tempfile::TempDir;

    use super::{ride::tests::stretches, *};

    /// Comes with ffmpeg, so it is there on any computer that runs the tests.
    const ENCODER: Encoder = Encoder {
        name: "avenc_mpeg4",
        options: "bitrate=20000000 ! mpeg4videoparse",
        is_hardware: false,
        max_width: 4096,
    };

    /// Makes a grey video of two seconds, with more options for ffmpeg.
    fn video(folder: &TempDir, options: &[&str]) -> PathBuf {
        let path = folder.path().join("a b.mp4");
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi"])
            .args(["-i", "color=gray:size=640x360:rate=30000/1001:duration=2"])
            .args(options)
            .args(["-c:v", "mpeg4", "-q:v", "1"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        path
    }

    fn make_copy(video: &Path, cancel: &CancellationToken) -> Result<PathBuf, OverlayError> {
        let copy = video.with_file_name("copy.mp4");
        let format = frame::format(video).unwrap();
        // Starts where the GPS already knows the place.
        let mut stretches = stretches();
        let start = stretches[0][0].video_time;
        for point in stretches.iter_mut().flatten() {
            point.video_time -= start;
        }
        let ride = Ride::new(&stretches).unwrap();
        make(
            video,
            &copy,
            &format,
            ENCODER,
            ride,
            Colours::default(),
            |_| (),
            cancel,
        )?;
        Ok(copy)
    }

    /// Reads a value of a video with `ffprobe`.
    fn probe(path: &Path, options: &[&str]) -> String {
        let output = Command::new("ffprobe")
            .args(["-v", "error", "-of", "default=nk=1:nw=1"])
            .args(options)
            .arg(path)
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn puts_the_overlay_on_every_frame_and_keeps_the_sound() {
        let folder = tempfile::tempdir().unwrap();
        let sound = ["-f", "lavfi", "-i", "sine=duration=2", "-c:a", "aac"];
        let video = video(&folder, &sound);
        let copy = make_copy(&video, &CancellationToken::new()).unwrap();

        let frames = ["-count_packets", "-select_streams", "v"];
        let frames = [&frames[..], &["-show_entries", "stream=nb_read_packets"]].concat();
        assert_eq!(probe(&copy, &frames), "60");
        // Without the silence that ffmpeg puts before the start.
        let sound = [
            "-select_streams",
            "a",
            "-show_entries",
            "stream=codec_name,duration",
        ];
        let sound = probe(&copy, &sound);
        let length = sound.strip_prefix("aac\n").unwrap().parse::<f64>().unwrap();
        assert!((length - 2.0).abs() < 0.03, "{length}");

        for time in [0, 1900] {
            let image = frame::exact(&copy, Duration::from_millis(time))
                .unwrap()
                .into_rgb8();
            assert_eq!(image.dimensions(), (640, 360));
            let plain = image.get_pixel(320, 60).0;
            assert!(
                plain.iter().all(|value| value.abs_diff(128) < 6),
                "{plain:?}"
            );
            // The digits of the speed are white, and nearly the only thing that is.
            let digits = (290..350).flat_map(|x| (285..320).map(move |y| (x, y)));
            let white = digits.filter(|(x, y)| image.get_pixel(*x, *y).0.iter().all(|v| *v > 240));
            assert!(white.count() > 200, "at {time} ms");
        }
    }

    #[test]
    fn turns_an_upright_video_and_puts_the_overlay_the_right_way_up() {
        let folder = tempfile::tempdir().unwrap();
        let flat = video(&folder, &[]);
        let upright = folder.path().join("upright.mp4");
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-display_rotation:v:0", "-90", "-i"])
            .arg(&flat)
            .args(["-c", "copy"])
            .arg(&upright)
            .status()
            .unwrap();
        assert!(made.success());
        let copy = make_copy(&upright, &CancellationToken::new()).unwrap();
        let image = frame::exact(&copy, Duration::from_secs(1))
            .unwrap()
            .into_rgb8();
        assert_eq!(image.dimensions(), (360, 640));
        let white = |rows: std::ops::Range<u32>| {
            let places = rows.flat_map(|y| (0..360).map(move |x| (x, y)));
            places
                .filter(|(x, y)| image.get_pixel(*x, *y).0.iter().all(|v| *v > 240))
                .count()
        };
        assert!(white(520..640) > 200);
        assert_eq!(white(200..500), 0);
    }

    #[test]
    fn the_preview_looks_like_the_copy() {
        let folder = tempfile::tempdir().unwrap();
        let copy = make_copy(&video(&folder, &[]), &CancellationToken::new()).unwrap();
        let copy = frame::exact(&copy, Duration::from_secs(1)).unwrap();
        let mut stretches = stretches();
        let start = stretches[0][0].video_time;
        for point in stretches.iter_mut().flatten() {
            point.video_time -= start;
        }
        let preview = Preview {
            frame: RgbImage::from_pixel(640, 360, image::Rgb([128; 3])),
            ride: Ride::new(&stretches).unwrap(),
            time: 1.0,
        };
        let preview = preview.draw(Colours::default()).unwrap();
        let copy = copy.into_rgb8();
        let pairs = preview.as_raw().iter().zip(copy.as_raw());
        let far = pairs.filter(|(a, b)| a.abs_diff(**b) > 40).count();
        // Compression and colours that are stored for four pixels at a time make a difference at the edges.
        assert!(far * 50 < preview.as_raw().len(), "{far}");
    }

    #[test]
    fn stops_when_it_is_cancelled() {
        let folder = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result = make_copy(&video(&folder, &[]), &cancel);
        assert!(matches!(result, Err(OverlayError::Cancelled)));
    }

    #[tokio::test]
    async fn never_replaces_the_video_or_leaves_anything_unfinished() {
        let folder = tempfile::tempdir().unwrap();
        let video = video(&folder, &[]);
        let (exiftool, task) = Exiftool::new();
        tokio::spawn(task);
        let save = async |copy: &Path, replace| {
            let overlay = Overlay {
                video: video.clone(),
                copy: copy.to_owned(),
                replace,
                colours: Colours::default(),
            };
            save(&exiftool, overlay, |_| (), CancellationToken::new())
                .await
                .unwrap_err()
        };
        assert!(matches!(save(&video, true).await, OverlayError::SameFile));
        let taken = folder.path().join("taken.mp4");
        fs::write(&taken, "something else").unwrap();
        assert!(matches!(save(&taken, false).await, OverlayError::Exists(_)));
        // It has no telemetry, or this computer has no encoder.
        save(&taken, true).await;
        assert_eq!(fs::read_to_string(&taken).unwrap(), "something else");
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 2);
    }

    #[test]
    fn changes_at_most_thirty_times_a_second() {
        let rate = |numerator, denominator| {
            let rate = change_rate(gst::Fraction::new(numerator, denominator));
            f64::from(rate.numer()) / f64::from(rate.denom())
        };
        for (video, changes) in [
            ((30000, 1001), 29.97),
            ((120_000, 1001), 29.97),
            ((25, 1), 25.0),
        ] {
            assert!((rate(video.0, video.1) - changes).abs() < 0.01);
        }
        assert!((rate(0, 1) - 30.0).abs() < 0.01);
    }

    #[test]
    fn describes_the_copy_like_the_video() {
        let video = Metadata {
            camera: Some("HERO13 Black".into()),
            taken: Some(jiff::civil::date(2026, 11, 15).at(20, 35, 59, 0)),
            offset: Some(jiff::tz::Offset::constant(-4)),
            position: Some(metadata::Position {
                latitude: 13.0969,
                longitude: -59.6145,
            }),
            ..Metadata::default()
        };
        let expected = [
            "-Keys:Model=HERO13 Black",
            "-Keys:CreationDate=2026:11:15 20:35:59-04:00",
            "-QuickTime:CreateDate#=2026:11:16 00:35:59",
            "-Keys:GPSCoordinates=13.0969000 -59.6145000",
        ];
        assert_eq!(tags(&video), expected);
    }
}
