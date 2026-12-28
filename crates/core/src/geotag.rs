//! Working out where photos were taken, from when they were taken and a track.

use std::sync::LazyLock;

use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use tzf_rs::DefaultFinder;

use crate::{
    edit::Taken,
    gpx::{Track, TrackPoint},
    metadata::{Location, Position},
};

/// The mean radius of the Earth, in metres.
const EARTH_RADIUS: f64 = 6_371_000.0;
/// How far from a track a place can be for [`clock_offset`] to use it, in metres.
const MAX_FROM_TRACK: f64 = 200.0;
/// Two places on a track this close to the one asked for are equally likely, in metres.
const SAME_PLACE: f64 = 20.0;

/// How sure a match has to be.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatchOptions {
    /// A photo taken this close in time to a point of the track is placed on that point.
    pub exact_window: SignedDuration,
    /// Between two points at most this far apart in time, the place is worked out from both.
    pub max_gap: SignedDuration,
    /// The same goes for two points at most this far apart in metres, however much time is between them. Some loggers
    /// hardly record anything while they stay in one place.
    pub max_distance: f64,
}

impl Default for MatchOptions {
    fn default() -> Self {
        Self {
            exact_window: SignedDuration::from_secs(10),
            max_gap: SignedDuration::from_mins(2),
            max_distance: 100.0,
        }
    }
}

/// Where a photo was taken, going by a track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Match {
    pub location: Location,
    /// How long before or after the photo the nearest point of the track was recorded. Never negative.
    pub away: SignedDuration,
    /// Whether it is that point, rather than a place worked out from two.
    pub is_exact: bool,
}

/// Finds where the track was at this moment, or `None` if that isn't clear.
#[must_use]
pub fn find(track: &Track, time: Timestamp, options: &MatchOptions) -> Option<Match> {
    let points = track.points();
    // The points are in order, so all earlier ones come first.
    let split = points.partition_point(|point| point.time < time);
    let before = split.checked_sub(1).map(|index| &points[index]);
    let after = points.get(split);
    let away = |point: &TrackPoint| time.duration_since(point.time).abs();
    let nearest = before
        .into_iter()
        .chain(after)
        .min_by_key(|point| away(point))?;
    if away(nearest) <= options.exact_window {
        return Some(Match {
            location: nearest.location,
            away: away(nearest),
            is_exact: true,
        });
    }
    let (before, after) = (before?, after?);
    connects(before, after, options).then(|| Match {
        location: between(before, after, fraction(before, after, time)),
        away: away(nearest),
        is_exact: false,
    })
}

/// Whether it is clear enough where the track went between these points.
fn connects(before: &TrackPoint, after: &TrackPoint, options: &MatchOptions) -> bool {
    after.time.duration_since(before.time) <= options.max_gap
        || distance(before.location.position, after.location.position) <= options.max_distance
}

/// How far `time` is on the way from one point to a later one, from 0 to 1.
fn fraction(before: &TrackPoint, after: &TrackPoint, time: Timestamp) -> f64 {
    let whole = after.time.duration_since(before.time).as_secs_f64();
    (time.duration_since(before.time).as_secs_f64() / whole).clamp(0.0, 1.0)
}

/// The place this far on the way, in a straight line.
fn between(before: &TrackPoint, after: &TrackPoint, fraction: f64) -> Location {
    let mix = |from: f64, to: f64| from + (to - from) * fraction;
    let (from, to) = (before.location, after.location);
    let east = longitude_difference(from.position.longitude, to.position.longitude);
    Location {
        position: Position {
            latitude: mix(from.position.latitude, to.position.latitude),
            longitude: wrap(from.position.longitude + east * fraction),
        },
        elevation: from.elevation.zip(to.elevation).map(|(a, b)| mix(a, b)),
    }
}

/// How many degrees `to` is east of `from`, going the short way around the Earth.
fn longitude_difference(from: f64, to: f64) -> f64 {
    wrap(to - from)
}

/// Brings a longitude back to between -180 and 180.
fn wrap(longitude: f64) -> f64 {
    if (-180.0..=180.0).contains(&longitude) {
        longitude
    } else {
        (longitude + 180.0).rem_euclid(360.0) - 180.0
    }
}

/// How far apart two places are, in metres.
#[must_use]
pub fn distance(a: Position, b: Position) -> f64 {
    let (from, to) = (a.latitude.to_radians(), b.latitude.to_radians());
    let north = (to - from) / 2.0;
    let east = longitude_difference(a.longitude, b.longitude).to_radians() / 2.0;
    // The haversine formula, which stays precise for places close together.
    let h = north.sin().powi(2) + from.cos() * to.cos() * east.sin().powi(2);
    2.0 * EARTH_RADIUS * h.sqrt().min(1.0).asin()
}

