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
    gopro::Filmed,
    gpx::Track,
    metadata::{Location, Position},
};

/// A point of a track tells the time zone of photos from up to this long before or after it.
const ZONE_REACH: SignedDuration = SignedDuration::from_hours(24);

/// What a file says is only replaced by what its GPS recorded if they are this far apart, in metres or seconds.
const MAX_AWAY: f64 = 10.0;
const MAX_LATE: SignedDuration = SignedDuration::from_secs(2);

/// Where a photo goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Placement {
    /// It has a location already, and keeps it.
    Kept(Location),
    /// The user said where it was taken.
    Placed(Position),
    /// The GPS of the camera says where it was filmed.
    Recorded(Location),
    /// The track says where it was taken.
    Matched(Match),
    Unmatched,
    /// It doesn't say when it was taken, so no track can place it.
    NoTime,
}

impl Placement {
    pub fn position(self) -> Option<Position> {
        match self {
            Self::Kept(location) | Self::Recorded(location) => Some(location.position),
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
            Self::Recorded(location) => Some(location),
            Self::Matched(found) => Some(found.location),
            Self::Kept(_) | Self::Unmatched | Self::NoTime => None,
        }
    }

    /// Says it in a few words, as in "Exact · 4 s".
    pub fn describe(self) -> String {
        match self {
            Self::Kept(_) => "Has Location".to_owned(),
            Self::Placed(_) => "Placed".to_owned(),
            Self::Recorded(_) => "From Its GPS".to_owned(),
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
    /// A position in `Session::clocks`. `None` for a video with GPS, which goes by the clock of the satellites.
    clock: Option<usize>,
    gps: Option<OwnGps>,
    placed: Option<Position>,
    /// The time zone of the place it was taken in, if that is known.
    zone: Option<TimeZone>,
    pub placement: Placement,
}

impl Photo {
    /// When a video started, by its GPS.
    fn own_time(&self) -> Option<Timestamp> {
        match self.gps {
            Some(OwnGps::Video(filmed)) => Some(filmed.time),
            Some(OwnGps::Frame(_)) | None => None,
        }
    }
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
}

/// Photos by one clock that record the same time zone, but were taken in another one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WrongZone {
    /// A position in `Session::clocks`.
    pub clock: usize,
    pub recorded: Offset,
    pub expected: Offset,
}

/// How many photos have a wrong time zone, and when the first and the last were taken by their camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrongZoneGroup {
    pub zone: WrongZone,
    pub count: usize,
    pub first: DateTime,
    pub last: DateTime,
    /// Whether the time was the local one, so that the time zone is to be replaced. Otherwise the camera was still set to
    /// the time zone of another place, and the two are right together.
    pub is_fixed: bool,
}

/// A photo or video to place.
pub struct Read {
    pub editable: Editable,
    /// Whether Picha has already corrected its time.
    pub is_corrected: bool,
    pub gps: Option<OwnGps>,
}

/// What the GPS of the camera recorded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum OwnGps {
    /// When and where a video started.
    Video(Filmed),
    /// Where a frame was filmed that was saved from a video. It has the time of its video already.
    Frame(Location),
}

impl OwnGps {
    fn location(self) -> Location {
        match self {
            Self::Video(filmed) => filmed.location,
            Self::Frame(location) => location,
        }
    }
}

pub struct Session {
    /// In the order in which they were taken. Those without a time come last.
    pub photos: Vec<Photo>,
    /// The other halves of pairs of a raw photo and a JPEG, which go where the photo with the same name goes.
    paired: Vec<Editable>,
    pub clocks: Vec<Clock>,
    /// The time zone the user chose for all photos, instead of the one of each place.
    pub chosen_zone: Option<TimeZone>,
    /// For photos from an unknown place.
    default_zone: TimeZone,
    /// Those to replace.
    fixed_zones: Vec<WrongZone>,
    track: Track,
    options: MatchOptions,
}

