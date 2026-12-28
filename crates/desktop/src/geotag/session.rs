//! The photos on the page, and where each of them goes. Knows nothing about widgets.

use std::{collections::HashMap, path::PathBuf};

use jiff::{
    SignedDuration, Timestamp,
    civil::DateTime,
    tz::{Offset, TimeZone},
};
use picha_core::{
    config::Config,
    edit::{Change, Editable, PlannedEdit, Taken},
    geotag::{self, Match, MatchOptions},
    gpx::Track,
    metadata::{Location, Position},
};

/// How far a time zone can be from the time by the sun, in hours. The west of China is about 3 hours off.
const MAX_FROM_SUN: f64 = 3.5;

/// Where a photo goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Placement {
    /// It has a location already, and keeps it.
    Kept(Location),
    /// The user said where it was taken.
    Placed(Position),
    /// The track says where it was taken.
    Matched(Match),
    Unmatched,
    /// It doesn't say when it was taken, so no track can place it.
    NoTime,
}

impl Placement {
    pub fn position(self) -> Option<Position> {
        match self {
            Self::Kept(location) => Some(location.position),
            Self::Placed(position) => Some(position),
            Self::Matched(found) => Some(found.location.position),
            Self::Unmatched | Self::NoTime => None,
        }
    }

    /// The location to write, if it is a new one.
    fn new_location(self) -> Option<Location> {
        match self {
            Self::Placed(position) => Some(Location {
                position,
                elevation: None,
            }),
            Self::Matched(found) => Some(found.location),
            Self::Kept(_) | Self::Unmatched | Self::NoTime => None,
        }
    }

    /// Says it in a few words, as in "Exact · 4 s".
    pub fn describe(self) -> String {
        match self {
            Self::Kept(_) => "Has Location".to_owned(),
            Self::Placed(_) => "Placed".to_owned(),
            Self::Matched(found) if found.is_exact => {
                format!("Exact · {}", write_duration(found.away))
            }
            Self::Matched(found) => format!("Interpolated · {}", write_duration(found.away)),
            Self::Unmatched => "Unmatched".to_owned(),
            Self::NoTime => "No Time".to_owned(),
        }
    }
}

pub struct Photo {
    pub editable: Editable,
    /// A position in `Session::clocks`.
    clock: usize,
    placed: Option<Position>,
    pub placement: Placement,
}

/// The clock of a camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clock {
    pub camera: Option<String>,
    /// Whether these are photos whose time Picha has corrected already. They have a clock of their own, so that the
    /// same correction isn't made twice.
    pub is_corrected: bool,
    /// What to add to its time to get the right one, in seconds.
    pub offset: i64,
    /// The offset it started with.
    suggested: i64,
    /// Whether the time zone in its photos is replaced by the one of the place they were taken in.
    pub fixes_zone: bool,
}

/// A camera that was set to another time zone than that of the place its photos were taken in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrongZone {
    pub recorded: Offset,
    pub expected: Offset,
}

/// A photo from the camera, and whether Picha has already corrected its time.
pub type Read = (Editable, bool);

pub struct Session {
    /// In the order in which they were taken. Those without a time come last.
    pub photos: Vec<Photo>,
    /// The other halves of pairs of a raw photo and a JPEG, which go where the photo with the same name goes.
    paired: Vec<Editable>,
    pub clocks: Vec<Clock>,
    pub zone: TimeZone,
    track: Track,
    options: MatchOptions,
}

/// How many photos ended up each way.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub exact: usize,
    pub interpolated: usize,
    pub placed: usize,
    pub unmatched: usize,
}

impl Session {
    pub fn new(mut files: Vec<Read>, paired: Vec<Editable>, config: &Config) -> Self {
        files.sort_by_key(|(file, _)| {
            let time = file.taken().time;
            (time.is_none(), time)
        });
        let mut clocks: Vec<Clock> = Vec::new();
        let photos = files
            .into_iter()
            .map(|(editable, is_corrected)| {
                let camera = editable.camera();
                let same = |clock: &Clock| {
                    clock.camera.as_deref() == camera && clock.is_corrected == is_corrected
                };
                let clock = clocks.iter().position(same).unwrap_or_else(|| {
                    let saved = camera.and_then(|camera| config.clock_offset(camera));
                    let suggested = saved.filter(|_| !is_corrected).unwrap_or(0);
                    clocks.push(Clock {
                        camera: camera.map(str::to_owned),
                        is_corrected,
                        offset: suggested,
                        suggested,
                        fixes_zone: false,
                    });
                    clocks.len() - 1
                });
                Photo {
                    editable,
                    clock,
                    placed: None,
                    placement: Placement::Unmatched,
                }
            })
            .collect();
        let mut session = Self {
            photos,
            paired,
            clocks,
            zone: config.geotag.time_zone(),
            track: Track::default(),
            options: config.geotag.match_options(),
        };
        session.update();
        session
    }

