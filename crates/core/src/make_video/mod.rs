//! Making a video from another: faster, with its telemetry on top, or both. The original is only read.

mod draw;
mod library;
mod ride;

use std::{
    ffi::OsString,
    fmt::Write,
    fs, io,
    path::{self, Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use gst::prelude::*;
use image::{RgbImage, imageops::FilterType, metadata::Orientation};
use jiff::SignedDuration;
use picha_telemetry::{GpsPoint, Recording};
use tempfile::TempPath;
use tokio_util::sync::CancellationToken;

use draw::Panel;
pub use draw::{Colour, Colours};
pub use library::{Made, MakeEvent, Order, earlier, make_for_library};
use ride::Ride;

use crate::{
    database::DatabaseError,
    edit::plan::{
        QUICKTIME_TIME, VIDEO_LOCATION, VIDEO_TIME, video_location, write_offset, write_time,
    },
    exiftool::{Exiftool, ExiftoolError},
    frame::{self, Format, FrameError, Running},
    gopro::{Gps, Mp4Error},
    metadata::{self, Location, Metadata, MetadataError},
    recipe::{self, OriginalError},
    sync::run_blocking,
};

const PANELS: [Panel; 2] = [Panel::Outline, Panel::Readings];
/// A faster video has at most about this many frames a second. The others would only make the file larger.
const MAX_RATE: i32 = 61;
/// The overlay changes at most about this many times a second, also in videos with more frames.
const MAX_CHANGES: i32 = 31;
/// How often to report the progress, and to look whether to stop.
const REPORT_EVERY: gst::ClockTime = gst::ClockTime::from_mseconds(200);

/// Why a copy wasn't made.
#[derive(Debug, thiserror::Error)]
pub enum MakeError {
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
    #[error(transparent)]
    Original(#[from] OriginalError),
    #[error(transparent)]
    Database(#[from] DatabaseError),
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
pub struct NewVideo {
    /// The original, straight from a camera that records its telemetry.
    pub video: PathBuf,
    /// Where the copy goes, as an MP4.
    pub copy: PathBuf,
    /// Whether it may take the place of a file that is there already.
    pub replace: bool,
    /// How many times as fast it plays, at least 1.
    pub speed: u32,
    /// The colours of its telemetry, or `None` to leave that out.
    pub telemetry: Option<Colours>,
}

/// Makes a copy of a video that is faster, or has its speed, altitude, distance and way on top. It has the size, time
/// and place of the original, but no telemetry of its own. The sound is only kept at the original speed.
///
/// `on_progress` gets how much is done, from 0 to 1, a few times a second.
///
/// # Errors
///
/// Returns an error if the video can't be read or has no GPS track to show, if the copy can't be made or saved, or if it
/// was cancelled. No unfinished copy is left behind.
pub async fn save(
    exiftool: &Exiftool,
    new: NewVideo,
    on_progress: impl FnMut(f64) + Send + 'static,
    cancel: CancellationToken,
) -> Result<(), MakeError> {
    if is_same_file(&new.video, &new.copy) {
        return Err(MakeError::SameFile);
    }
    if !new.replace && new.copy.exists() {
        return Err(MakeError::Exists(new.copy));
    }
    let finished = render(exiftool, &new, on_progress, &cancel).await?;
    persist(finished, &new.copy, new.replace)
}

/// Makes the video under a temporary name beside where it goes. Dropping the result deletes it.
async fn render(
    exiftool: &Exiftool,
    new: &NewVideo,
    on_progress: impl FnMut(f64) + Send + 'static,
    cancel: &CancellationToken,
) -> Result<TempPath, MakeError> {
    let metadata = metadata::read(exiftool, &new.video).await?;
    let path = new.copy.clone();
    let failed = |source| MakeError::Save {
        path: path.clone(),
        source,
    };
    let temporary = temporary(&new.copy).map_err(failed)?;

    let (video, telemetry) = (new.video.clone(), new.telemetry);
    let position = metadata.position;
    let speed = new.speed.max(1);
    let stop = cancel.clone();
    let (temporary, location) = run_blocking(move || {
        let location = match position {
            Some(position) => Some(Location {
                position,
                elevation: None,
            }),
            // Often only the telemetry knows, which the new video won't have.
            None => Gps::read(&video)
                .ok()
                .flatten()
                .and_then(|gps| gps.start())
                .map(|filmed| filmed.location),
        };
        let format = frame::format(&video)?;
        let encoder = Encoder::find(&format)?;
        let telemetry = match telemetry {
            Some(colours) => {
                let stretches = Recording::open(&video)?.stretches();
                let ride = Ride::new(&stretches, speed).ok_or(MakeError::NoTrack)?;
                Some((ride, colours))
            }
            None => None,
        };
        let plan = Plan::new(format, speed);
        make(
            &video,
            &temporary,
            &plan,
            encoder,
            telemetry,
            on_progress,
            &stop,
        )?;
        Ok::<_, MakeError>((temporary, location))
    })
    .await?;

    let original = path::absolute(&new.video).map_err(failed)?;
    let mut options: Vec<OsString> = vec!["-overwrite_original".into()];
    // These come first, as they would win over anything that is copied before them.
    options.extend(tags(&metadata, location).into_iter().map(OsString::from));
    options.extend(recipe::copy_from(&original));
    options.extend(recipe::FOR_VIDEO.map(OsString::from));
    if metadata.position.is_some() {
        // The same place, but with its height if that is known. The `#` keeps it from being rounded.
        options.push(format!("-{VIDEO_LOCATION}#<{VIDEO_LOCATION}#").into());
    }
    let answer = exiftool.run(&options, &[&temporary]).await?;
    if !answer.is_ok {
        return Err(MakeError::Write(answer.messages));
    }
    if cancel.is_cancelled() {
        return Err(MakeError::Cancelled);
    }

    let modified = fs::metadata(&new.video).and_then(|metadata| metadata.modified());
    // `exiftool` has replaced the file, so it has to be opened again.
    let file = fs::File::options().write(true).open(&temporary);
    file.and_then(|file| {
        file.set_modified(modified?)?;
        file.sync_all()
    })
    .map_err(failed)?;
    Ok(temporary)
}

/// Moves a finished video to `path`.
fn persist(finished: TempPath, path: &Path, replace: bool) -> Result<(), MakeError> {
    let result = if replace {
        finished.persist(path)
    } else {
        finished.persist_noclobber(path)
    };
    result.map_err(|error| {
        if !replace && error.error.kind() == io::ErrorKind::AlreadyExists {
            MakeError::Exists(path.to_owned())
        } else {
            MakeError::Save {
                path: path.to_owned(),
                source: error.error,
            }
        }
    })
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

/// What to tell `exiftool` about the time and place, for a copy of a video that says this about itself and
/// was filmed at `location`.
fn tags(video: &Metadata, location: Option<Location>) -> Vec<String> {
    let mut tags = Vec::new();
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
    if let Some(location) = location {
        let location = video_location(location);
        // Without the `#`, a height would have to be written in words.
        tags.push(format!("-{VIDEO_LOCATION}#={location}"));
    }
    tags
}

/// A frame of a video, to show what its copy will look like.
#[derive(Debug)]
pub struct Preview {
    frame: RgbImage,
    /// Where the camera went. Empty if it has no GPS, or that never knew.
    stretches: Vec<Vec<GpsPoint>>,
    /// In seconds.
    time: f64,
    length: Duration,
}

impl Preview {
    /// Reads the frame that is shown at `position`, with its longest side at most `side` pixels.
    ///
    /// This decodes video, so it must not run on a thread that has to stay responsive.
    ///
    /// # Errors
    ///
    /// Returns an error if the video can't be read, or if it is damaged.
    pub fn open(video: &Path, position: Duration, side: u32) -> Result<Self, MakeError> {
        // Most cameras record no telemetry, which counts as an error.
        let recording = Recording::open(video);
        let stretches = recording.map_or_else(|_| Vec::new(), |recording| recording.stretches());
        let length = frame::format(video)?.length;
        // At the very end, there is no frame.
        let frame = frame::exact(video, position).or_else(|_| frame::early(video, side))?;
        let frame = if frame.width().max(frame.height()) > side {
            frame.resize(side, side, FilterType::Triangle)
        } else {
            frame
        };
        Ok(Self {
            frame: frame.into_rgb8(),
            stretches,
            time: position.as_secs_f64(),
            length,
        })
    }

    /// Whether there is telemetry to show.
    #[must_use]
    pub fn has_track(&self) -> bool {
        self.stretches.iter().any(|stretch| !stretch.is_empty())
    }

    /// How long the original is.
    #[must_use]
    pub fn length(&self) -> Duration {
        self.length
    }

    /// Draws the frame as it is in a video that plays `speed` times as fast, with its telemetry in these colours, if
    /// any.
    ///
    /// # Errors
    ///
    /// Returns an error if there isn't enough memory, or if there is no telemetry to show.
    pub fn draw(&self, speed: u32, telemetry: Option<Colours>) -> Result<RgbImage, MakeError> {
        let mut image = self.frame.clone();
        let Some(colours) = telemetry else {
            return Ok(image);
        };
        let ride = Ride::new(&self.stretches, speed.max(1)).ok_or(MakeError::NoTrack)?;
        let failed = |_| MakeError::Make("the preview is too large".to_owned());
        let size = |length: u32| i32::try_from(length).map_err(failed);
        let size = (size(self.frame.width())?, size(self.frame.height())?);
        let moment = ride.at(self.time);
        for panel in PANELS {
            let area = panel.area(size.0, size.1);
            let pixels = draw::draw(panel, size, &ride, &moment, colours)
                .map_err(|error| MakeError::Make(error.to_string()))?;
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
    settings: &'static str,
    /// Those for a faster video. Its frames have less in common, so the same quality would take far more room.
    faster_settings: &'static str,
    /// What has to come after it.
    parser: &'static str,
    /// Whether it runs on the graphics chip, and takes frames that are already there.
    is_hardware: bool,
    max_width: i32,
}

impl Encoder {
    /// The best comes first. With a constant quality, a busy video gets a larger file rather than a worse picture.
    const ALL: [Self; 4] = [
        Self {
            name: "vah265enc",
            settings: "rate-control=cqp qpi=22 qpp=24",
            faster_settings: "rate-control=cqp qpi=26 qpp=28",
            parser: "h265parse",
            is_hardware: true,
            max_width: 8192,
        },
        Self {
            name: "vah264enc",
            settings: "rate-control=cqp qpi=20 qpp=22",
            faster_settings: "rate-control=cqp qpi=24 qpp=26",
            parser: "h264parse",
            is_hardware: true,
            max_width: 4096,
        },
        Self {
            name: "x264enc",
            settings: "pass=quant quantizer=20 speed-preset=veryfast",
            faster_settings: "pass=quant quantizer=24 speed-preset=veryfast",
            parser: "h264parse",
            is_hardware: false,
            max_width: 8192,
        },
        Self {
            name: "openh264enc",
            settings: "rate-control=bitrate bitrate=45000000",
            faster_settings: "rate-control=bitrate bitrate=45000000",
            parser: "h264parse",
            is_hardware: false,
            max_width: 3840,
        },
    ];

    fn find(format: &Format) -> Result<Self, MakeError> {
        let Format { width, height, .. } = *format;
        // The first use of GStreamer, reading the format, has already prepared it.
        Self::ALL
            .into_iter()
            .filter(|encoder| width.max(height) <= encoder.max_width)
            .find(|encoder| gst::ElementFactory::find(encoder.name).is_some())
            .ok_or(MakeError::NoEncoder { width, height })
    }
}

/// How the frames of the new video follow from those of the original.
#[derive(Debug, Clone)]
struct Plan {
    /// Of the original.
    format: Format,
    speed: u32,
    /// How many frames the new video has for each second.
    rate: gst::Fraction,
}

impl Plan {
    fn new(format: Format, speed: u32) -> Self {
        let rate = if speed == 1 {
            format.rate
        } else {
            limit_rate(format.rate, MAX_RATE)
        };
        Self {
            format,
            speed,
            rate,
        }
    }

    /// How long the new video is.
    fn length(&self) -> Duration {
        self.format.length / self.speed
    }

    /// The size of the frames in pixels, once they are the right way up.
    fn size(&self) -> (i32, i32) {
        let Format { width, height, .. } = self.format;
        match self.format.orientation {
            Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH => (height, width),
            _ => (width, height),
        }
    }

    /// Which frame of the new video the original shows at `time`, counting from 0.
    fn slot(&self, time: gst::ClockTime) -> Option<u64> {
        // Times are rounded, so one could be just short of where the frame belongs.
        let half = frame_start(1, self.format.rate) / 2;
        let (numerator, denominator) = parts(self.rate);
        let slot = (time + half).mul_div_floor(
            numerator,
            denominator * gst::ClockTime::SECOND.nseconds() * u64::from(self.speed),
        )?;
        Some(slot.nseconds())
    }
}

/// When a frame starts, counting from 0.
fn frame_start(index: u64, rate: gst::Fraction) -> gst::ClockTime {
    let (numerator, denominator) = parts(rate);
    gst::ClockTime::SECOND
        .mul_div_floor(index * denominator, numerator)
        .unwrap_or(gst::ClockTime::ZERO)
}

fn parts(rate: gst::Fraction) -> (u64, u64) {
    (
        u64::from(rate.numer().unsigned_abs()),
        u64::from(rate.denom().unsigned_abs()),
    )
}

/// Describes the pipeline. Without telemetry, only the video goes into the mixer, which then keeps the rate steady.
fn describe(plan: &Plan, encoder: Encoder, panels: &[Panel]) -> String {
    let format = &plan.format;
    let (width, height) = plan.size();
    let Encoder {
        name,
        settings,
        faster_settings,
        parser,
        is_hardware,
        ..
    } = encoder;
    let settings = if plan.speed > 1 {
        faster_settings
    } else {
        settings
    };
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
    let rate = plan.rate;
    let places = panels.iter().zip(1..).map(|(panel, pad)| {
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
         ! queue {convert} ! {name} {settings} ! {parser} ! queue ! mp4mux name=mux ! filesink name=sink \
         filesrc name=source ! qtdemux name=demux \
         demux.video_0 ! queue ! decodebin {turn} ! identity name=pick ! queue ! mix.sink_0 "
    );
    if format.has_sound && plan.speed == 1 {
        // Copied as it is.
        text += "demux.audio_0 ! queue ! mux. ";
    }
    for index in 0..panels.len() {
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
fn make(
    video: &Path,
    copy: &Path,
    plan: &Plan,
    encoder: Encoder,
    telemetry: Option<(Ride, Colours)>,
    mut on_progress: impl FnMut(f64),
    cancel: &CancellationToken,
) -> Result<(), MakeError> {
    let failed = |error: &dyn std::fmt::Display| MakeError::Make(error.to_string());
    let size = plan.size();
    let panels: &[Panel] = if telemetry.is_some() { &PANELS } else { &[] };
    let pipeline = gst::parse::launch(&describe(plan, encoder, panels))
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
    if plan.speed > 1 {
        let pad = find("pick")?.static_pad("src");
        drop_frames(&pad.ok_or_else(|| failed(&"no pad"))?, plan.clone());
    }
    let length = plan.length();
    if let Some(telemetry) = telemetry.map(Arc::new) {
        for (index, &panel) in panels.iter().enumerate() {
            let source = find(&format!("panel{index}"))?
                .downcast::<gst_app::AppSrc>()
                .map_err(|_| failed(&"no source"))?;
            let telemetry = Arc::clone(&telemetry);
            let draw = move |time| {
                let (ride, colours) = &*telemetry;
                draw::draw(panel, size, ride, &ride.at(time), *colours)
            };
            feed(&source, panel.area(size.0, size.1), plan, draw);
        }
    }

    let bus = pipeline.bus().ok_or_else(|| failed(&"no bus"))?;
    if pipeline.set_state(gst::State::Playing).is_err() {
        return Err(failed(&pipeline.reason()));
    }
    let wanted = [gst::MessageType::Eos, gst::MessageType::Error];
    loop {
        if cancel.is_cancelled() {
            return Err(MakeError::Cancelled);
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

/// Lets through only the frames that a faster video shows, with the times at which it shows them.
fn drop_frames(pad: &gst::Pad, plan: Plan) {
    // Frames count from the start of the segment, the part of the video that is played, which isn't always at 0.
    let start = Mutex::new((gst::ClockTime::ZERO, None));
    let mask = gst::PadProbeType::BUFFER | gst::PadProbeType::EVENT_DOWNSTREAM;
    pad.add_probe(mask, move |_, info| {
        let mut state = start.lock().unwrap_or_else(PoisonError::into_inner);
        let (start, last) = &mut *state;
        match &mut info.data {
            Some(gst::PadProbeData::Event(event)) => {
                let gst::EventView::Segment(segment) = event.view() else {
                    return gst::PadProbeReturn::Ok;
                };
                let Some(segment) = segment.segment().downcast_ref::<gst::ClockTime>() else {
                    return gst::PadProbeReturn::Ok;
                };
                *start = segment.start().unwrap_or_default();
                // Without this, whatever comes next would wait for frames until the end of the original.
                let mut shorter = segment.clone();
                let stop = segment
                    .stop()
                    .map(|stop| *start + stop.saturating_sub(*start) / u64::from(plan.speed));
                shorter.set_stop(stop);
                shorter.set_duration(None::<gst::ClockTime>);
                *event = gst::event::Segment::builder(&shorter)
                    .seqnum(event.seqnum())
                    .build();
            }
            Some(gst::PadProbeData::Buffer(buffer)) => {
                let time = buffer.pts().and_then(|time| time.checked_sub(*start));
                let slot = time.and_then(|time| plan.slot(time));
                let Some(slot) = slot.filter(|slot| last.is_none_or(|last| *slot > last)) else {
                    return gst::PadProbeReturn::Drop;
                };
                *last = Some(slot);
                let (from, to) = (
                    frame_start(slot, plan.rate),
                    frame_start(slot + 1, plan.rate),
                );
                // Copies only the description of the frame, not its pixels, if something else still uses it.
                let buffer = buffer.make_mut();
                buffer.set_pts(*start + from);
                buffer.set_dts(None);
                buffer.set_duration(to - from);
            }
            _ => {}
        }
        gst::PadProbeReturn::Ok
    });
}

/// Has a source of the pipeline ask for each picture of a panel when it needs it. `draw` gets the time in the original,
/// in seconds.
fn feed(
    source: &gst_app::AppSrc,
    area: draw::Area,
    plan: &Plan,
    draw: impl Fn(f64) -> Result<Vec<u8>, cairo::Error> + Send + 'static,
) {
    let rate = limit_rate(plan.rate, MAX_CHANGES);
    let caps = gst::Caps::builder("video/x-raw")
        .field("format", "BGRA")
        .field("width", area.width)
        .field("height", area.height)
        .field("framerate", rate)
        .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
        .build();
    source.set_caps(Some(&caps));
    let (length, speed) = (plan.length(), f64::from(plan.speed));
    let mut index = 0;
    let need_data = move |source: &gst_app::AppSrc, _| {
        let (from, to) = (frame_start(index, rate), frame_start(index + 1, rate));
        // A picture that lasts longer than the video would make the copy longer too.
        if index > 0 && Duration::from(to) > length {
            let _ = source.end_of_stream();
            return;
        }
        match draw(Duration::from(from).as_secs_f64() * speed) {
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

/// The rate for only every second frame of a video, or every third, and so on, so that it is less than `limit`. The
/// same rate if it is already.
fn limit_rate(video: gst::Fraction, limit: i32) -> gst::Fraction {
    let (numerator, denominator) = (video.numer(), video.denom());
    if numerator <= 0 || denominator <= 0 {
        // The video doesn't say how many frames it has.
        return gst::Fraction::new(30, 1);
    }
    let frames = (numerator - 1) / (limit * denominator) + 1;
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
        settings: "bitrate=20000000",
        faster_settings: "bitrate=20000000",
        parser: "mpeg4videoparse",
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

    fn make_copy(video: &Path, cancel: &CancellationToken) -> Result<PathBuf, MakeError> {
        make_faster(video, 1, true, cancel)
    }

    fn make_faster(
        video: &Path,
        speed: u32,
        has_telemetry: bool,
        cancel: &CancellationToken,
    ) -> Result<PathBuf, MakeError> {
        let copy = video.with_file_name("copy.mp4");
        let format = frame::format(video).unwrap();
        // Starts where the GPS already knows the place.
        let mut stretches = stretches();
        let start = stretches[0][0].video_time;
        for point in stretches.iter_mut().flatten() {
            point.video_time -= start;
        }
        let ride = Ride::new(&stretches, speed).unwrap();
        make(
            video,
            &copy,
            &Plan::new(format, speed),
            ENCODER,
            has_telemetry.then_some((ride, Colours::default())),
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
            stretches,
            time: 1.0,
            length: Duration::from_secs(2),
        };
        let preview = preview.draw(1, Some(Colours::default())).unwrap();
        let copy = copy.into_rgb8();
        let pairs = preview.as_raw().iter().zip(copy.as_raw());
        let far = pairs.filter(|(a, b)| a.abs_diff(**b) > 40).count();
        // Compression and colours that are stored for four pixels at a time make a difference at the edges.
        assert!(far * 50 < preview.as_raw().len(), "{far}");
    }

    /// How many frames a video has, and how long it is in seconds.
    fn frames(video: &Path) -> (u32, f64) {
        let options = [
            "-count_packets",
            "-show_entries",
            "stream=nb_read_packets,duration",
        ];
        let text = probe(video, &options);
        let (length, count) = text
            .split_once('\n')
            .expect("only one stream, without sound");
        (count.parse().unwrap(), length.parse().unwrap())
    }

    #[test]
    fn a_faster_video_has_exactly_every_so_many_frames() {
        const STEP: i32 = 4;
        let folder = tempfile::tempdir().unwrap();
        // 60 frames that get lighter one by one, with sound. The second one starts a second into what is stored.
        let sound = ["-f", "lavfi", "-i", "sine=duration=2", "-c:a", "aac"];
        let lighter = ["-vf", "geq=lum='8+N*3.4':cb=128:cr=128"];
        let whole = video(&folder, &[&sound[..], &lighter[..]].concat());
        for speed in [2, 7, 8, 30] {
            let copy = make_faster(&whole, speed, false, &CancellationToken::new()).unwrap();
            let expected = 60_u32.div_ceil(speed);
            let (count, length) = frames(&copy);
            assert_eq!(count, expected, "{speed}x");
            assert!(
                (length - f64::from(expected) * 1.001 / 30.0).abs() < 0.001,
                "{length}"
            );
            for index in 0..expected {
                let time = Duration::from_secs_f64((f64::from(index) + 0.5) * 1.001 / 30.0);
                let level = |video: &Path, time| {
                    let image = frame::exact(video, time).unwrap().into_rgb8();
                    i32::from(image.get_pixel(320, 60).0[0])
                };
                let original =
                    Duration::from_secs_f64((f64::from(index * speed) + 0.5) * 1.001 / 30.0);
                let (got, wanted) = (level(&copy, time), level(&whole, original));
                assert!(
                    (got - wanted).abs() < STEP / 2,
                    "{speed}x, {index}: {got}, not {wanted}"
                );
            }
        }
    }

    #[test]
    fn a_faster_video_shows_the_telemetry_of_its_moments() {
        let folder = tempfile::tempdir().unwrap();
        let copy = make_faster(&video(&folder, &[]), 4, true, &CancellationToken::new()).unwrap();
        assert_eq!(frames(&copy).0, 15);
        let image = frame::exact(&copy, Duration::from_millis(480)).unwrap();
        let image = image.into_rgb8();
        let digits = (290..350).flat_map(|x| (285..320).map(move |y| (x, y)));
        let white = digits.filter(|(x, y)| image.get_pixel(*x, *y).0.iter().all(|v| *v > 240));
        assert!(white.count() > 200);
    }

    #[test]
    fn finds_the_frame_for_each_time() {
        let format = |rate: (i32, i32)| Format {
            width: 640,
            height: 360,
            rate: gst::Fraction::new(rate.0, rate.1),
            length: Duration::from_secs(60),
            is_deep: false,
            colorimetry: None,
            orientation: Orientation::NoTransforms,
            has_sound: false,
        };
        // Also far into a video, as rounding must not add up.
        for (rate, every) in [
            ((30000, 1001), 8),
            ((60000, 1001), 8),
            ((120_000, 1001), 16),
        ] {
            let plan = Plan::new(format(rate), 8);
            for slot in [0, 1, 5, 100_000] {
                let time = |index| frame_start(index, plan.format.rate);
                assert_eq!(plan.slot(time(slot * every)), Some(slot));
                assert_eq!(plan.slot(time(slot * every + every - 1)), Some(slot));
            }
        }
        assert_eq!(
            Plan::new(format((120, 1)), 1).rate,
            gst::Fraction::new(120, 1)
        );
        assert_eq!(
            Plan::new(format((120, 1)), 4).rate,
            gst::Fraction::new(60, 1)
        );
    }

    /// Leaves the videos beside each other in the folder `PICHA_TEST_OUTPUT`, to watch them.
    #[tokio::test]
    #[ignore = "needs an encoder, and the path of a GoPro video with GPS in `PICHA_TEST_VIDEO`"]
    async fn makes_faster_copies_of_a_real_video() {
        let video = PathBuf::from(std::env::var_os("PICHA_TEST_VIDEO").unwrap());
        let folder = PathBuf::from(std::env::var_os("PICHA_TEST_OUTPUT").unwrap());
        let (exiftool, task) = Exiftool::new();
        tokio::spawn(task);
        let format = frame::format(&video).unwrap();
        for (name, speed, telemetry) in [
            ("8x.mp4", 8, None),
            ("8x-telemetry.mp4", 8, Some(Colours::default())),
        ] {
            let copy = folder.join(name);
            let started = std::time::Instant::now();
            let new = NewVideo {
                video: video.clone(),
                copy: copy.clone(),
                replace: true,
                speed,
                telemetry,
            };
            save(&exiftool, new, |_| (), CancellationToken::new())
                .await
                .unwrap();
            let (count, length) = frames(&copy);
            println!(
                "{name}: {count} frames, {length} s, made in {:?}",
                started.elapsed()
            );
            let expected = format.length.as_secs_f64() / f64::from(speed);
            assert!((length - expected).abs() < 0.05, "{length}, not {expected}");
            let found = metadata::read(&exiftool, &copy).await.unwrap();
            assert!(
                found.position.is_some() && found.camera.is_some(),
                "{found:?}"
            );
        }
    }

    #[test]
    fn stops_when_it_is_cancelled() {
        let folder = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result = make_copy(&video(&folder, &[]), &cancel);
        assert!(matches!(result, Err(MakeError::Cancelled)));
    }

    #[tokio::test]
    async fn never_replaces_the_video_or_leaves_anything_unfinished() {
        let folder = tempfile::tempdir().unwrap();
        let video = video(&folder, &[]);
        let (exiftool, task) = Exiftool::new();
        tokio::spawn(task);
        let save = async |copy: &Path, replace| {
            let new = NewVideo {
                video: video.clone(),
                copy: copy.to_owned(),
                replace,
                speed: 1,
                telemetry: Some(Colours::default()),
            };
            save(&exiftool, new, |_| (), CancellationToken::new())
                .await
                .unwrap_err()
        };
        assert!(matches!(save(&video, true).await, MakeError::SameFile));
        let taken = folder.path().join("taken.mp4");
        fs::write(&taken, "something else").unwrap();
        assert!(matches!(save(&taken, false).await, MakeError::Exists(_)));
        // It has no telemetry, or this computer has no encoder.
        save(&taken, true).await;
        assert_eq!(fs::read_to_string(&taken).unwrap(), "something else");
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 2);
    }

    #[test]
    fn changes_at_most_thirty_times_a_second() {
        let rate = |numerator, denominator| {
            let rate = limit_rate(gst::Fraction::new(numerator, denominator), MAX_CHANGES);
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

    #[tokio::test]
    async fn describes_the_copy_like_the_video() {
        let video = Metadata {
            taken: Some(jiff::civil::date(2026, 11, 15).at(20, 35, 59, 0)),
            offset: Some(jiff::tz::Offset::constant(-4)),
            ..Metadata::default()
        };
        let location = Location {
            position: metadata::Position {
                latitude: 13.0969,
                longitude: -59.6145,
            },
            elevation: Some(12.34),
        };
        let expected = [
            "-Keys:CreationDate=2026:11:15 20:35:59-04:00",
            "-QuickTime:CreateDate#=2026:11:16 00:35:59",
            "-Keys:GPSCoordinates#=13.0969000 -59.6145000 12.3",
        ];
        let tags = tags(&video, Some(location));
        assert_eq!(tags, expected);

        // `exiftool` only warns about what it doesn't understand.
        let folder = tempfile::tempdir().unwrap();
        let copy = self::video(&folder, &[]);
        let (exiftool, task) = Exiftool::new();
        tokio::spawn(task);
        let answer = exiftool.run(&tags, &[&copy]).await.unwrap();
        assert!(answer.is_ok && answer.messages.is_empty(), "{answer:?}");
        let found = metadata::read(&exiftool, &copy).await.unwrap();
        assert_eq!((found.taken, found.offset), (video.taken, video.offset));
        assert_eq!(found.position, Some(location.position));
    }
}
