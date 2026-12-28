//! What a photo or video says about itself: the camera, the exposure, and when and where it was taken.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use jiff::{civil::DateTime, fmt::strtime::BrokenDownTime, tz::Offset};
use serde_json::Value;

use crate::{
    exiftool::{Exiftool, ExiftoolError},
    local_time::Recorded,
    preview::{self, PreviewError},
    special::{self, Special, Traits},
};

/// Why the metadata of a file can't be read.
#[derive(Debug, thiserror::Error)]
pub enum MetadataError {
    #[error(transparent)]
    Exiftool(#[from] ExiftoolError),
    #[error(transparent)]
    Program(#[from] PreviewError),
    #[error("`exiftool` could not read {}: {message}", path.display())]
    Read { path: PathBuf, message: String },
    #[error("could not understand the output of `exiftool`")]
    Parse(#[from] serde_json::Error),
}

/// What is known about a photo or video. Anything can be missing.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Metadata {
    /// The make and model.
    pub camera: Option<String>,
    pub lens: Option<String>,
    /// In seconds.
    pub exposure_time: Option<f64>,
    /// The aperture, such as 2.8.
    pub f_number: Option<f64>,
    pub iso: Option<f64>,
    /// What the camera's clock said.
    pub taken: Option<DateTime>,
    /// How far the camera's clock was from UTC, if it recorded that.
    pub offset: Option<Offset>,
    pub position: Option<Position>,
    /// How long a video is, in seconds.
    pub duration: Option<f64>,
    /// How many frames a video has for each second.
    pub frame_rate: Option<f64>,
    /// What is special about a video.
    pub specials: Vec<Special>,
}

/// A place on Earth, in degrees. South and west are negative.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    pub latitude: f64,
    pub longitude: f64,
}

impl Position {
    /// Some cameras that have GPS but didn't know where they were write zeros.
    pub(crate) fn is_known(self) -> bool {
        self.latitude != 0.0 || self.longitude != 0.0
    }
}

/// Where something was, with the height if that is known.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Location {
    pub position: Position,
    /// In metres above sea level.
    pub elevation: Option<f64>,
}

/// What to ask for. A `#` gives the bare number, rather than text for people to read.
const TAGS: [&str; 21] = [
    "-Make",
    "-Model",
    "-LensModel",
    "-LensID",
    "-ExposureTime#",
    "-FNumber#",
    "-ISO#",
    "-DateTimeOriginal",
    "-OffsetTimeOriginal",
    "-CreationDate",
    "-CreateDate",
    "-GPSLatitude#",
    "-GPSLongitude#",
    "-Duration#",
    "-VideoFrameRate#",
    "-MIMEType",
    "-Rate",
    "-MetaFormat",
    // Without this, `exiftool` keeps quiet about tags that it has no name for, such as the next one.
    "-u",
    "-GoPro_MTYP",
    // In minutes.
    "-GoPro:TimeZone#",
];

/// Reads the metadata of a file.
///
/// # Errors
///
/// Returns an error if `exiftool` isn't installed or can't read the file.
pub async fn read(exiftool: &Exiftool, file: &Path) -> Result<Metadata, MetadataError> {
    let mut options = vec!["-json"];
    options.extend(TAGS);
    let answer = exiftool.run(&options, &[file]).await?;
    if !answer.is_ok {
        return Err(MetadataError::Read {
            path: file.to_owned(),
            message: answer.messages,
        });
    }
    parse(&answer.output)
}

/// Finds out which of these files say where they were taken, in one go. Any that can't be opened are left out.
pub(crate) fn have_position(files: &[&Path]) -> Result<HashMap<String, bool>, MetadataError> {
    let files = read_together(files, &["-GPSLatitude#", "-GPSLongitude#"])?;
    Ok(files
        .iter()
        .filter_map(|tags| Some((tags.text("SourceFile")?, tags.position().is_some())))
        .collect())
}

/// Finds out what these files record about when they were taken, in one go. Any that can't be opened are left out.
pub(crate) fn times(files: &[&Path]) -> Result<HashMap<String, Recorded>, MetadataError> {
    let tags = [
        "-DateTimeOriginal",
        "-OffsetTimeOriginal",
        "-CreationDate",
        "-CreateDate",
        "-GoPro:TimeZone#",
        "-GPSLatitude#",
        "-GPSLongitude#",
    ];
    let files = read_together(files, &tags)?;
    Ok(files
        .iter()
        .filter_map(|tags| Some((tags.text("SourceFile")?, Recorded::new(&tags.metadata()))))
        .collect())
}