/// How many photos ended up each way.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub exact: usize,
    pub interpolated: usize,
    pub placed: usize,
    pub recorded: usize,
    pub unmatched: usize,
}

impl Session {
    pub fn new(mut files: Vec<Read>, paired: Vec<Editable>, config: &Config) -> Self {
        files.sort_by_key(|file| {
            let time = file.editable.taken().time;
            (time.is_none(), time)
        });
        let mut clocks: Vec<Clock> = Vec::new();
        let photos = files
            .into_iter()
            .map(|read| {
                let Read {
                    editable,
                    is_corrected,
                    gps,
                } = read;
                let has_own_time = matches!(gps, Some(OwnGps::Video(_)));
                let camera = editable.camera();
                let same = |clock: &Clock| {
                    clock.camera.as_deref() == camera && clock.is_corrected == is_corrected
                };
                let find_clock = || {
                    clocks.iter().position(same).unwrap_or_else(|| {
                        let saved = camera.and_then(|camera| config.clock_offset(camera));
                        let suggested = saved.filter(|_| !is_corrected).unwrap_or(0);
                        clocks.push(Clock {
                            camera: camera.map(str::to_owned),
                            is_corrected,
                            offset: suggested,
                            suggested,
                        });
                        clocks.len() - 1
                    })
                };
                let clock = (!has_own_time).then(find_clock);
                Photo {
                    editable,
                    clock,
                    gps,
                    placed: None,
                    zone: None,
                    placement: Placement::Unmatched,
                }
            })
            .collect();
        let mut session = Self {
            photos,
            paired,
            clocks,
            chosen_zone: None,
            default_zone: config.geotag.time_zone(),
            fixed_zones: Vec::new(),
            track: Track::default(),
            options: config.geotag.match_options(),
        };
        session.find_zones();
        session.update();
        session
    }

    pub fn set_track(&mut self, track: Track) {
        self.track = track;
        self.find_zones();
        self.update();
    }

    /// Chooses the time zone of all photos, or `None` to go by where each was taken.
    pub fn set_zone(&mut self, zone: Option<TimeZone>) {
        self.chosen_zone = zone;
        self.update();
    }

    pub fn set_offset(&mut self, clock: usize, seconds: i64) {
        if let Some(clock) = self.clocks.get_mut(clock) {
            clock.offset = seconds;
            self.update();
        }
    }

    /// Sets whether to replace this time zone in the photos that have it.
    pub fn fix_zone(&mut self, zone: WrongZone, is_fixed: bool) {
        self.fixed_zones.retain(|fixed| *fixed != zone);
        if is_fixed {
            self.fixed_zones.push(zone);
        }
        self.update();
    }

