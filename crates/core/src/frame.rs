//! Reading single frames of videos with `GStreamer`.

use std::{
    path::{self, Path, PathBuf},
    time::Duration,
};

use gst::prelude::*;
use image::{DynamicImage, ImageBuffer, Rgb, RgbImage, metadata::Orientation};
use reqwest::Url;

/// How long opening a video or finding a frame can take before something must be wrong.
const TIMEOUT: gst::ClockTime = gst::ClockTime::from_seconds(20);

/// Why a frame couldn't be read.
#[derive(Debug, thiserror::Error)]
#[error("could not read a frame of {}: {reason}", video.display())]
pub struct FrameError {
    video: PathBuf,
    reason: String,
}

/// Decodes the frame that is shown at `position` in full resolution, the right way up.
pub(crate) fn exact(video: &Path, position: Duration) -> Result<DynamicImage, FrameError> {
    // Picks the format that loses nothing: the first for 8 bits, and the second for more. By default, `videoconvert`
    // would also add a faint pattern to hide rounding.
    let convert = "videoconvert dither=none chroma-resampler=cubic \
                   ! video/x-raw,format={RGB,RGBA64_LE}";
    let reader = Reader::open(video, convert)?;
    let position =
        gst::ClockTime::try_from(position).map_err(|_| reader.error("the position is too far"))?;
    reader.frame(position)
}

/// Decodes a frame from the first second of a video, the right way up, with its longest side at most `side` pixels. The
/// very first is often black or blurred, so it isn't that one.
pub(crate) fn early(video: &Path, side: u32) -> Result<DynamicImage, FrameError> {
    // Keeps the proportions, and doesn't enlarge.
    let convert = format!(
        "videoconvertscale add-borders=false \
         ! video/x-raw,format=RGB,width=[1,{side}],height=[1,{side}],pixel-aspect-ratio=1/1"
    );
    let reader = Reader::open(video, &convert)?;
    let second = gst::ClockTime::SECOND;
    let length = reader.pipeline.query_duration::<gst::ClockTime>();
    reader.frame(length.map_or(second, |length| second.min(length / 2)))
}

/// What has to be known about a video to make another one like it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Format {
    /// In pixels, before the frames are turned the right way up.
    pub width: i32,
    pub height: i32,
    /// How many frames there are for each second.
    pub rate: gst::Fraction,
    pub length: Duration,
    /// Whether it has more than 8 bits for each colour.
    pub is_deep: bool,
    /// How its numbers stand for colours, in the words of `GStreamer`.
    pub colorimetry: Option<String>,
    pub orientation: Orientation,
    pub has_sound: bool,
}

/// Opens a video to find out its format.
pub(crate) fn format(video: &Path) -> Result<Format, FrameError> {
    let reader = Reader::open(video, "identity")?;
    let sample = reader
        .sink
        .try_pull_preroll(TIMEOUT)
        .ok_or_else(|| reader.error("it has no frames"))?;
    let read = || {
        let caps = sample.caps()?.structure(0)?;
        let name: String = caps.get("format").ok()?;
        Some(Format {
            width: caps.get("width").ok()?,
            height: caps.get("height").ok()?,
            rate: caps.get("framerate").ok()?,
            length: reader.pipeline.query_duration::<gst::ClockTime>()?.into(),
            is_deep: is_deep(&name),
            colorimetry: caps.get("colorimetry").ok(),
            orientation: orientation(&reader.sink),
            has_sound: reader.has_sound(),
        })
    };
    read().ok_or_else(|| reader.error("the frames have an unknown layout"))
}

/// Whether a layout of `GStreamer` has more than 8 bits for each colour, going by its name.
fn is_deep(layout: &str) -> bool {
    // In `NV12` and `I420`, which have 8, the number is how many bits a pixel takes or only a name.
    ["10", "P012", "P016", "12LE", "12BE", "16LE", "16BE", "Y212"]
        .iter()
        .any(|part| layout.contains(part))
}

/// A video that is open and paused.
struct Reader<'a> {
    video: &'a Path,
    pipeline: Running,
    sink: gst_app::AppSink,
}