/// Finds out what is special about these videos, in one go. Any that can't be opened are left out.
pub(crate) fn specials(videos: &[&Path]) -> Result<HashMap<String, Vec<Special>>, MetadataError> {
    let tags = [
        "-u",
        "-MIMEType",
        "-VideoFrameRate#",
        "-Rate",
        "-GoPro_MTYP",
        "-MetaFormat",
    ];
    let files = read_together(videos, &tags)?;
    Ok(files
        .iter()
        .filter_map(|tags| Some((tags.text("SourceFile")?, tags.specials())))
        .collect())
}

/// Reads these tags of several files with an `exiftool` of its own. Any that can't be opened are left out.
fn read_together(files: &[&Path], tags: &[&str]) -> Result<Vec<Tags>, MetadataError> {
    let Some(first) = files.first() else {
        return Ok(Vec::new());
    };
    let program = "exiftool";
    let output = Command::new(program)
        .arg("-json")
        .args(tags)
        .arg("--")
        .args(files)
        .stdin(Stdio::null())
        .output()
        .map_err(|source| PreviewError::Run { program, source })?;
    // It also reports failure if it could read all but one, so what counts is whether it printed anything.
    if output.stdout.is_empty() {
        return Err(preview::program_error(program, first, &output).into());
    }
    Ok(serde_json::from_slice(&output.stdout)?)
}

/// One thing a file says about itself, in words for people to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    /// The part of the file it is in, such as `ExifIFD`.
    pub group: String,
    pub name: String,
    pub value: String,
}

/// Reads everything a file says about itself, in the order of the file.
///
/// # Errors
///
/// Returns an error if `exiftool` isn't installed or can't read the file.
pub async fn read_all(exiftool: &Exiftool, file: &Path) -> Result<Vec<Tag>, MetadataError> {
    // On each line, the group, the name and the value, with tabs between them.
    let answer = exiftool.run(&["-a", "-G1", "-t"], &[file]).await?;
    if !answer.is_ok {
        return Err(MetadataError::Read {
            path: file.to_owned(),
            message: answer.messages,
        });
    }
    let output = String::from_utf8_lossy(&answer.output);
    Ok(output.lines().filter_map(parse_tag).collect())
}

fn parse_tag(line: &str) -> Option<Tag> {
    let mut parts = line.splitn(3, '\t').map(str::to_owned);
    Some(Tag {
        group: parts.next()?,
        name: parts.next()?,
        value: parts.next()?,
    })
}

fn parse(json: &[u8]) -> Result<Metadata, MetadataError> {
    // A list with an object for each file.
    let files: Vec<Tags> = serde_json::from_slice(json)?;
    Ok(files.first().map(Tags::metadata).unwrap_or_default())
}

/// The tags of one file. A value that looks like a number is given as one, even in a tag that holds text, so the types
/// are only settled here.
#[derive(serde::Deserialize)]
struct Tags(HashMap<String, Value>);

impl Tags {
    fn text(&self, tag: &str) -> Option<String> {
        let text = match self.0.get(tag)? {
            Value::String(text) => text.trim().to_owned(),
            Value::Number(number) => number.to_string(),
            _ => return None,
        };
        (!text.is_empty()).then_some(text)
    }

    fn number(&self, tag: &str) -> Option<f64> {
        let number: f64 = match self.0.get(tag)? {
            Value::Number(number) => number.as_f64()?,
            Value::String(text) => text.trim().parse().ok()?,
            _ => return None,
        };
        number.is_finite().then_some(number)
    }

    /// A number that means nothing when it is zero, as some cameras write for a lens they don't know.
    fn positive(&self, tag: &str) -> Option<f64> {
        self.number(tag).filter(|number| *number > 0.0)
    }