    /// Puts photos in a place, or back to where they go by themselves.
    pub fn place(&mut self, photos: &[usize], position: Option<Position>) {
        for &index in photos {
            if let Some(photo) = self.photos.get_mut(index) {
                photo.placed = position;
            }
        }
        self.find_zones();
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
        if let Some(gps) = photo.gps
            && self.is_better(gps, photo)
        {
            return Placement::Recorded(gps.location());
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

    /// Whether the GPS says something else than the file, or more.
    fn is_better(&self, gps: OwnGps, photo: &Photo) -> bool {
        let Some(location) = photo.editable.location() else {
            return true;
        };
        if geotag::distance(location.position, gps.location().position) > MAX_AWAY {
            return true;
        }
        let OwnGps::Video(filmed) = gps else {
            return false;
        };

        let taken = photo.editable.taken();
        let offset = self.zone(photo).to_offset(filmed.time);
        let time = geotag::moment(taken, self.zone(photo), SignedDuration::ZERO);
        taken.offset != Some(offset)
            || time.is_none_or(|time| time.duration_since(filmed.time).abs() > MAX_LATE)
    }

    fn shift(&self, photo: &Photo) -> SignedDuration {
        let offset = photo.clock.map_or(0, |clock| self.clocks[clock].offset);
        SignedDuration::from_secs(offset)
    }

    fn moment(&self, photo: &Photo) -> Option<Timestamp> {
        if let Some(time) = photo.own_time() {
            return Some(time);
        }
        geotag::moment(self.taken(photo), self.zone(photo), self.shift(photo))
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
        let zone = self.wrong_zone(photo)?;
        self.fixed_zones.contains(&zone).then_some(zone.expected)
    }

    /// The time zone a photo was taken in, as far as that is known.
    fn known_zone<'a>(&'a self, photo: &'a Photo) -> Option<&'a TimeZone> {
        self.chosen_zone.as_ref().or(photo.zone.as_ref())
    }

    fn zone<'a>(&'a self, photo: &'a Photo) -> &'a TimeZone {
        self.known_zone(photo).unwrap_or(&self.default_zone)
    }

    /// The time zone to show times in, which is that of the first photo.
    pub fn first_zone(&self) -> &TimeZone {
        self.photos
            .first()
            .map_or(&self.default_zone, |photo| self.zone(photo))
    }

    /// Finds the time zone each photo was taken in, going by its place or the track.
    fn find_zones(&mut self) {
        let zones: Vec<_> = self
            .photos
            .iter()
            .map(|photo| {
                let recorded = photo.gps.map(|gps| gps.location().position);
                match photo.placed.or(recorded) {
                    Some(position) => geotag::zone_at(position),
                    None => self.zone_on_track(photo.editable.taken()),
                }
            })
            .collect();
        for (photo, zone) in self.photos.iter_mut().zip(zones) {
            photo.zone = zone;
        }
    }

    fn zone_on_track(&self, taken: Taken) -> Option<TimeZone> {
        let mut moment = geotag::moment(taken, &self.default_zone, SignedDuration::ZERO)?;
        let mut zone = None;
        // The first moment can be hours off, when the track was in yet another time zone. So this looks again at the
        // moment that follows from the zone it found, which settles at once unless the track crossed a border.
        for _ in 0..4 {
            let point = self.track.nearest(moment)?;
            if moment.duration_since(point.time).abs() > ZONE_REACH {
                return None;
            }
            let found = geotag::zone_at(point.location.position)?;
            if zone.as_ref() == Some(&found) {
                break;
            }
            moment = found.to_timestamp(taken.time?).ok()?;
            zone = Some(found);
        }
        zone
    }

    /// `None` if the time zone in a photo is that of where it was taken, or either isn't known.
    fn wrong_zone(&self, photo: &Photo) -> Option<WrongZone> {
        let clock = photo.clock?;
        let taken = photo.editable.taken();
        let recorded = taken.offset?;
        let zone = self.known_zone(photo)?;
        let expected = zone.to_offset(zone.to_timestamp(taken.time?).ok()?);
        (recorded != expected).then_some(WrongZone {
            clock,
            recorded,
            expected,
        })
    }

    /// The photos with another time zone than where they were taken. Those that keep their location don't count.
    pub fn wrong_zones(&self) -> Vec<WrongZoneGroup> {
        let mut groups: Vec<WrongZoneGroup> = Vec::new();
        for photo in &self.photos {
            let (Some(zone), Some(time)) = (self.wrong_zone(photo), photo.editable.taken().time)
            else {
                continue;
            };
            if matches!(photo.placement, Placement::Kept(_)) {
                continue;
            }
            match groups.iter_mut().find(|group| group.zone == zone) {
                Some(group) => {
                    group.count += 1;
                    // The photos are in order.
                    group.last = time;
                }
                None => groups.push(WrongZoneGroup {
                    zone,
                    count: 1,
                    first: time,
                    last: time,
                    is_fixed: self.fixed_zones.contains(&zone),
                }),
            }
        }
        groups
    }

    /// When the first and the last photo were taken.
    pub fn span(&self) -> Option<(Timestamp, Timestamp)> {
        let moments = || self.photos.iter().filter_map(|photo| self.moment(photo));
        Some((moments().min()?, moments().max()?))
    }

    /// When a photo was taken by its camera, after the correction.
    pub fn corrected_time(&self, photo: &Photo) -> Option<DateTime> {
        if let Some(time) = photo.own_time() {
            return Some(self.zone(photo).to_datetime(time));
        }
        let time = photo.editable.taken().time?;
        time.checked_add(self.shift(photo)).ok()
    }

    /// Whether the time zone matters, which it doesn't if every photo records its own.
    pub fn needs_zone(&self) -> bool {
        self.photos.iter().any(|photo| {
            let taken = photo.editable.taken();
            photo.clock.is_some() && taken.time.is_some() && taken.offset.is_none()
        })
    }

    /// Corrects the clock of the camera that took a photo, going by where that was taken. If its time zone explains
    /// more of the difference, that is fixed too. Returns the position of the clock, or `None` if no track passed
    /// there.
    pub fn find_offset(&mut self, photo: usize, place: Position) -> Option<usize> {
        let photo = self.photos.get(photo)?;
        let clock = photo.clock?;
        let offset = |taken| {
            let time = geotag::moment(taken, self.zone(photo), SignedDuration::ZERO)?;
            geotag::clock_offset(&self.track, time, place, &self.options)
        };
        let taken = photo.editable.taken();
        let as_recorded = offset(taken)?;
        let wrong = self.wrong_zone(photo);
        let with_zone = wrong.and_then(|zone| {
            offset(Taken {
                offset: Some(zone.expected),
                ..taken
            })
        });
        let better = with_zone.filter(|offset| offset.abs() < as_recorded.abs());
        if let Some(zone) = wrong {
            self.fix_zone(zone, better.is_some());
        }
        self.set_offset(clock, better.unwrap_or(as_recorded).as_secs());
        Some(clock)
    }

    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for photo in &self.photos {
            match photo.placement {
                Placement::Matched(found) if found.is_exact => counts.exact += 1,
                Placement::Matched(_) => counts.interpolated += 1,
                Placement::Placed(_) => counts.placed += 1,
                Placement::Recorded(_) => counts.recorded += 1,
                Placement::Unmatched | Placement::NoTime => counts.unmatched += 1,
                Placement::Kept(_) => {}
            }
        }
        counts
    }

    fn change(&self, photo: &Photo) -> Option<Change> {
        let location = photo.placement.new_location()?;
        if let Some(time) = photo.own_time() {
            let zone = self.zone(photo);
            return Some(Change::SetFilmed {
                location,
                time: zone.to_datetime(time),
                offset: zone.to_offset(time),
            });
        }
        Some(Change::SetLocation {
            location,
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
    write_times(zone.to_datetime(start), zone.to_datetime(end))
}

/// Writes two times in the same way, or only one if they are in the same minute.
pub fn write_times(start: DateTime, end: DateTime) -> String {
    let format = if start.date() == end.date() {
        "%H:%M"
    } else {
        "%-d %b, %H:%M"
    };
    let first = start.strftime("%-d %b, %H:%M").to_string();
    let last = end.strftime("%-d %b, %H:%M").to_string();
    if first == last {
        return first;
    }
    format!("{first} – {}", end.strftime(format))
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

    fn unfilmed(editable: Editable, is_corrected: bool) -> Read {
        Read {
            editable,
            is_corrected,
            gps: None,
        }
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
            unfilmed(file, is_corrected)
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
            recorded: 0,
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

    /// Photos by one camera at these local times, which are all said to be in this time zone.
    async fn session_with_zone(times: &[&str], offset: &str, track: Track) -> Session {
        let folder = tempfile::tempdir().unwrap();
        for (index, time) in times.iter().enumerate() {
            let tags = [
                format!("-DateTimeOriginal={time}"),
                format!("-OffsetTimeOriginal={offset}"),
            ];
            let tags: Vec<_> = tags.iter().map(String::as_str).collect();
            write_photo(folder.path(), &format!("{index}.jpg"), &tags);
        }
        let (exiftool, task) = Exiftool::new();
        tokio::spawn(task);
        let files = edit::read(&exiftool, &library::list(folder.path()))
            .await
            .unwrap();
        let files = files
            .into_iter()
            .map(|file| unfilmed(file, false))
            .collect();
        let mut config = Config::default();
        config.geotag.default_timezone = Some("Europe/London".to_owned());
        let mut session = Session::new(files, Vec::new(), &config);
        // It isn't known where they were taken.
        assert_eq!(session.wrong_zones(), []);
        session.set_track(track);
        session
    }

    /// One photo by a camera that was set to an hour west of Nairobi.
    async fn session_in_another_zone() -> Session {
        session_with_zone(&["2026:10:11 09:00:10"], "+02:00", track()).await
    }

    fn hours(hours: i8) -> Offset {
        jiff::tz::offset(hours)
    }

    #[tokio::test]
    async fn fixes_a_wrong_time_zone_without_changing_the_time() {
        let mut session = session_in_another_zone().await;
        let zone = WrongZone {
            clock: 0,
            recorded: hours(2),
            expected: hours(3),
        };
        let time = session.photos[0].editable.taken().time.unwrap();
        let mut group = WrongZoneGroup {
            zone,
            count: 1,
            first: time,
            last: time,
            is_fixed: false,
        };
        assert_eq!(session.wrong_zones(), [group.clone()]);
        assert_eq!(placement(&session, "0.jpg"), Placement::Unmatched);

        session.fix_zone(zone, true);
        assert_eq!(placement(&session, "0.jpg").describe(), "Exact · 10 s");
        // It stays, to be able to turn it off.
        group.is_fixed = true;
        assert_eq!(session.wrong_zones(), [group]);
        let edit = session.edits().0.remove(0);
        assert_eq!(edit.after.time, edit.before.time);
        assert_eq!(edit.after.offset, Some(hours(3)));

        session.set_zone(TimeZone::get("Africa/Maputo").ok());
        assert_eq!(session.wrong_zones(), []);
    }

    #[tokio::test]
    async fn goes_by_the_time_zone_of_each_place() {
        let point = |time: &str, latitude, longitude| TrackPoint {
            time: time.parse().unwrap(),
            location: Location {
                position: Position {
                    latitude,
                    longitude,
                },
                elevation: None,
            },
        };
        let track = Track::new(vec![
            point("2026-07-01T11:00:00Z", 51.51, 0.1278),
            point("2026-11-15T12:21:00Z", 13.0, -58.0),
            point("2026-11-15T17:21:30Z", 13.0969, -59.6145),
            point("2026-12-22T16:07:00Z", 51.51, 0.1278),
        ]);
        // Summer in London, then Barbados, then winter in London.
        let times = [
            "2026:07:01 12:00:00",
            "2026:11:15 13:21:30",
            "2026:12:22 16:07:00",
        ];
        let mut session = session_with_zone(&times, "+01:00", track).await;
        let groups = session.wrong_zones();
        let expected: Vec<_> = groups.iter().map(|group| group.zone.expected).collect();
        assert_eq!(expected, [hours(-4), hours(0)]);
        for group in groups {
            session.fix_zone(group.zone, true);
        }
        for name in ["0.jpg", "1.jpg", "2.jpg"] {
            assert_eq!(placement(&session, name).describe(), "Exact · 0 s");
        }
        let offsets: Vec<_> = session
            .edits()
            .0
            .iter()
            .map(|edit| edit.after.offset)
            .collect();
        assert_eq!(offsets, [Some(hours(1)), Some(hours(-4)), Some(hours(0))]);
    }

    #[tokio::test]
    async fn a_place_on_the_map_tells_the_time_zone_too() {
        let times = ["2026:11:15 13:21:30"];
        let mut session = session_with_zone(&times, "+01:00", Track::default()).await;
        let barbados = Position {
            latitude: 13.0969,
            longitude: -59.6145,
        };
        session.place(&[0], Some(barbados));
        assert_eq!(session.wrong_zones()[0].zone.expected, hours(-4));
    }

    #[tokio::test]
    async fn finds_that_the_time_zone_is_wrong_rather_than_the_clock() {
        let mut session = session_in_another_zone().await;
        assert_eq!(session.find_offset(0, place(1.5)), Some(0));
        assert_eq!(session.clocks[0].offset, 40);
        assert!(session.wrong_zones()[0].is_fixed);
    }

    /// The camera was still set to Malaysia, so its time and time zone are right together.
    #[tokio::test]
    async fn leaves_some_photos_with_another_time_zone_alone() {
        let point = |time: &str| TrackPoint {
            time: time.parse().unwrap(),
            location: Location {
                position: Position {
                    latitude: 51.51,
                    longitude: 0.1278,
                },
                elevation: None,
            },
        };
        let track = Track::new(vec![
            point("2025-12-13T12:36:00Z"),
            point("2025-12-13T21:36:00Z"),
        ]);
        let times = ["2025:12:13 20:36:00"];
        let mut session = session_with_zone(&times, "+08:00", track).await;
        assert_eq!(session.wrong_zones().len(), 1);
        assert_eq!(placement(&session, "0.jpg").describe(), "Exact · 0 s");
        let edit = session.edits().0.remove(0);
        assert_eq!(edit.after, edit.before);
        // Not even if the user points out where it was taken.
        session.find_offset(0, place(51.51));
        assert!(!session.wrong_zones()[0].is_fixed);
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

    #[tokio::test]
    async fn its_own_gps_places_a_video_and_a_saved_frame() {
        let folder = tempfile::tempdir().unwrap();
        // The place of the whole video, and one that is right.
        for (name, latitude) in [("a_frame1.png", "1.001"), ("b_frame2.png", "1.5")] {
            let latitude = format!("-GPSLatitude={latitude}");
            let tags = [
                "-GPSLatitudeRef=N",
                "-GPSLongitude=36",
                "-GPSLongitudeRef=E",
            ];
            write_photo(folder.path(), name, &[&latitude, tags[0], tags[1], tags[2]]);
        }
        std::fs::write(folder.path().join("a.mp4"), "").unwrap();
        let (exiftool, task) = Exiftool::new();
        tokio::spawn(task);
        let files = edit::read(&exiftool, &library::list(folder.path()))
            .await
            .unwrap();
        let location = Location {
            position: place(1.5),
            elevation: Some(1700.0),
        };
        let files = files.into_iter().map(|editable| Read {
            gps: Some(if editable.file.path.ends_with("a.mp4") {
                OwnGps::Video(Filmed {
                    time: "2026-10-11T06:00:00Z".parse().unwrap(),
                    location,
                })
            } else {
                OwnGps::Frame(location)
            }),
            ..unfilmed(editable, false)
        });
        let session = Session::new(files.collect(), Vec::new(), &Config::default());

        assert_eq!(placement(&session, "a.mp4").describe(), "From Its GPS");
        assert_eq!(
            placement(&session, "a_frame1.png"),
            Placement::Recorded(location)
        );
        assert!(matches!(
            placement(&session, "b_frame2.png"),
            Placement::Kept(_)
        ));
        assert_eq!(session.counts().recorded, 2);
        let (edits, _) = session.edits();
        let video = edits.iter().find(|edit| edit.file.path.ends_with("a.mp4"));
        let after = video.unwrap().after;
        // The time in Nairobi, as that is where it was.
        assert_eq!(
            after.time,
            Some(jiff::civil::date(2026, 10, 11).at(9, 0, 0, 0))
        );
        assert_eq!(after.offset, Some(hours(3)));
        // The satellites don't need to be corrected.
        assert!(session.clocks.iter().all(|clock| clock.camera.is_some()));
    }
}