    pub fn set_track(&mut self, track: Track) {
        self.track = track;
        self.update();
    }

    pub fn set_zone(&mut self, zone: TimeZone) {
        self.zone = zone;
        self.update();
    }

    pub fn set_offset(&mut self, clock: usize, seconds: i64) {
        if let Some(clock) = self.clocks.get_mut(clock) {
            clock.offset = seconds;
            self.update();
        }
    }

    pub fn set_fixes_zone(&mut self, clock: usize, fixes_zone: bool) {
        if let Some(clock) = self.clocks.get_mut(clock) {
            clock.fixes_zone = fixes_zone;
            self.update();
        }
    }

    /// Puts photos in a place, or back to where they go by themselves.
    pub fn place(&mut self, photos: &[usize], position: Option<Position>) {
        for &index in photos {
            if let Some(photo) = self.photos.get_mut(index) {
                photo.placed = position;
            }
        }
        self.update();
    }

    /// Works out again where every photo goes.
    fn update(&mut self) {
        let placements: Vec<_> = self
            .photos
            .iter()
            .map(|photo| self.placement(photo))
            .collect();
        for (photo, placement) in self.photos.iter_mut().zip(placements) {
            photo.placement = placement;
        }
    }

    fn placement(&self, photo: &Photo) -> Placement {
        if let Some(position) = photo.placed {
            return Placement::Placed(position);
        }
        if let Some(location) = photo.editable.location() {
            return Placement::Kept(location);
        }
        let Some(moment) = self.moment(photo) else {
            return Placement::NoTime;
        };
        geotag::find(&self.track, moment, &self.options)
            .map_or(Placement::Unmatched, Placement::Matched)
    }

    fn shift(&self, photo: &Photo) -> SignedDuration {
        SignedDuration::from_secs(self.clocks[photo.clock].offset)
    }

    fn moment(&self, photo: &Photo) -> Option<Timestamp> {
        geotag::moment(self.taken(photo), &self.zone, self.shift(photo))
    }

    /// When a photo was taken, in the right time zone if that is to be fixed.
    fn taken(&self, photo: &Photo) -> Taken {
        let mut taken = photo.editable.taken();
        if let Some(offset) = self.new_zone(photo) {
            taken.offset = Some(offset);
        }
        taken
    }

    /// The time zone to write to a photo.
    fn new_zone(&self, photo: &Photo) -> Option<Offset> {
        let wrong = self.zone_difference(photo.editable.taken())?;
        self.clocks[photo.clock]
            .fixes_zone
            .then_some(wrong.expected)
    }

    /// `None` if both are the same, or the photo doesn't record a time zone.
    fn zone_difference(&self, taken: Taken) -> Option<WrongZone> {
        let recorded = taken.offset?;
        let moment = self.zone.to_timestamp(taken.time?).ok()?;
        let expected = self.zone.to_offset(moment);
        (recorded != expected).then_some(WrongZone { recorded, expected })
    }

    /// The first photo by this clock with another time zone than the chosen one. Those that keep their location don't
    /// count.
    pub fn wrong_zone(&self, clock: usize) -> Option<WrongZone> {
        let fixes_zone = self.clocks.get(clock)?.fixes_zone;
        self.photos
            .iter()
            .filter(|photo| photo.clock == clock && !matches!(photo.placement, Placement::Kept(_)))
            .filter(|photo| fixes_zone || self.may_be_in_zone(photo))
            .find_map(|photo| self.zone_difference(photo.editable.taken()))
    }

    /// Whether a photo can have been taken in the chosen time zone, going by how far east it is. This is only `false`
    /// on another side of the world, such as for photos of a trip when the time zone is still that of home.
    fn may_be_in_zone(&self, photo: &Photo) -> bool {
        let on_track = || Some(self.track.points().first()?.location.position);
        let Some(position) = photo.placement.position().or_else(on_track) else {
            return true;
        };
        let Some(moment) = self.moment(photo) else {
            return true;
        };
        // The sun moves by 15 degrees in an hour.
        let by_sun = position.longitude / 15.0;
        let by_zone = f64::from(self.zone.to_offset(moment).seconds()) / 3600.0;
        let difference = (by_sun - by_zone).abs();
        difference.min(24.0 - difference) <= MAX_FROM_SUN
    }