    fn metadata(&self) -> Metadata {
        let (taken, offset) = self.taken().unzip();
        Metadata {
            camera: camera(self.text("Make"), self.text("Model")),
            lens: self.text("LensModel").or_else(|| {
                self.text("LensID")
                    .filter(|lens| !lens.starts_with("Unknown"))
            }),
            exposure_time: self.positive("ExposureTime"),
            f_number: self.positive("FNumber"),
            iso: self.positive("ISO"),
            taken,
            offset: offset.flatten(),
            position: self.position(),
            duration: self.positive("Duration"),
            frame_rate: self.positive("VideoFrameRate"),
            specials: self.specials(),
        }
    }

    fn specials(&self) -> Vec<Special> {
        // A photo by a GoPro has some of these tags too.
        let is_video = |mime_type: String| mime_type.starts_with("video/");
        if !self.text("MIMEType").is_some_and(is_video) {
            return Vec::new();
        }
        special::identify(Traits {
            frame_rate: self.positive("VideoFrameRate"),
            rate: self.text("Rate").as_deref(),
            media_type: self.number("GoPro_MTYP"),
            data_format: self.text("MetaFormat").as_deref(),
        })
    }

    /// Photos have the first of these, videos by an iPhone or a GoPro the second, and other videos the last.
    fn taken(&self) -> Option<(DateTime, Option<Offset>)> {
        if let Some((taken, offset)) = self.time("DateTimeOriginal") {
            let recorded = || parse_offset(&self.text("OffsetTimeOriginal")?);
            return Some((taken, offset.or_else(recorded)));
        }
        // The last should be in UTC, but many cameras write their local time, so its offset counts as unknown.
        self.time("CreationDate")
            .map(|(taken, offset)| (taken, offset.or_else(|| self.gopro_offset())))
            .or_else(|| self.time("CreateDate"))
    }

    fn gopro_offset(&self) -> Option<Offset> {
        minutes_offset(&self.text("TimeZone")?)
    }

    /// Reads a time such as "2026:10:11 09:42:17", which can have an offset after it.
    fn time(&self, tag: &str) -> Option<(DateTime, Option<Offset>)> {
        let text = self.text(tag)?;
        let (time, offset) = text.split_at_checked("2026:10:11 09:42:17".len())?;
        // A camera whose clock was never set writes zeros, which isn't a date.
        let time = DateTime::strptime("%Y:%m:%d %H:%M:%S", time).ok()?;
        Some((time, parse_offset(offset)))
    }

    fn position(&self) -> Option<Position> {
        let position = Position {
            latitude: self.number("GPSLatitude")?,
            longitude: self.number("GPSLongitude")?,
        };
        position.is_known().then_some(position)
    }
}

/// Reads an offset such as "+03:00".
pub(crate) fn parse_offset(text: &str) -> Option<Offset> {
    match text.trim() {
        "Z" => Some(Offset::UTC),
        text => BrokenDownTime::parse("%:z", text).ok()?.offset(),
    }
}

/// Reads the time zone of a GoPro, in minutes.
pub(crate) fn minutes_offset(minutes: &str) -> Option<Offset> {
    let minutes: i32 = minutes.parse().ok()?;
    Offset::from_seconds(minutes.checked_mul(60)?).ok()
}

