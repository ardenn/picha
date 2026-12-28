//! Working out which tags to change, without touching any file.

use std::collections::BTreeMap;

use jiff::{SignedDuration, civil::DateTime, tz::Offset};

use crate::{
    media::MediaKind,
    metadata::{Location, Position, minutes_offset},
};

/// Tags by their name, with the group they are in, such as `ExifIFD:CreateDate`.
pub(super) type Tags = BTreeMap<String, String>;

/// A correction to when or where a photo or video was taken.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    /// Moves the time, for a camera whose clock was wrong. In whole seconds.
    ShiftTime(SignedDuration),
    /// Records how far the camera's clock was from UTC. What the clock said stays the same.
    SetTimeZone(Offset),
    /// Records where it was taken, replacing any location it has, and moves its time as [`ShiftTime`](Self::ShiftTime)
    /// does.
    SetLocation {
        location: Location,
        shift: SignedDuration,
        /// Also records this time zone, as [`SetTimeZone`](Self::SetTimeZone) does.
        zone: Option<Offset>,
    },
    /// Records where and when a video was filmed, whatever it says itself. Nothing changes in a photo.
    SetFilmed {
        location: Location,
        /// The local time, and how far that is from UTC.
        time: DateTime,
        offset: Offset,
    },
}

impl Change {
    /// How far it moves the time.
    pub(super) fn shift(self) -> SignedDuration {
        match self {
            Self::ShiftTime(shift) | Self::SetLocation { shift, .. } => shift,
            Self::SetTimeZone(_) | Self::SetFilmed { .. } => SignedDuration::ZERO,
        }
    }
}

/// One tag to write. `None` means that the file doesn't have it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagChange {
    pub tag: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

/// When a file says it was taken.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Taken {
    /// What the camera's clock said.
    pub time: Option<DateTime>,
    pub offset: Option<Offset>,
}

/// What to ask `exiftool` for. Everything [`plan`], [`taken`] and [`location`] look at.
pub(super) const TAGS: [&str; 25] = [
    "-Model",
    "-DateTimeOriginal",
    "-CreateDate",
    "-ModifyDate",
    "-DateCreated",
    "-CreationDate",
    "-GoPro:TimeZone",
    "-TrackCreateDate",
    "-TrackModifyDate",
    "-MediaCreateDate",
    "-MediaModifyDate",
    "-OffsetTimeOriginal",
    "-OffsetTimeDigitized",
    "-OffsetTime",
    "-GPS:GPSLatitude",
    "-GPS:GPSLatitudeRef",
    "-GPS:GPSLongitude",
    "-GPS:GPSLongitudeRef",
    "-GPS:GPSAltitude",
    "-GPS:GPSAltitudeRef",
    "-GPSCoordinates",
    "-XMP-exif:GPSLatitude",
    "-XMP-exif:GPSLongitude",
    "-XMP-exif:GPSAltitude",
    "-XMP-exif:GPSAltitudeRef",
];

const LATITUDE: &str = "GPS:GPSLatitude";
/// Which side of the equator it is, as the latitude itself is never negative.
const LATITUDE_SIDE: &str = "GPS:GPSLatitudeRef";
const LONGITUDE: &str = "GPS:GPSLongitude";
const LONGITUDE_SIDE: &str = "GPS:GPSLongitudeRef";
const ALTITUDE: &str = "GPS:GPSAltitude";
/// 0 above sea level, and 1 below.
const ALTITUDE_SIDE: &str = "GPS:GPSAltitudeRef";

/// Some programs write the location a second time, as XMP. There, south and west are negative.
const XMP_LATITUDE: &str = "XMP-exif:GPSLatitude";
const XMP_LONGITUDE: &str = "XMP-exif:GPSLongitude";
const XMP_ALTITUDE: &str = "XMP-exif:GPSAltitude";
const XMP_ALTITUDE_SIDE: &str = "XMP-exif:GPSAltitudeRef";

