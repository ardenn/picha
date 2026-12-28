//! Opening any photo or video as an image, to make a thumbnail of.
//!
//! What the `image` crate can't read is left to other programs: `exiftool` for raw photos, and GNOME's
//! `glycin-thumbnailer` for HEIC. Videos are left to `GStreamer`, or else `ffmpeg`. Any of these may not be installed,
//! or may lack the codec for a file.

use std::{
    ffi::{OsStr, OsString},
    io::{self, BufRead, Cursor, Seek},
    path::{self, Path, PathBuf},
    process::{Command, Output, Stdio},
};

use image::{DynamicImage, ImageDecoder, ImageError, ImageReader, metadata::Orientation};
use reqwest::Url;

use crate::{
    frame::{self, FrameError},
    media::MediaKind,
};

/// Why a file can't be shown as an image.
#[derive(Debug, thiserror::Error)]
pub enum PreviewError {
    #[error("could not open {}", path.display())]
    Open { path: PathBuf, source: io::Error },
    /// The file is damaged, or of a type that isn't supported.
    #[error("could not read {} as an image", path.display())]
    Decode { path: PathBuf, source: ImageError },
    #[error("could not run `{program}`, which may not be installed")]
    Run {
        program: &'static str,
        source: io::Error,
    },
    #[error("`{program}` could not read {}: {message}", path.display())]
    Program {
        program: &'static str,
        path: PathBuf,
        message: String,
    },
    #[error(transparent)]
    Frame(#[from] FrameError),
    #[error("{} has no preview", .0.display())]
    Missing(PathBuf),
}

/// An image, and how to turn it to get it the right way up.
pub(crate) struct Preview {
    pub image: DynamicImage,
    pub orientation: Orientation,
}

/// Opens `file` as an image, going by its extension. The image can be smaller than the original, but its longest side
/// is at least `min_side` pixels if the original's is.
///
/// For a raw photo, that depends on the preview the camera put in it.
pub(crate) fn open(file: &Path, min_side: u32) -> Result<Preview, PreviewError> {
    match MediaKind::from_path(file) {
        Some(MediaKind::Raw) => open_raw(file, min_side),
        Some(MediaKind::Video) => open_video(file, min_side),
        Some(MediaKind::Photo | MediaKind::Sidecar) | None => match open_photo(file) {
            Err(PreviewError::Decode {
                source: ImageError::Unsupported(_),
                ..
            }) => open_with_glycin(file, min_side),
            result => result,
        },
    }
}

fn open_photo(file: &Path) -> Result<Preview, PreviewError> {
    let reader = ImageReader::open(file).map_err(|source| PreviewError::Open {
        path: file.to_owned(),
        source,
    })?;
    decode(reader, file)
}

/// Decodes an image that is, or comes from, `file`.
fn decode(reader: ImageReader<impl BufRead + Seek>, file: &Path) -> Result<Preview, PreviewError> {
    let decode_error = |source| PreviewError::Decode {
        path: file.to_owned(),
        source,
    };
    let mut decoder = reader
        // Goes by the contents, as files sometimes have the wrong extension.
        .with_guessed_format()
        .map_err(|source| PreviewError::Open {
            path: file.to_owned(),
            source,
        })?
        .into_decoder()
        .map_err(decode_error)?;
    // Cameras store photos the way the sensor was held, with a note of how to turn them.
    let orientation = decoder.orientation().map_err(decode_error)?;
    let image = DynamicImage::from_decoder(decoder).map_err(decode_error)?;
    Ok(Preview { image, orientation })
}

/// Opens the JPEG that cameras put in a raw photo for their own screen. Developing the photo itself would take far
/// longer.
fn open_raw(file: &Path, min_side: u32) -> Result<Preview, PreviewError> {
    let mut largest: Option<Preview> = None;
    let side = |preview: &Preview| preview.image.width().max(preview.image.height());
    // Most have the first. If there is a second, it is often larger than needed.
    for tag in ["-PreviewImage", "-JpgFromRaw"] {
        let jpeg = exiftool(&["-b", tag], file)?;
        if jpeg.is_empty() {
            continue;
        }
        let mut preview = decode(ImageReader::new(Cursor::new(jpeg)), file)?;
        // Some previews have their own note of how to turn them. For the others, the photo's applies.
        if preview.orientation == Orientation::NoTransforms {
            preview.orientation = raw_orientation(file)?;
        }
        if side(&preview) >= min_side {
            return Ok(preview);
        }
        if largest
            .as_ref()
            .is_none_or(|other| side(&preview) > side(other))
        {
            largest = Some(preview);
        }
    }
    largest.ok_or_else(|| PreviewError::Missing(file.to_owned()))
}

fn raw_orientation(file: &Path) -> Result<Orientation, PreviewError> {
    // As a bare number, from 1 to 8.
    let number = exiftool(&["-n", "-s3", "-Orientation"], file)?;
    let number = str::from_utf8(&number)
        .ok()
        .and_then(|text| text.trim().parse().ok());
    Ok(number
        .and_then(Orientation::from_exif)
        .unwrap_or(Orientation::NoTransforms))
}

/// Runs `exiftool` on `file`, and returns what it prints.
fn exiftool(options: &[&str], file: &Path) -> Result<Vec<u8>, PreviewError> {
    let mut command = Command::new("exiftool");
    // Nothing after `--` is taken for an option.
    command.args(options).arg("--").arg(file);
    Ok(run("exiftool", &mut command, file)?.stdout)
}

/// Opens a frame from near the start of a video.
fn open_video(file: &Path, min_side: u32) -> Result<Preview, PreviewError> {
    match frame::early(file, min_side) {
        Ok(image) => Ok(Preview {
            image,
            // It is already turned the right way up.
            orientation: Orientation::NoTransforms,
        }),
        // `ffmpeg` can have a codec that GStreamer lacks. If it fails too, the first error says more, as the player
        // also uses GStreamer.
        Err(error) => open_with_ffmpeg(file, min_side).map_err(|_| error.into()),
    }
}

/// Opens a frame from one second into a video, as the very first is often black or blurred.
fn open_with_ffmpeg(file: &Path, min_side: u32) -> Result<Preview, PreviewError> {
    let mut frame = video_frame(file, "1", min_side)?;
    if frame.is_empty() {
        // It is shorter than that.
        frame = video_frame(file, "0", min_side)?;
    }
    if frame.is_empty() {
        return Err(PreviewError::Missing(file.to_owned()));
    }
    // It is already turned the right way up.
    decode(ImageReader::new(Cursor::new(frame)), file)
}

/// Returns a frame as a PNG, or nothing if the video ends before `seconds`.
fn video_frame(file: &Path, seconds: &str, side: u32) -> Result<Vec<u8>, PreviewError> {
    // Otherwise a name with a colon could be read as an address.
    let mut input = OsString::from("file:");
    input.push(file);
    let scale =
        format!("scale=w='min(iw,{side})':h='min(ih,{side})':force_original_aspect_ratio=decrease");
    let mut command = Command::new("ffmpeg");
    command
        .args(["-v", "error", "-ss", seconds, "-i"])
        .arg(input)
        .args(["-frames:v", "1", "-vf", &scale])
        .args(["-f", "image2pipe", "-c:v", "png", "-"]);
    Ok(run("ffmpeg", &mut command, file)?.stdout)
}

fn open_with_glycin(file: &Path, side: u32) -> Result<Preview, PreviewError> {
    let open_error = |source| PreviewError::Open {
        path: file.to_owned(),
        source,
    };
    let url = Url::from_file_path(path::absolute(file).map_err(open_error)?)
        .map_err(|()| PreviewError::Missing(file.to_owned()))?;
    let folder = tempfile::tempdir().map_err(open_error)?;
    let preview = folder.path().join("preview.png");
    let mut command = Command::new("glycin-thumbnailer");
    command
        .args(["--input", url.as_str(), "--size", &side.to_string()])
        .args([OsStr::new("--output"), preview.as_os_str()]);
    let output = run("glycin-thumbnailer", &mut command, file)?;
    // It reports success even if it couldn't read the file, such as when the codec isn't installed.
    if !preview.exists() {
        return Err(program_error("glycin-thumbnailer", file, &output));
    }
    // It is already turned the right way up.
    open_photo(&preview)
}

/// Runs a program that reads `file`, and returns what it prints.
fn run(program: &'static str, command: &mut Command, file: &Path) -> Result<Output, PreviewError> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .map_err(|source| PreviewError::Run { program, source })?;
    if output.status.success() {
        Ok(output)
    } else {
        Err(program_error(program, file, &output))
    }
}

pub(crate) fn program_error(program: &'static str, file: &Path, output: &Output) -> PreviewError {
    PreviewError::Program {
        program,
        path: file.to_owned(),
        message: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use image::{Rgb, RgbImage, codecs::jpeg::JpegEncoder};

    use super::*;

    /// A Sony raw photo with nothing in it but a red preview, and a note to turn it a quarter clockwise.
    fn raw_with_preview() -> Vec<u8> {
        let mut jpeg = Vec::new();
        RgbImage::from_pixel(60, 40, Rgb([255, 0, 0]))
            .write_with_encoder(JpegEncoder::new(&mut jpeg))
            .unwrap();
        // The header, a count, three tags of 12 bytes, and the end of the list.
        let start: u32 = 8 + 2 + 3 * 12 + 4;
        let length = u32::try_from(jpeg.len()).unwrap();
        // Big-endian, with the list of tags at byte 8.
        let mut raw = vec![b'M', b'M', 0, 42, 0, 0, 0, 8, 0, 3];
        // Orientation, a single short.
        raw.extend([0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0]);
        // Where the preview starts and how long it is, each a single long.
        for (tag, value) in [(0x01, start), (0x02, length)] {
            raw.extend([0x02, tag, 0, 4, 0, 0, 0, 1]);
            raw.extend(value.to_be_bytes());
        }
        raw.extend([0; 4]);
        raw.extend(jpeg);
        raw
    }

    #[test]
    fn opens_the_preview_in_a_raw_photo() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("a.arw");
        fs::write(&file, raw_with_preview()).unwrap();
        let preview = open(&file, 512).unwrap();
        assert_eq!((preview.image.width(), preview.image.height()), (60, 40));
        assert_eq!(preview.orientation, Orientation::Rotate90);
    }

    #[test]
    fn opens_a_frame_of_a_video() {
        let folder = tempfile::tempdir().unwrap();
        // One has a frame at one second, and the other has already ended.
        for seconds in ["2", "0.5"] {
            let file = folder.path().join(format!("a:{seconds}.mp4"));
            let source = format!("color=red:size=1280x720:duration={seconds}");
            let made = Command::new("ffmpeg")
                .args(["-v", "error", "-f", "lavfi", "-i", &source, "-c:v", "mpeg4"])
                .arg(format!("file:{}", file.display()))
                .status()
                .unwrap();
            assert!(made.success());
            for open in [open, open_with_ffmpeg] {
                let image = open(&file, 512).unwrap().image;
                assert_eq!((image.width(), image.height()), (512, 288));
                let image = open(&file, 2000).unwrap().image;
                assert_eq!((image.width(), image.height()), (1280, 720));
            }
        }
    }

    #[test]
    fn a_damaged_file_is_an_error() {
        let folder = tempfile::tempdir().unwrap();
        for name in ["a.jpg", "a.arw", "a.mp4", "a.heic"] {
            let file = folder.path().join(name);
            fs::write(&file, "neither a photo nor a video").unwrap();
            assert!(open(&file, 512).is_err(), "{name}");
        }
    }
}
