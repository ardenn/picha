//! Working out which tags to change, without touching any file.

use std::collections::BTreeMap;

use jiff::{SignedDuration, civil::DateTime, tz::Offset};

use crate::media::MediaKind;

/// Tags by their name, with the group they are in, such as `ExifIFD:CreateDate`.
pub(super) type Tags = BTreeMap<String, String>;

/// A correction to the time a photo or video was taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Moves the time, for a camera whose clock was wrong. In whole seconds.
    ShiftTime(SignedDuration),
    /// Records how far the camera's clock was from UTC. What the clock said stays the same.
    SetTimeZone(Offset),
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

/// What to ask `exiftool` for. Everything [`plan`] and [`taken`] look at.
pub(super) const TAGS: [&str; 13] = [
    "-Model",
    "-DateTimeOriginal",
    "-CreateDate",
    "-ModifyDate",
    "-DateCreated",
    "-CreationDate",
    "-TrackCreateDate",
    "-TrackModifyDate",
    "-MediaCreateDate",
    "-MediaModifyDate",
    "-OffsetTimeOriginal",
    "-OffsetTimeDigitized",
    "-OffsetTime",
];

const PHOTO_TIME: &str = "ExifIFD:DateTimeOriginal";
/// Apple's tag for when a video was taken, which can hold an offset. Immich prefers it to the ones every video has.
const VIDEO_TIME: &str = "Keys:CreationDate";
/// In the telemetry of a `GoPro`, so it can't be changed. Programs that find it use it, unless there is a [`VIDEO_TIME`].
const GOPRO_TIME: &str = "GoPro:CreationDate";
/// The times in a photo, and where the offset of each goes.
const OFFSETS: [(&str, &str); 3] = [
    (PHOTO_TIME, "ExifIFD:OffsetTimeOriginal"),
    ("ExifIFD:CreateDate", "ExifIFD:OffsetTimeDigitized"),
    ("IFD0:ModifyDate", "ExifIFD:OffsetTime"),
];

/// Returns the tags to change in a file that has `tags`. There are none if it doesn't say when it was taken.
pub(super) fn plan(kind: MediaKind, tags: &Tags, change: Change) -> Vec<TagChange> {
    let mut new = Tags::new();
    match change {
        Change::ShiftTime(shift) => {
            for (tag, value) in tags.iter().filter(|(tag, _)| is_time(tag)) {
                if let Some(value) = shifted(value, shift) {
                    new.insert(tag.clone(), value);
                }
            }
            if let (None, Some(time)) = (tags.get(VIDEO_TIME), tags.get(GOPRO_TIME))
                && let Some(time) = shifted(time, shift)
            {
                new.insert(VIDEO_TIME.to_owned(), time);
            }
        }
        Change::SetTimeZone(offset) if kind == MediaKind::Video => {
            if let Some(time) = taken(kind, tags).time {
                new.insert(
                    VIDEO_TIME.to_owned(),
                    write_time(time) + &write_offset(offset),
                );
            }
        }
        Change::SetTimeZone(offset) => {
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
        }
    }
    new.into_iter()
        .filter(|(tag, value)| tags.get(tag) != Some(value))
        .map(|(tag, value)| TagChange {
            old: tags.get(&tag).cloned(),
            new: Some(value),
            tag,
        })
        .collect()
}

/// Reads when a file with `tags` was taken.
pub(super) fn taken(kind: MediaKind, tags: &Tags) -> Taken {
    let times: &[&str] = match kind {
        MediaKind::Video => &[VIDEO_TIME, GOPRO_TIME, "QuickTime:CreateDate"],
        MediaKind::Photo | MediaKind::Raw | MediaKind::Sidecar => {
            &[PHOTO_TIME, "ExifIFD:CreateDate"]
        }
    };
    let found = times.iter().find_map(|time| split_time(tags.get(*time)?));
    let Some((time, rest)) = found else {
        return Taken::default();
    };
    let offset = match kind {
        MediaKind::Video => read_offset(rest),
        _ => tags
            .get("ExifIFD:OffsetTimeOriginal")
            .and_then(|offset| read_offset(offset)),
    };
    Taken {
        time: Some(time),
        offset,
    }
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

fn write_time(time: DateTime) -> String {
    time.strftime("%Y:%m:%d %H:%M:%S").to_string()
}

fn read_offset(text: &str) -> Option<Offset> {
    // A fraction of a second can come first.
    let start = text.find(['+', '-', 'Z'])?;
    crate::metadata::parse_offset(&text[start..])
}

/// Writes an offset such as "+03:00".
fn write_offset(offset: Offset) -> String {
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
            ("QuickTime:CreateDate", "2026:11:15 17:33:41"),
            ("Track1:MediaCreateDate", "2026:11:15 17:33:41"),
        ]);
        let changes = plan(MediaKind::Video, &tags, SLOW);
        let expected = [
            ("Keys:CreationDate", "2026:11:15 18:34:18"),
            ("QuickTime:CreateDate", "2026:11:15 17:34:18"),
            ("Track1:MediaCreateDate", "2026:11:15 17:34:18"),
        ];
        assert_eq!(new_values(&changes), expected);
        assert_eq!(changes[0].old, None);

        // The second time, there is one to shift.
        let tags = changed(&tags, &changes);
        let changes = plan(MediaKind::Video, &tags, SLOW);
        assert_eq!(changes[0].new.as_deref(), Some("2026:11:15 18:34:55"));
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
    fn writes_offsets_with_minutes() {
        let offset = |seconds| write_offset(Offset::from_seconds(seconds).unwrap());
        assert_eq!(offset(19_800), "+05:30");
        assert_eq!(offset(-12_600), "-03:30");
    }
}