pub(super) const PHOTO_TIME: &str = "ExifIFD:DateTimeOriginal";
/// Apple's tag for when a video was taken, which can hold an offset. Immich prefers it to the ones every video has.
pub(crate) const VIDEO_TIME: &str = "Keys:CreationDate";
/// Apple's tag for where a video was taken: the latitude, the longitude and sometimes the height, with spaces between
/// them. Immich prefers it to the telemetry of a `GoPro`, which it also reads.
pub(crate) const VIDEO_LOCATION: &str = "Keys:GPSCoordinates";
/// The same, as many cameras write it. A `GoPro` only does if it knew where it was at the start.
const CAMERA_LOCATION: &str = "UserData:GPSCoordinates";
/// In the telemetry of a `GoPro`, so it can't be changed. Programs that find it use it, unless there is a [`VIDEO_TIME`].
const GOPRO_TIME: &str = "GoPro:CreationDate";
/// How far [`GOPRO_TIME`] is from UTC, in minutes.
const GOPRO_ZONE: &str = "GoPro:TimeZone";
pub(crate) const QUICKTIME_TIME: &str = "QuickTime:CreateDate";
/// The times in a photo, and where the offset of each goes.
const OFFSETS: [(&str, &str); 3] = [
    (PHOTO_TIME, "ExifIFD:OffsetTimeOriginal"),
    ("ExifIFD:CreateDate", "ExifIFD:OffsetTimeDigitized"),
    ("IFD0:ModifyDate", "ExifIFD:OffsetTime"),
];

/// Returns the tags to change in a file that has `tags`. There are none for its time if it doesn't say when it was taken.
pub(super) fn plan(kind: MediaKind, tags: &Tags, change: Change) -> Vec<TagChange> {
    let mut new = Tags::new();
    let mut removed = Vec::new();
    match change {
        Change::ShiftTime(shift) => new = shifted_times(tags, shift),
        Change::SetLocation {
            location,
            shift,
            zone,
        } => {
            if !shift.is_zero() {
                new = shifted_times(tags, shift);
            }
            if let Some(offset) = zone {
                let shifted = with(tags, &new);
                new.extend(if kind == MediaKind::Video {
                    video_zone_tags(&shifted, offset)
                } else {
                    zone_tags(&shifted, offset)
                });
            }
            if kind == MediaKind::Video {
                new.insert(VIDEO_LOCATION.to_owned(), video_location(location));
            } else {
                new.extend(location_tags(location));
            }
            if tags.contains_key(XMP_LATITUDE) || tags.contains_key(XMP_LONGITUDE) {
                new.extend(xmp_location_tags(location));
            }
            // The height of the old place.
            if location.elevation.is_none() {
                removed = vec![ALTITUDE, ALTITUDE_SIDE, XMP_ALTITUDE, XMP_ALTITUDE_SIDE];
            }
        }
        Change::SetFilmed {
            location,
            time,
            offset,
        } => {
            if kind == MediaKind::Video {
                let time = write_time(time) + &write_offset(offset);
                new.insert(VIDEO_TIME.to_owned(), time);
                new.insert(VIDEO_LOCATION.to_owned(), video_location(location));
            }
        }
        Change::SetTimeZone(offset) if kind == MediaKind::Video => {
            new = video_zone_tags(tags, offset);
        }
        Change::SetTimeZone(offset) => new = zone_tags(tags, offset),
    }
    let removed = removed
        .into_iter()
        .filter_map(|tag| tags.get_key_value(tag))
        .map(|(tag, value)| TagChange {
            tag: tag.clone(),
            old: Some(value.clone()),
            new: None,
        });
    new.into_iter()
        .filter(|(tag, value)| !is_same_value(tag, tags.get(tag), Some(value)))
        .map(|(tag, value)| TagChange {
            old: tags.get(&tag).cloned(),
            new: Some(value),
            tag,
        })
        .chain(removed)
        .collect()
}

/// The tags with these new values.
fn with(tags: &Tags, new: &Tags) -> Tags {
    let mut tags = tags.clone();
    tags.extend(new.clone());
    tags
}

/// The time of a video with this time zone.
fn video_zone_tags(tags: &Tags, offset: Offset) -> Tags {
    let time = taken(MediaKind::Video, tags).time;
    let tag = |time| {
        let value = write_time(time) + &write_offset(offset);
        (VIDEO_TIME.to_owned(), value)
    };
    time.map(tag).into_iter().collect()
}