impl<'a> Reader<'a> {
    /// `convert` is the part of the pipeline that turns decoded frames into ones that [`to_image`] knows.
    fn open(video: &'a Path, convert: &str) -> Result<Self, FrameError> {
        let error = |reason: String| FrameError {
            video: video.to_owned(),
            reason,
        };
        gst::init().map_err(|source| error(source.to_string()))?;
        let url = path::absolute(video)
            .ok()
            .and_then(|path| Url::from_file_path(path).ok())
            .ok_or_else(|| error("its path can't be used".to_owned()))?;
        let pipeline = gst::parse::launch(&format!(
            "uridecodebin name=source ! {convert} ! appsink name=sink sync=false"
        ))
        .map_err(|source| error(source.to_string()))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| error("no pipeline".to_owned()))?;
        let pipeline = Running(pipeline);
        let find = |name| {
            pipeline
                .by_name(name)
                .ok_or_else(|| error(format!("no {name}")))
        };
        find("source")?.set_property("uri", url.as_str());
        let sink = find("sink")?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| error("no sink".to_owned()))?;
        let reader = Self {
            video,
            pipeline,
            sink,
        };
        // Paused, it decodes one frame and waits. If this fails, waiting for it does too.
        let _ = reader.pipeline.set_state(gst::State::Paused);
        reader.wait()?;
        Ok(reader)
    }

    /// Decodes the frame that is shown at `position`.
    fn frame(&self, position: gst::ClockTime) -> Result<DynamicImage, FrameError> {
        self.pipeline
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE, position)
            .map_err(|source| self.error(source.to_string()))?;
        self.wait()?;
        let sample = self
            .sink
            .try_pull_preroll(TIMEOUT)
            .ok_or_else(|| self.error("there is no frame there"))?;
        let mut image =
            to_image(&sample).ok_or_else(|| self.error("the frame has an unknown layout"))?;
        image.apply_orientation(orientation(&self.sink));
        Ok(image)
    }

    fn has_sound(&self) -> bool {
        let source = self.pipeline.by_name("source");
        let pads = source.map_or_default(|source| source.src_pads());
        pads.iter()
            .filter_map(gst::prelude::PadExt::current_caps)
            .any(|caps| {
                caps.structure(0)
                    .is_some_and(|caps| caps.name().starts_with("audio/"))
            })
    }

    fn wait(&self) -> Result<(), FrameError> {
        let (result, ..) = self.pipeline.state(TIMEOUT);
        match result {
            Ok(gst::StateChangeSuccess::Async) => Err(self.error("it took too long")),
            Ok(_) => Ok(()),
            Err(_) => Err(self.error(self.pipeline.reason())),
        }
    }

    fn error(&self, reason: impl Into<String>) -> FrameError {
        FrameError {
            video: self.video.to_owned(),
            reason: reason.into(),
        }
    }
}

/// Stops when it is dropped. GStreamer complains about a pipeline that is freed while it runs.
pub(crate) struct Running(pub gst::Pipeline);

impl Running {
    /// The error that made it stop.
    pub fn reason(&self) -> String {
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

impl std::ops::Deref for Running {
    type Target = gst::Pipeline;

    fn deref(&self) -> &gst::Pipeline {
        &self.0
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
            let pixels = data.as_chunks::<8>().0.iter().flat_map(|pixel| {
                [0, 2, 4].map(|byte| u16::from_le_bytes([pixel[byte], pixel[byte + 1]]))
            });
            ImageBuffer::<Rgb<u16>, _>::from_raw(width, height, pixels.collect()).map(Into::into)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_how_many_bits_a_layout_has() {
        for layout in ["P010_10LE", "I420_10LE", "I422_12LE", "Y444_16LE", "Y210"] {
            assert!(is_deep(layout), "{layout}");
        }
        for layout in ["NV12", "I420", "YV12", "NV16", "Y42B", "NV12_4L4"] {
            assert!(!is_deep(layout), "{layout}");
        }
    }
}