/// The time zones of the world, which take a moment to load.
static ZONES: LazyLock<DefaultFinder> = LazyLock::new(DefaultFinder::new);

/// Finds the time zone of a place. This works offline.
#[must_use]
pub fn zone_at(position: Position) -> Option<TimeZone> {
    TimeZone::get(ZONES.get_tz_name(position.longitude, position.latitude)).ok()
}

/// Works out the moment a photo was taken.
///
/// If the photo doesn't say which offset from UTC its camera had, `zone` is where it was. `clock_offset` is what to add
/// to the camera's time to get the right one. Returns `None` if the photo doesn't say when it was taken.
#[must_use]
pub fn moment(taken: Taken, zone: &TimeZone, clock_offset: SignedDuration) -> Option<Timestamp> {
    let time = taken.time?;
    let moment = match taken.offset {
        Some(offset) => offset.to_timestamp(time).ok()?,
        None => zone.to_timestamp(time).ok()?,
    };
    moment.checked_add(clock_offset).ok()
}

/// Works out what to add to a camera's time, from one photo that is known to be taken at `place`.
///
/// `time` is when it was taken by the camera's clock. If the track passed there several times, the one closest to that
/// counts. Returns `None` if it never came near.
#[must_use]
pub fn clock_offset(
    track: &Track,
    time: Timestamp,
    place: Position,
    options: &MatchOptions,
) -> Option<SignedDuration> {
    let points = track.points();
    let legs = points
        .windows(2)
        .filter(|leg| connects(&leg[0], &leg[1], options))
        .filter_map(|leg| {
            let fraction = nearest_fraction(&leg[0], &leg[1], place);
            let passed = between(&leg[0], &leg[1], fraction).position;
            let duration = leg[1].time.duration_since(leg[0].time).as_secs_f64();
            let since = SignedDuration::try_from_secs_f64(duration * fraction).ok()?;
            Some((
                distance(passed, place),
                leg[0].time.checked_add(since).ok()?,
            ))
        });
    let at_points = points
        .iter()
        .map(|point| (distance(point.location.position, place), point.time));
    let passes: Vec<(f64, Timestamp)> = legs.chain(at_points).collect();
    let closest = passes
        .iter()
        .map(|(distance, _)| *distance)
        .min_by(f64::total_cmp)
        .filter(|distance| *distance <= MAX_FROM_TRACK)?;
    let offset = passes
        .iter()
        .filter(|(distance, _)| *distance <= closest + SAME_PLACE)
        .map(|(_, passed)| passed.duration_since(time))
        .min_by_key(|offset| offset.abs())?;
    Some(SignedDuration::from_secs(offset.as_secs()))
}

/// How far along the line between two points the closest one to `place` is, from 0 to 1. Takes the Earth as flat, which
/// is close enough for points this near to each other.
fn nearest_fraction(before: &TrackPoint, after: &TrackPoint, place: Position) -> f64 {
    let from = before.location.position;
    let east = from.latitude.to_radians().cos();
    let relative = |to: Position| {
        (
            to.latitude - from.latitude,
            longitude_difference(from.longitude, to.longitude) * east,
        )
    };
    let (line, place) = (relative(after.location.position), relative(place));
    let length = line.0 * line.0 + line.1 * line.1;
    if length == 0.0 {
        return 0.0;
    }
    ((line.0 * place.0 + line.1 * place.1) / length).clamp(0.0, 1.0)
}