/// The time zone of a photo, for each of its times.
fn zone_tags(tags: &Tags, offset: Offset) -> Tags {
    let mut new = Tags::new();
    for (time, tag) in OFFSETS {
        if tags
            .get(time)
            .is_some_and(|time| split_time(time).is_some())
        {
            new.insert(tag.to_owned(), write_offset(offset));
        }
    }
    // These hold the offset themselves.
    for (tag, value) in tags.iter().filter(|(tag, _)| tag.starts_with("XMP-")) {
        if let Some((time, rest)) = split_time(value)
            && is_time(tag)
            && !rest.is_empty()
        {
            new.insert(tag.clone(), write_time(time) + &write_offset(offset));
        }
    }
    new
}

fn shifted_times(tags: &Tags, shift: SignedDuration) -> Tags {
    let mut new = Tags::new();
    for (tag, value) in tags.iter().filter(|(tag, _)| is_time(tag)) {
        if let Some(value) = shifted(value, shift) {
            new.insert(tag.clone(), value);
        }
    }
    if let (None, Some(time)) = (tags.get(VIDEO_TIME), tags.get(GOPRO_TIME))
        && let Some(time) = shifted(time, shift)
    {
        let zone = gopro_offset(tags).map_or_default(write_offset);
        new.insert(VIDEO_TIME.to_owned(), time + &zone);
    }
    new
}

fn location_tags(location: Location) -> Tags {
    let Position {
        latitude,
        longitude,
    } = location.position;
    let side = |value: f64, positive: &str, negative: &str| {
        if value < 0.0 { negative } else { positive }.to_owned()
    };
    // Seven decimals are about a centimetre.
    let mut tags = Tags::from([
        (LATITUDE.to_owned(), format!("{:.7}", latitude.abs())),
        (LATITUDE_SIDE.to_owned(), side(latitude, "N", "S")),
        (LONGITUDE.to_owned(), format!("{:.7}", longitude.abs())),
        (LONGITUDE_SIDE.to_owned(), side(longitude, "E", "W")),
    ]);
    if let Some(elevation) = location.elevation {
        tags.insert(ALTITUDE.to_owned(), format!("{:.1}", elevation.abs()));
        tags.insert(ALTITUDE_SIDE.to_owned(), side(elevation, "0", "1"));
    }
    tags
}

pub(crate) fn video_location(location: Location) -> String {
    let Position {
        latitude,
        longitude,
    } = location.position;
    match location.elevation {
        Some(elevation) => format!("{latitude:.7} {longitude:.7} {elevation:.1}"),
        None => format!("{latitude:.7} {longitude:.7}"),
    }
}

/// Reads what [`video_location`] writes. Cameras leave out the height too.
fn read_video_location(text: &str) -> Option<Location> {
    let mut numbers = text.split_whitespace().map(str::parse);
    let position = Position {
        latitude: numbers.next()?.ok()?,
        longitude: numbers.next()?.ok()?,
    };
    let elevation = numbers.next().transpose().ok()?;
    position.is_known().then_some(Location {
        position,
        elevation,
    })
}

fn xmp_location_tags(location: Location) -> Tags {
    let Position {
        latitude,
        longitude,
    } = location.position;
    let mut tags = Tags::from([
        (XMP_LATITUDE.to_owned(), format!("{latitude:.7}")),
        (XMP_LONGITUDE.to_owned(), format!("{longitude:.7}")),
    ]);
    if let Some(elevation) = location.elevation {
        let side = if elevation < 0.0 { "1" } else { "0" };
        tags.insert(XMP_ALTITUDE.to_owned(), format!("{:.1}", elevation.abs()));
        tags.insert(XMP_ALTITUDE_SIDE.to_owned(), side.to_owned());
    }
    tags
}

/// Reads where a file with `tags` was taken. The location in XMP only counts if there is no other.
pub(super) fn location(tags: &Tags) -> Option<Location> {
    let number = |tag: &str| tags.get(tag)?.parse::<f64>().ok();
    let signed = |tag, side, negative| {
        let value = number(tag)?;
        let is_negative = tags.get(side).is_some_and(|side| side == negative);
        Some(if is_negative { -value } else { value })
    };
    let known = |latitude, longitude, elevation| {
        let position = Position {
            latitude: latitude?,
            longitude: longitude?,
        };
        position.is_known().then_some(Location {
            position,
            elevation,
        })
    };
    known(
        signed(LATITUDE, LATITUDE_SIDE, "S"),
        signed(LONGITUDE, LONGITUDE_SIDE, "W"),
        signed(ALTITUDE, ALTITUDE_SIDE, "1"),
    )
    .or_else(|| {
        known(
            number(XMP_LATITUDE),
            number(XMP_LONGITUDE),
            signed(XMP_ALTITUDE, XMP_ALTITUDE_SIDE, "1"),
        )
    })
    .or_else(|| {
        [VIDEO_LOCATION, CAMERA_LOCATION]
            .iter()
            .find_map(|tag| read_video_location(tags.get(*tag)?))
    })
}