    /// When the first and the last photo were taken.
    pub fn span(&self) -> Option<(Timestamp, Timestamp)> {
        let moments = || self.photos.iter().filter_map(|photo| self.moment(photo));
        Some((moments().min()?, moments().max()?))
    }

    /// When a photo was taken by its camera, after the correction.
    pub fn corrected_time(&self, photo: &Photo) -> Option<DateTime> {
        let time = photo.editable.taken().time?;
        time.checked_add(self.shift(photo)).ok()
    }

    /// Whether the time zone matters, which it doesn't if every photo records its own.
    pub fn needs_zone(&self) -> bool {
        self.photos.iter().any(|photo| {
            let taken = photo.editable.taken();
            taken.time.is_some() && taken.offset.is_none()
        })
    }

    /// Corrects the clock of the camera that took a photo, going by where that was taken. If its time zone explains
    /// more of the difference, that is fixed too. Returns the position of the clock, or `None` if no track passed
    /// there.
    pub fn find_offset(&mut self, photo: usize, place: Position) -> Option<usize> {
        let photo = self.photos.get(photo)?;
        let offset = |taken| {
            let time = geotag::moment(taken, &self.zone, SignedDuration::ZERO)?;
            geotag::clock_offset(&self.track, time, place, &self.options)
        };
        let taken = photo.editable.taken();
        let as_recorded = (offset(taken)?, false);
        let with_zone = self.zone_difference(taken).and_then(|wrong| {
            let taken = Taken {
                offset: Some(wrong.expected),
                ..taken
            };
            Some((offset(taken)?, true))
        });
        let (offset, fixes_zone) = with_zone
            .filter(|(offset, _)| offset.abs() < as_recorded.0.abs())
            .unwrap_or(as_recorded);
        let clock = photo.clock;
        self.set_fixes_zone(clock, fixes_zone);
        self.set_offset(clock, offset.as_secs());
        Some(clock)
    }

    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for photo in &self.photos {
            match photo.placement {
                Placement::Matched(found) if found.is_exact => counts.exact += 1,
                Placement::Matched(_) => counts.interpolated += 1,
                Placement::Placed(_) => counts.placed += 1,
                Placement::Unmatched | Placement::NoTime => counts.unmatched += 1,
                Placement::Kept(_) => {}
            }
        }
        counts
    }

    fn change(&self, photo: &Photo) -> Option<Change> {
        Some(Change::SetLocation {
            location: photo.placement.new_location()?,
            shift: self.shift(photo),
            zone: self.new_zone(photo),
        })
    }

    /// What to write to the photos that get a location, and to the other halves of their pairs.
    pub fn edits(&self) -> (Vec<PlannedEdit>, Vec<PlannedEdit>) {
        let mut edits = Vec::new();
        let mut changes: HashMap<PathBuf, Change> = HashMap::new();
        for photo in &self.photos {
            if let Some(change) = self.change(photo) {
                edits.push(photo.editable.plan(change));
                changes.insert(photo.editable.file.path.with_extension(""), change);
            }
        }
        let paired = self.paired.iter().filter_map(|file| {
            let change = changes.get(&file.file.path.with_extension(""))?;
            Some(file.plan(*change))
        });
        (edits, paired.collect())
    }

    /// The cameras whose offset was changed, to suggest it next time.
    pub fn learned_offsets(&self) -> impl Iterator<Item = (&str, i64)> {
        self.clocks
            .iter()
            .filter(|clock| !clock.is_corrected && clock.offset != clock.suggested)
            .filter_map(|clock| Some((clock.camera.as_deref()?, clock.offset)))
    }
}

/// Writes when something started and ended, as in "11 Oct, 07:12 – 10:58".
pub fn write_span((start, end): (Timestamp, Timestamp), zone: &TimeZone) -> String {
    let (start, end) = (
        start.to_zoned_datetime(zone.clone()),
        end.to_zoned_datetime(zone.clone()),
    );
    let format = if start.date() == end.date() {
        "%H:%M"
    } else {
        "%-d %b, %H:%M"
    };
    format!(
        "{} – {}",
        start.strftime("%-d %b, %H:%M"),
        end.strftime(format)
    )
}