/// Joins the make and model, unless the model already starts with the make, as in "Canon" and "Canon EOS R6".
fn camera(make: Option<String>, model: Option<String>) -> Option<String> {
    let (Some(make), Some(model)) = (&make, &model) else {
        return model.or(make);
    };
    let first_word = |text: &str| text.split(' ').next().map(str::to_lowercase);
    if first_word(make) == first_word(model) {
        Some(model.clone())
    } else {
        Some(format!("{make} {model}"))
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use image::RgbImage;
    use jiff::civil::date;

    use super::*;

    fn parse_one(tags: &str) -> Metadata {
        parse(format!("[{{{tags}}}]").as_bytes()).unwrap()
    }

    fn exiftool() -> Exiftool {
        let (exiftool, task) = Exiftool::new();
        tokio::spawn(task);
        exiftool
    }

    #[tokio::test]
    async fn reads_a_photo() {
        let exiftool = exiftool();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("a.jpg");
        RgbImage::new(6, 4).save(&file).unwrap();
        assert_eq!(read(&exiftool, &file).await.unwrap(), Metadata::default());

        let written = Command::new("exiftool")
            .args(["-q", "-overwrite_original"])
            .args(["-Make=Canon", "-Model=Canon EOS R6"])
            .args(["-LensModel=RF24-105mm F4 L IS USM", "-ExposureTime=0.002"])
            .args(["-FNumber=8", "-ISO=200"])
            .args(["-DateTimeOriginal=2026:10:11 09:42:17"])
            .args(["-OffsetTimeOriginal=+03:00"])
            .args(["-GPSLatitude=1.25", "-GPSLatitudeRef=S"])
            .args(["-GPSLongitude=36.75", "-GPSLongitudeRef=E"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(written.success());
        let expected = Metadata {
            camera: Some("Canon EOS R6".to_owned()),
            lens: Some("RF24-105mm F4 L IS USM".to_owned()),
            exposure_time: Some(0.002),
            f_number: Some(8.0),
            iso: Some(200.0),
            taken: Some(date(2026, 10, 11).at(9, 42, 17, 0)),
            offset: Some(Offset::from_seconds(3 * 3600).unwrap()),
            position: Some(Position {
                latitude: -1.25,
                longitude: 36.75,
            }),
            duration: None,
            frame_rate: None,
            specials: Vec::new(),
        };
        assert_eq!(read(&exiftool, &file).await.unwrap(), expected);
    }

    #[tokio::test]
    async fn a_missing_file_is_an_error() {
        let missing = Path::new("/nowhere/a.jpg");
        assert!(read(&exiftool(), missing).await.is_err());
    }

    #[tokio::test]
    async fn reads_every_tag_in_its_group() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("a.jpg");
        RgbImage::new(6, 4).save(&file).unwrap();
        let written = Command::new("exiftool")
            .args(["-q", "-overwrite_original", "-Artist=A\tB & <C>"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(written.success());

        let exiftool = exiftool();
        let tags = read_all(&exiftool, &file).await.unwrap();
        let artist = tags.iter().find(|tag| tag.name == "Artist").unwrap();
        assert_eq!(artist.group, "IFD0");
        assert!(artist.value.ends_with("B & <C>"), "{artist:?}");
        assert!(tags.iter().any(|tag| tag.name == "Image Width"));
        read_all(&exiftool, Path::new("/nowhere/a.jpg"))
            .await
            .unwrap_err();
    }

    #[test]
    fn takes_text_that_looks_like_a_number() {
        let metadata = parse_one(r#""Model": 5000, "ISO": "200""#);
        assert_eq!(metadata.camera.as_deref(), Some("5000"));
        assert_eq!(metadata.iso, Some(200.0));
    }

    #[test]
    fn reads_the_time_of_a_video() {
        let phone = parse_one(
            r#""CreationDate": "2026:10:11 09:42:17-08:00", "CreateDate": "2026:10:11 17:42:17""#,
        );
        assert_eq!(phone.taken, Some(date(2026, 10, 11).at(9, 42, 17, 0)));
        assert_eq!(phone.offset, Offset::from_seconds(-8 * 3600).ok());

        let gopro = parse_one(r#""CreationDate": "2026:10:11 09:42:17", "TimeZone": 180"#);
        assert_eq!(gopro.taken, phone.taken);
        assert_eq!(gopro.offset, Offset::from_seconds(3 * 3600).ok());

        let camera = parse_one(r#""CreateDate": "2026:10:11 09:42:17""#);
        assert_eq!(camera.taken, phone.taken);
        assert_eq!(camera.offset, None);
    }

    #[test]
    fn leaves_out_what_the_camera_did_not_know() {
        let metadata = parse_one(
            r#""DateTimeOriginal": "0000:00:00 00:00:00", "GPSLatitude": 0, "GPSLongitude": 0, "FNumber": 0,
               "ExposureTime": "undef", "LensID": "Unknown (61182)", "Make": " ""#,
        );
        assert_eq!(metadata, Metadata::default());
    }

    #[test]
    fn names_the_make_once() {
        let name = |make: &str, model: &str| camera(Some(make.to_owned()), Some(model.to_owned()));
        assert_eq!(name("Canon", "Canon EOS R6").unwrap(), "Canon EOS R6");
        assert_eq!(name("NIKON CORPORATION", "NIKON Z 6").unwrap(), "NIKON Z 6");
        assert_eq!(name("GoPro", "HERO13 Black").unwrap(), "GoPro HERO13 Black");
        assert_eq!(camera(None, None), None);
    }
}