/// Whether a tag has this value. Coordinates and heights are stored as fractions, so they can come back slightly
/// different.
pub(super) fn is_same_value(tag: &str, a: Option<&String>, b: Option<&String>) -> bool {
    if tag == VIDEO_LOCATION {
        let part = |text: Option<&String>, index| Some(text?.split(' ').nth(index)?.to_owned());
        return [LATITUDE, LONGITUDE, ALTITUDE]
            .iter()
            .enumerate()
            .all(|(index, tag)| {
                is_same_value(tag, part(a, index).as_ref(), part(b, index).as_ref())
            });
    }
    let tolerance = match tag {
        LATITUDE | LONGITUDE | XMP_LATITUDE | XMP_LONGITUDE => 1e-7,
        ALTITUDE | XMP_ALTITUDE => 0.01,
        _ => return a == b,
    };
    let number = |value: Option<&String>| value?.parse::<f64>().ok();
    match (number(a), number(b)) {
        (Some(a), Some(b)) => (a - b).abs() <= tolerance,
        _ => a == b,
    }
}

/// Reads when a file with `tags` was taken.
pub(super) fn taken(kind: MediaKind, tags: &Tags) -> Taken {
    let times: &[&str] = match kind {
        MediaKind::Video => &[VIDEO_TIME, GOPRO_TIME, QUICKTIME_TIME],
        MediaKind::Photo | MediaKind::Raw | MediaKind::Sidecar => {
            &[PHOTO_TIME, "ExifIFD:CreateDate"]
        }
    };
    let found = times
        .iter()
        .find_map(|tag| Some((*tag, split_time(tags.get(*tag)?)?)));
    let Some((tag, (time, rest))) = found else {
        return Taken::default();
    };
    let offset = match kind {
        // The last of the times is in UTC in a GoPro, but in local time in many other cameras.
        MediaKind::Video if tag == QUICKTIME_TIME => None,
        MediaKind::Video => read_offset(rest).or_else(|| gopro_offset(tags)),
        _ => tags
            .get("ExifIFD:OffsetTimeOriginal")
            .and_then(|offset| read_offset(offset)),
    };
    Taken {
        time: Some(time),
        offset,
    }
}

fn gopro_offset(tags: &Tags) -> Option<Offset> {
    minutes_offset(tags.get(GOPRO_ZONE)?)
}

/// Whether a tag has a time by the camera's clock, and can be written.
fn is_time(tag: &str) -> bool {
    let Some((group, name)) = tag.split_once(':') else {
        return false;
    };
    match group {
        "ExifIFD" => matches!(name, "DateTimeOriginal" | "CreateDate"),
        "IFD0" => name == "ModifyDate",
        "QuickTime" => matches!(name, "CreateDate" | "ModifyDate"),
        "Keys" => name == "CreationDate",
        _ if group.starts_with("Track") => matches!(
            name,
            "TrackCreateDate" | "TrackModifyDate" | "MediaCreateDate" | "MediaModifyDate"
        ),
        _ if group.starts_with("XMP-") => matches!(
            name,
            "DateTimeOriginal" | "CreateDate" | "ModifyDate" | "DateCreated"
        ),
        _ => false,
    }
}

/// Moves a time, keeping what comes after it, such as an offset.
fn shifted(value: &str, shift: SignedDuration) -> Option<String> {
    let (time, rest) = split_time(value)?;
    Some(write_time(time.checked_add(shift).ok()?) + rest)
}

/// Splits a value such as "2026:10:11 09:42:17+03:00" after the seconds. Returns `None` for the zeros that a camera whose
/// clock was never set writes.
fn split_time(value: &str) -> Option<(DateTime, &str)> {
    let (time, rest) = value.split_at_checked("2026:10:11 09:42:17".len())?;
    let time = DateTime::strptime("%Y:%m:%d %H:%M:%S", time).ok()?;
    Some((time, rest))
}