/// Reads coordinates as people write or copy them, such as `-1.2921, 36.8219`, `1.2921 S 36.8219 E` or
/// `1°17'31.6"S 36°49'18.8"E`. Without letters, the latitude comes first.
#[must_use]
pub fn parse_position(text: &str) -> Option<Position> {
    let mut numbers = Vec::new();
    // The letters, each with how many numbers came before it.
    let mut letters = Vec::new();
    let mut rest = text.trim();
    while let Some(next) = rest.chars().next() {
        let length = match next {
            '0'..='9' | '.' | '-' | '−' | '+' => {
                let is_part = |c: char| c.is_ascii_digit() || c == '.';
                let end = rest[next.len_utf8()..].find(|c| !is_part(c));
                let end = end.map_or(rest.len(), |end| end + next.len_utf8());
                numbers.push(rest[..end].replace('−', "-").parse::<f64>().ok()?);
                end
            }
            'N' | 'S' | 'E' | 'W' | 'n' | 's' | 'e' | 'w' => {
                letters.push((next.to_ascii_uppercase(), numbers.len()));
                1
            }
            ',' | ';' | '°' | '\'' | '"' | '′' | '″' | '’' | '”' => next.len_utf8(),
            space if space.is_whitespace() => next.len_utf8(),
            _ => return None,
        };
        rest = &rest[length..];
    }
    let (first, second) = match letters[..] {
        [] if numbers.len().is_multiple_of(2) => numbers.split_at(numbers.len() / 2),
        // Before their numbers, or after them.
        [(_, 0), (_, middle)] => numbers.split_at(middle),
        [(_, middle), (_, end)] if end == numbers.len() => numbers.split_at(middle),
        _ => return None,
    };
    let (first, second) = (degrees(first)?, degrees(second)?);
    let signed = |degrees: f64, letter: char| match letter {
        // It would say twice which half of the Earth it is.
        _ if degrees.is_sign_negative() => None,
        'S' | 'W' => Some(-degrees),
        _ => Some(degrees),
    };
    let (latitude, longitude) = match letters[..] {
        [(a @ ('N' | 'S'), _), (b @ ('E' | 'W'), _)] => (signed(first, a)?, signed(second, b)?),
        [(a @ ('E' | 'W'), _), (b @ ('N' | 'S'), _)] => (signed(second, b)?, signed(first, a)?),
        [] => (first, second),
        _ => return None,
    };
    let is_on_earth = (-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude);
    is_on_earth.then_some(Position {
        latitude,
        longitude,
    })
}

/// Adds up degrees, and minutes and seconds if there are any.
fn degrees(parts: &[f64]) -> Option<f64> {
    let (whole, smaller) = parts.split_first()?;
    if smaller.len() > 2 || smaller.iter().any(|part| !(0.0..60.0).contains(part)) {
        return None;
    }
    let smaller = smaller
        .iter()
        .rev()
        .fold(0.0, |sum, part| (sum + part) / 60.0);
    // Also for -0, as in half a degree south.
    Some((whole.abs() + smaller).copysign(*whole))
}

#[cfg(test)]
mod tests {
    use jiff::{civil::date, tz::Offset};

    use super::*;

    #[test]
    fn finds_the_time_zone_of_a_place() {
        let name = |latitude, longitude| {
            let zone = zone_at(Position {
                latitude,
                longitude,
            })?;
            zone.iana_name().map(str::to_owned)
        };
        assert_eq!(name(13.0969, -59.6145).as_deref(), Some("America/Barbados"));
        assert_eq!(name(51.5074, 0.1278).as_deref(), Some("Europe/London"));
        // At sea.
        assert_eq!(name(13.0, -45.0).as_deref(), Some("Etc/GMT+3"));
    }