/// Writes how long something took in its two largest units, as in "4 s" or "1 h 12 min".
fn write_duration(duration: SignedDuration) -> String {
    let seconds = duration.unsigned_abs().as_secs();
    match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 if seconds.is_multiple_of(60) => format!("{} min", seconds / 60),
        60..3600 => format!("{} min {} s", seconds / 60, seconds % 60),
        _ => format!("{} h {} min", seconds / 3600, seconds / 60 % 60),
    }
}

#[cfg(test)]
mod tests {
    use std::{path::Path, process::Command};

    use picha_core::{edit, exiftool::Exiftool, gpx::TrackPoint, library};

    use super::*;

    fn write_photo(folder: &Path, name: &str, tags: &[&str]) {
        let path = folder.join(name);
        image::RgbImage::new(4, 4).save(&path).unwrap();
        let written = Command::new("exiftool")
            .args(["-q", "-overwrite_original", "-Model=X100"])
            .args(tags)
            .arg(&path)
            .status()
            .unwrap();
        assert!(written.success());
    }

    fn place(latitude: f64) -> Position {
        Position {
            latitude,
            longitude: 36.0,
        }
    }

    /// Moves north by a degree in 100 seconds, from 06:00:00 UTC.
    fn track() -> Track {
        let start: Timestamp = "2026-10-11T06:00:00Z".parse().unwrap();
        let point = |seconds, latitude| TrackPoint {
            time: start + SignedDuration::from_secs(seconds),
            location: Location {
                position: place(latitude),
                elevation: None,
            },
        };
        Track::new(vec![point(0, 1.0), point(100, 2.0)])
    }

    /// Three photos by a camera that is 37 seconds ahead, of which the last was corrected already.
    async fn session() -> Session {
        let folder = tempfile::tempdir().unwrap();
        let time = |time: &str| format!("-DateTimeOriginal=2026:10:11 {time}");
        write_photo(folder.path(), "a.jpg", &[&time("09:00:37")]);
        write_photo(folder.path(), "b.jpg", &[&time("09:01:27")]);
        write_photo(folder.path(), "c.jpg", &[&time("09:01:40")]);
        write_photo(folder.path(), "none.jpg", &[]);
        let located = ["-GPSLatitude=5", "-GPSLatitudeRef=S", "-GPSLongitude=6"];
        write_photo(folder.path(), "z.jpg", &located);

        let (exiftool, task) = Exiftool::new();
        tokio::spawn(task);
        let files = edit::read(&exiftool, &library::list(folder.path()))
            .await
            .unwrap();
        let files = files.into_iter().map(|file| {
            let is_corrected = file.file.path.ends_with("c.jpg");
            (file, is_corrected)
        });
        let mut config = Config::default();
        config.set_clock_offset("X100", -37);
        config.geotag.default_timezone = Some("Africa/Nairobi".to_owned());
        let mut session = Session::new(files.collect(), Vec::new(), &config);
        session.set_track(track());
        session
    }

    fn placement(session: &Session, name: &str) -> Placement {
        let is_it = |photo: &&Photo| photo.editable.file.path.ends_with(name);
        session.photos.iter().find(is_it).unwrap().placement
    }

    #[tokio::test]
    async fn corrects_the_clock_only_once() {
        let mut session = session().await;
        assert_eq!(session.clocks.len(), 2);
        assert_eq!(placement(&session, "a.jpg").describe(), "Exact · 0 s");
        assert_eq!(
            placement(&session, "b.jpg").describe(),
            "Interpolated · 50 s"
        );
        assert_eq!(placement(&session, "c.jpg").describe(), "Exact · 0 s");
        assert_eq!(placement(&session, "none.jpg"), Placement::NoTime);
        assert!(matches!(placement(&session, "z.jpg"), Placement::Kept(_)));
        let expected = Counts {
            exact: 2,
            interpolated: 1,
            placed: 0,
            unmatched: 1,
        };
        assert_eq!(session.counts(), expected);

        let (edits, paired) = session.edits();
        assert!(paired.is_empty());
        let shifts: Vec<_> = edits
            .iter()
            .map(|edit| {
                let (before, after) = (edit.before.time.unwrap(), edit.after.time.unwrap());
                after.duration_since(before).as_secs()
            })
            .collect();
        assert_eq!(shifts, [-37, -37, 0]);
        // Nothing new was learned, until it is changed.
        assert_eq!(session.learned_offsets().count(), 0);
        session.set_offset(0, -40);
        assert_eq!(session.learned_offsets().next(), Some(("X100", -40)));
    }