pub(crate) fn write_time(time: DateTime) -> String {
    time.strftime("%Y:%m:%d %H:%M:%S").to_string()
}

fn read_offset(text: &str) -> Option<Offset> {
    // A fraction of a second can come first.
    let start = text.find(['+', '-', 'Z'])?;
    crate::metadata::parse_offset(&text[start..])
}

/// Writes an offset such as "+03:00".
pub(crate) fn write_offset(offset: Offset) -> String {
    let minutes = offset.seconds() / 60;
    let sign = if minutes < 0 { '-' } else { '+' };
    let minutes = minutes.abs();
    format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
}

/// The tags after these changes.
pub(super) fn changed(tags: &Tags, changes: &[TagChange]) -> Tags {
    let mut tags = tags.clone();
    for change in changes {
        match &change.new {
            Some(value) => tags.insert(change.tag.clone(), value.clone()),
            None => tags.remove(&change.tag),
        };
    }
    tags
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;

    fn tags(tags: &[(&str, &str)]) -> Tags {
        tags.iter()
            .map(|(tag, value)| ((*tag).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn new_values(changes: &[TagChange]) -> Vec<(&str, &str)> {
        changes
            .iter()
            .map(|change| (change.tag.as_str(), change.new.as_deref().unwrap()))
            .collect()
    }

    fn hours(hours: i32) -> Offset {
        Offset::from_seconds(hours * 3600).unwrap()
    }

    const SLOW: Change = Change::ShiftTime(SignedDuration::from_secs(37));

    #[test]
    fn shifts_every_time_in_a_photo() {
        let tags = tags(&[
            ("ExifIFD:DateTimeOriginal", "2025:12:31 23:59:30"),
            ("ExifIFD:OffsetTimeOriginal", "+08:00"),
            ("IFD0:ModifyDate", "0000:00:00 00:00:00"),
            ("System:FileModifyDate", "2025:12:31 23:59:30+00:00"),
            ("XMP-xmp:CreateDate", "2025:12:31 23:59:30.25+08:00"),
        ]);
        let changes = plan(MediaKind::Photo, &tags, SLOW);
        let expected = [
            ("ExifIFD:DateTimeOriginal", "2026:01:01 00:00:07"),
            ("XMP-xmp:CreateDate", "2026:01:01 00:00:07.25+08:00"),
        ];
        assert_eq!(new_values(&changes), expected);

        let after = taken(MediaKind::Photo, &changed(&tags, &changes));
        assert_eq!(after.time, Some(date(2026, 1, 1).at(0, 0, 7, 0)));
        assert_eq!(after.offset, Some(hours(8)));
    }

    #[test]
    fn overrides_the_time_in_the_telemetry_of_a_gopro() {
        let tags = tags(&[
            ("GoPro:CreationDate", "2026:11:15 18:33:41"),
            ("GoPro:TimeZone", "60"),
            ("QuickTime:CreateDate", "2026:11:15 17:33:41"),
            ("Track1:MediaCreateDate", "2026:11:15 17:33:41"),
        ]);
        assert_eq!(taken(MediaKind::Video, &tags).offset, Some(hours(1)));
        let changes = plan(MediaKind::Video, &tags, SLOW);
        let expected = [
            ("Keys:CreationDate", "2026:11:15 18:34:18+01:00"),
            ("QuickTime:CreateDate", "2026:11:15 17:34:18"),
            ("Track1:MediaCreateDate", "2026:11:15 17:34:18"),
        ];
        assert_eq!(new_values(&changes), expected);
        assert_eq!(changes[0].old, None);

        // The second time, there is one to shift.
        let tags = changed(&tags, &changes);
        let changes = plan(MediaKind::Video, &tags, SLOW);
        assert_eq!(changes[0].new.as_deref(), Some("2026:11:15 18:34:55+01:00"));
    }

    #[test]
    fn sets_the_time_zone_of_the_times_that_are_there() {
        let photo = tags(&[
            ("ExifIFD:DateTimeOriginal", "2026:10:11 09:42:17"),
            ("ExifIFD:OffsetTimeOriginal", "+01:00"),
            ("IFD0:ModifyDate", "2026:10:11 09:42:17"),
            ("XMP-photoshop:DateCreated", "2026:10:11 09:42:17+01:00"),
            ("XMP-xmp:CreateDate", "2026:10:11 09:42:17"),
        ]);
        let changes = plan(MediaKind::Raw, &photo, Change::SetTimeZone(hours(-3)));
        let expected = [
            ("ExifIFD:OffsetTime", "-03:00"),
            ("ExifIFD:OffsetTimeOriginal", "-03:00"),
            ("XMP-photoshop:DateCreated", "2026:10:11 09:42:17-03:00"),
        ];
        assert_eq!(new_values(&changes), expected);

        let video = tags(&[("QuickTime:CreateDate", "2026:10:11 09:42:17")]);
        let changes = plan(MediaKind::Video, &video, Change::SetTimeZone(hours(3)));
        let expected = [("Keys:CreationDate", "2026:10:11 09:42:17+03:00")];
        assert_eq!(new_values(&changes), expected);
        let after = taken(MediaKind::Video, &changed(&video, &changes));
        assert_eq!(after.offset, Some(hours(3)));
    }

    #[test]
    fn changes_nothing_without_a_reason() {
        let none = Tags::new();
        assert!(plan(MediaKind::Photo, &none, SLOW).is_empty());
        let utc = Change::SetTimeZone(Offset::UTC);
        assert!(plan(MediaKind::Video, &none, utc).is_empty());

        let done = tags(&[
            ("ExifIFD:DateTimeOriginal", "2026:10:11 09:42:17"),
            ("ExifIFD:OffsetTimeOriginal", "+00:00"),
        ]);
        assert!(plan(MediaKind::Photo, &done, utc).is_empty());
    }

    #[test]
    fn replaces_a_location_and_corrects_the_time() {
        let photo = tags(&[
            ("ExifIFD:DateTimeOriginal", "2026:10:11 09:42:17"),
            ("GPS:GPSLatitude", "51.5"),
            ("GPS:GPSLatitudeRef", "N"),
            ("GPS:GPSLongitude", "36.8219000000001"),
            ("GPS:GPSLongitudeRef", "E"),
            ("GPS:GPSAltitude", "12"),
            ("GPS:GPSAltitudeRef", "1"),
        ]);
        let old = location(&photo).unwrap();
        assert_eq!(old.elevation, Some(-12.0));

        let new = Location {
            position: Position {
                latitude: -1.2921,
                longitude: 36.8219,
            },
            elevation: None,
        };
        let change = |shift| Change::SetLocation {
            location: new,
            shift: SignedDuration::from_secs(shift),
            zone: None,
        };
        let changes = plan(MediaKind::Photo, &photo, change(37));
        let values: Vec<_> = changes
            .iter()
            .map(|change| (change.tag.as_str(), change.new.as_deref()))
            .collect();
        let expected = [
            ("ExifIFD:DateTimeOriginal", Some("2026:10:11 09:42:54")),
            ("GPS:GPSLatitude", Some("1.2921000")),
            ("GPS:GPSLatitudeRef", Some("S")),
            ("GPS:GPSAltitude", None),
            ("GPS:GPSAltitudeRef", None),
        ];
        assert_eq!(values, expected);
        let after = changed(&photo, &changes);
        assert_eq!(
            location(&after).unwrap().position.latitude.to_string(),
            "-1.2921"
        );
        assert!(plan(MediaKind::Photo, &after, change(0)).is_empty());
    }

    #[test]
    fn a_video_gets_its_place_and_time_in_apples_tags() {
        // As a GoPro that was set to British time and found its place late.
        let video = tags(&[
            ("GoPro:CreationDate", "2026:11:15 18:33:41"),
            ("GoPro:TimeZone", "60"),
            ("QuickTime:CreateDate", "2026:11:15 17:33:41"),
        ]);
        let place = Location {
            position: Position {
                latitude: 13.096_927_3,
                longitude: -59.614_495,
            },
            elevation: Some(-1.3),
        };
        let filmed = Change::SetFilmed {
            location: place,
            time: date(2026, 11, 15).at(14, 31, 12, 0),
            offset: hours(-4),
        };
        let changes = plan(MediaKind::Video, &video, filmed);
        let values: Vec<_> = changes
            .iter()
            .map(|change| (change.tag.as_str(), change.new.as_deref().unwrap()))
            .collect();
        let expected = [
            ("Keys:CreationDate", "2026:11:15 14:31:12-04:00"),
            ("Keys:GPSCoordinates", "13.0969273 -59.6144950 -1.3"),
        ];
        assert_eq!(values, expected);

        // `exiftool` leaves out zeros at the end.
        let mut after = changed(&video, &changes);
        after.insert(
            VIDEO_LOCATION.to_owned(),
            "13.0969273 -59.614495 -1.3".into(),
        );
        assert_eq!(location(&after), Some(place));
        assert_eq!(taken(MediaKind::Video, &after).offset, Some(hours(-4)));
        assert!(plan(MediaKind::Video, &after, filmed).is_empty());
        assert!(plan(MediaKind::Photo, &video, filmed).is_empty());

        let moved = Change::SetLocation {
            location: place,
            shift: SignedDuration::ZERO,
            zone: None,
        };
        assert_eq!(plan(MediaKind::Video, &video, moved).len(), 1);
    }

    #[test]
    fn reads_the_location_a_camera_wrote_in_a_video() {
        let at = |text| location(&tags(&[(CAMERA_LOCATION, text)]));
        assert_eq!(at("13.0969 -59.6145").unwrap().elevation, None);
        assert_eq!(at("0 0"), None);
        assert_eq!(at("somewhere"), None);
    }

    #[test]
    fn a_location_can_come_with_a_time_and_a_time_zone() {
        let photo = tags(&[
            ("ExifIFD:DateTimeOriginal", "2026:12:22 16:06:58"),
            ("ExifIFD:OffsetTimeOriginal", "+01:00"),
            ("XMP-photoshop:DateCreated", "2026:12:22 16:06:58+01:00"),
        ]);
        let change = Change::SetLocation {
            location: Location {
                position: Position {
                    latitude: 51.5,
                    longitude: 0.1,
                },
                elevation: None,
            },
            shift: SignedDuration::from_secs(2),
            zone: Some(Offset::UTC),
        };
        let after = changed(&photo, &plan(MediaKind::Photo, &photo, change));
        let taken = taken(MediaKind::Photo, &after);
        assert_eq!(taken.time, Some(date(2026, 12, 22).at(16, 7, 0, 0)));
        assert_eq!(taken.offset, Some(Offset::UTC));
        assert_eq!(
            after["XMP-photoshop:DateCreated"],
            "2026:12:22 16:07:00+00:00"
        );
    }

    #[test]
    fn a_location_in_xmp_is_replaced_too() {
        let photo = tags(&[
            ("XMP-exif:GPSLatitude", "51.5073981078333"),
            ("XMP-exif:GPSLongitude", "0.127830330166667"),
            ("XMP-exif:GPSAltitude", "60.2"),
            ("XMP-exif:GPSAltitudeRef", "0"),
        ]);
        assert_eq!(location(&photo).unwrap().elevation, Some(60.2));
        let place = |elevation| Change::SetLocation {
            location: Location {
                position: Position {
                    latitude: -1.2921,
                    longitude: 36.8219,
                },
                elevation,
            },
            shift: SignedDuration::ZERO,
            zone: None,
        };
        let changes = plan(MediaKind::Photo, &photo, place(Some(-3.0)));
        let xmp: Vec<_> = new_values(&changes)
            .into_iter()
            .filter(|(tag, _)| tag.starts_with("XMP-"))
            .collect();
        let expected = [
            ("XMP-exif:GPSAltitude", "3.0"),
            ("XMP-exif:GPSAltitudeRef", "1"),
            ("XMP-exif:GPSLatitude", "-1.2921000"),
            ("XMP-exif:GPSLongitude", "36.8219000"),
        ];
        assert_eq!(xmp, expected);

        let after = changed(&photo, &plan(MediaKind::Photo, &photo, place(None)));
        assert!(!after.contains_key("XMP-exif:GPSAltitude"));
        assert!(plan(MediaKind::Photo, &after, place(None)).is_empty());

        // It isn't added to a photo without one.
        let changes = plan(MediaKind::Photo, &Tags::new(), place(None));
        assert!(changes.iter().all(|change| change.tag.starts_with("GPS:")));
    }

    #[test]
    fn writes_offsets_with_minutes() {
        let offset = |seconds| write_offset(Offset::from_seconds(seconds).unwrap());
        assert_eq!(offset(19_800), "+05:30");
        assert_eq!(offset(-12_600), "-03:30");
    }
}