    fn place(latitude: f64, longitude: f64) -> Position {
        Position {
            latitude,
            longitude,
        }
    }

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_second(1_790_000_000 + seconds).unwrap()
    }

    fn track(points: &[(i64, f64, f64)]) -> Track {
        let points = points
            .iter()
            .map(|(seconds, latitude, longitude)| TrackPoint {
                time: at(*seconds),
                location: Location {
                    position: place(*latitude, *longitude),
                    elevation: Some(100.0),
                },
            });
        Track::new(points.collect())
    }

    fn match_at(track: &Track, seconds: i64) -> Option<Match> {
        find(track, at(seconds), &MatchOptions::default())
    }

    fn close(a: Position, b: Position) -> bool {
        distance(a, b) < 0.01
    }

    #[test]
    fn a_photo_close_to_a_point_is_placed_on_it() {
        let track = track(&[(0, 1.0, 36.0), (60, 1.1, 36.2)]);
        for (seconds, latitude) in [
            (-10, 1.0),
            (0, 1.0),
            (10, 1.0),
            (50, 1.1),
            (60, 1.1),
            (70, 1.1),
        ] {
            let found = match_at(&track, seconds).unwrap();
            assert!(found.is_exact, "{seconds}");
            assert!(
                close(
                    found.location.position,
                    place(latitude, found.location.position.longitude)
                ),
                "{seconds}"
            );
        }
        assert_eq!(match_at(&track, 52).unwrap().away.as_secs(), 8);
        assert_eq!(match_at(&track, -11), None);
        assert_eq!(match_at(&track, 71), None);
        assert_eq!(match_at(&Track::default(), 0), None);
    }

    #[test]
    fn a_photo_between_two_points_is_placed_in_proportion() {
        let track = track(&[(0, 1.0, 36.0), (100, 1.1, 36.2)]);
        let found = match_at(&track, 25).unwrap();
        assert!(!found.is_exact);
        assert_eq!(found.away.as_secs(), 25);
        assert!(close(found.location.position, place(1.025, 36.05)));
        assert_eq!(found.location.elevation, Some(100.0));

        // It never moves backwards, or past either end.
        let latitudes: Vec<_> = (11..90)
            .map(|seconds| {
                match_at(&track, seconds)
                    .unwrap()
                    .location
                    .position
                    .latitude
            })
            .collect();
        assert!(latitudes.is_sorted());
        assert!(
            latitudes
                .iter()
                .all(|latitude| (1.0..=1.1).contains(latitude))
        );
    }

    #[test]
    fn a_long_gap_only_matters_after_moving() {
        // The second point is about 50 m from the first, and the third is far away.
        let track = track(&[(0, 0.0, 36.0), (3600, 0.000_45, 36.0), (7200, 1.0, 36.0)]);
        assert!(match_at(&track, 1800).is_some());
        assert_eq!(match_at(&track, 5400), None);
    }

    #[test]
    fn crosses_the_line_where_the_longitude_jumps() {
        let track = track(&[(0, 0.0, 179.9), (100, 0.0, -179.7)]);
        let found = match_at(&track, 50).unwrap().location.position;
        assert!(close(found, place(0.0, -179.9)), "{found:?}");
    }

    #[test]
    fn measures_distances() {
        let (nairobi, naivasha) = (place(-1.2864, 36.8172), place(-0.7167, 36.4333));
        let kilometres = distance(nairobi, naivasha) / 1000.0;
        assert!((76.0..77.0).contains(&kilometres), "{kilometres}");
        assert!(distance(nairobi, nairobi) < 0.001);
    }

    #[test]
    fn works_out_the_moment_a_photo_was_taken() {
        let nairobi = TimeZone::fixed(Offset::from_seconds(3 * 3600).unwrap());
        let mut taken = Taken {
            time: Some(date(2026, 10, 11).at(9, 42, 17, 0)),
            offset: None,
        };
        let fast = SignedDuration::from_secs(-37);
        let expected = "2026-10-11T06:41:40Z".parse().unwrap();
        assert_eq!(moment(taken, &nairobi, fast), Some(expected));
        // What the photo says goes first.
        taken.offset = Some(Offset::UTC);
        let expected = "2026-10-11T09:42:17Z".parse().unwrap();
        assert_eq!(
            moment(taken, &nairobi, SignedDuration::ZERO),
            Some(expected)
        );
        assert_eq!(moment(Taken::default(), &nairobi, fast), None);
    }

    #[test]
    fn finds_the_clock_offset_from_a_place() {
        // There and back again.
        let track = track(&[(0, 0.0, 36.0), (100, 0.01, 36.0), (200, 0.0, 36.0)]);
        let offset = |seconds, place| {
            clock_offset(&track, at(seconds), place, &MatchOptions::default())
                .map(|offset| offset.as_secs())
        };
        // Beside the middle of the first half, which it passed after 50 and 150 seconds.
        let beside = place(0.005, 36.000_1);
        assert_eq!(offset(87, beside), Some(-37));
        assert_eq!(offset(140, beside), Some(10));
        assert_eq!(offset(50, place(0.005, 36.1)), None);
    }

    #[test]
    fn reads_coordinates_in_many_forms() {
        let expected = place(-1.2921, 36.8219);
        for text in [
            "-1.2921, 36.8219",
            "−1.2921 36.8219",
            " -1.2921,36.8219° ",
            "1.2921 S 36.8219 E",
            "S 1.2921, E 36.8219",
            "36.8219E, 1.2921S",
            "1°17'31.56\"S 36°49'18.84\"E",
            "-1° 17′ 31.56″, 36° 49′ 18.84″",
            "1 17.526 s 36 49.314 e",
        ] {
            let found = parse_position(text);
            assert!(
                found.is_some_and(|found| close(found, expected)),
                "{text}: {found:?}"
            );
        }
        for text in [
            "",
            "36.3",
            "1, 2, 3",
            "91, 0",
            "0, 181",
            "-1 S 2 E",
            "1 N 2 S",
            "1 N 2",
            "1°70', 2°0'",
            "Nairobi",
            "1-2-3, 4",
            "--1, 2",
            "1, 2 E N",
        ] {
            assert_eq!(parse_position(text), None, "{text}");
        }
    }
}