    #[tokio::test]
    async fn a_photo_stays_where_the_user_put_it() {
        let mut session = session().await;
        session.set_offset(0, 5000);
        assert_eq!(placement(&session, "a.jpg"), Placement::Unmatched);
        let index = |session: &Session, name: &str| {
            let is_it = |photo: &Photo| photo.editable.file.path.ends_with(name);
            session.photos.iter().position(is_it).unwrap()
        };
        let photos = [index(&session, "a.jpg"), index(&session, "none.jpg")];
        session.place(&photos, Some(place(7.0)));
        assert_eq!(
            placement(&session, "none.jpg"),
            Placement::Placed(place(7.0))
        );
        assert_eq!(session.counts().placed, 2);
        session.place(&photos, None);
        assert_eq!(placement(&session, "a.jpg"), Placement::Unmatched);
    }

    #[tokio::test]
    async fn finds_the_offset_from_where_a_photo_was_taken() {
        let mut session = session().await;
        session.set_offset(0, 0);
        // It was there after 50 seconds, and the camera of the first photo said 37.
        assert_eq!(session.find_offset(0, place(1.5)), Some(0));
        assert_eq!(session.clocks[0].offset, 13);
        assert_eq!(session.find_offset(0, place(9.0)), None);
    }

    /// One photo at 09:00:10 by a camera that was set to an hour west of Nairobi.
    async fn session_in_another_zone() -> Session {
        let folder = tempfile::tempdir().unwrap();
        let tags = [
            "-DateTimeOriginal=2026:10:11 09:00:10",
            "-OffsetTimeOriginal=+02:00",
        ];
        write_photo(folder.path(), "a.jpg", &tags);
        let (exiftool, task) = Exiftool::new();
        tokio::spawn(task);
        let mut files = edit::read(&exiftool, &library::list(folder.path()))
            .await
            .unwrap();
        let mut config = Config::default();
        config.geotag.default_timezone = Some("Africa/Nairobi".to_owned());
        let mut session = Session::new(vec![(files.remove(0), false)], Vec::new(), &config);
        session.set_track(track());
        session
    }

    #[tokio::test]
    async fn fixes_a_wrong_time_zone_without_changing_the_time() {
        let mut session = session_in_another_zone().await;
        let hours = |hours: i8| jiff::tz::offset(hours);
        let wrong = WrongZone {
            recorded: hours(2),
            expected: hours(3),
        };
        assert_eq!(session.wrong_zone(0), Some(wrong));
        assert_eq!(placement(&session, "a.jpg"), Placement::Unmatched);

        session.set_fixes_zone(0, true);
        assert_eq!(placement(&session, "a.jpg").describe(), "Exact · 10 s");
        // It stays, to be able to turn it off.
        assert_eq!(session.wrong_zone(0), Some(wrong));
        let edit = session.edits().0.remove(0);
        assert_eq!(edit.after.time, edit.before.time);
        assert_eq!(edit.after.offset, Some(hours(3)));
    }

    #[tokio::test]
    async fn a_time_zone_on_another_side_of_the_world_is_not_suggested() {
        let mut session = session_in_another_zone().await;
        session.set_zone(TimeZone::get("America/New_York").unwrap());
        assert_eq!(session.wrong_zone(0), None);
        session.set_zone(TimeZone::get("Africa/Maputo").unwrap());
        assert_eq!(session.wrong_zone(0), None);
    }

    #[tokio::test]
    async fn finds_that_the_time_zone_is_wrong_rather_than_the_clock() {
        let mut session = session_in_another_zone().await;
        assert_eq!(session.find_offset(0, place(1.5)), Some(0));
        let clock = &session.clocks[0];
        assert_eq!((clock.offset, clock.fixes_zone), (40, true));
    }

    #[test]
    fn writes_spans() {
        let at = |time: &str| time.parse::<Timestamp>().unwrap();
        let start = at("2026-10-11T07:12:00Z");
        let write = |end| write_span((start, at(end)), &TimeZone::UTC);
        assert_eq!(write("2026-10-11T10:58:00Z"), "11 Oct, 07:12 – 10:58");
        assert_eq!(
            write("2026-10-12T00:05:00Z"),
            "11 Oct, 07:12 – 12 Oct, 00:05"
        );
    }

    #[test]
    fn writes_durations() {
        let write = |seconds| write_duration(SignedDuration::from_secs(seconds));
        assert_eq!(write(59), "59 s");
        assert_eq!(write(74), "1 min 14 s");
        assert_eq!(write(900), "15 min");
        assert_eq!(write(4320), "1 h 12 min");
    }
}
