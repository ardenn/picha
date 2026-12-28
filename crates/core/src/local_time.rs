//! Showing when a photo or video was taken in the time of a place, rather than as an offset from UTC.

use jiff::{ZonedDateTime, civil::DateTime, tz::TimeZone};

use crate::{geotag, metadata::Metadata};

/// When a photo or video was taken, as people would say it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalTime {
    pub time: DateTime,
    pub clock: Clock,
}

/// Which clock a [`LocalTime`] is by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clock {
    /// The time in the place it was taken.
    There(TimeZone),
    /// The time where this computer is, as the place isn't known.
    Here(TimeZone),
    /// What the camera said, as its time zone isn't known.
    Camera,
}

/// Works out the local time, or `None` if there is no time in the metadata. `here` is the time zone of this computer.
///
/// The first call for a file with a location loads the time zones of the world, which takes a moment.
#[must_use]
pub fn local_time(metadata: &Metadata, here: &TimeZone) -> Option<LocalTime> {
    let taken = metadata.taken?;
    let moment = metadata
        .offset
        .and_then(|offset| offset.to_timestamp(taken).ok());
    let Some(moment) = moment else {
        return Some(LocalTime {
            time: taken,
            clock: Clock::Camera,
        });
    };
    let clock = match metadata.position.and_then(geotag::zone_at) {
        Some(zone) => Clock::There(zone),
        None => Clock::Here(here.clone()),
    };
    let time = |zone: &TimeZone| ZonedDateTime::new(moment, zone.clone()).datetime();
    Some(LocalTime {
        time: match &clock {
            Clock::There(zone) | Clock::Here(zone) => time(zone),
            Clock::Camera => taken,
        },
        clock,
    })
}

/// The place that a time zone is named after, such as "Buenos Aires" for `America/Argentina/Buenos_Aires`. Those at sea
/// and `UTC` aren't named after one.
#[must_use]
pub fn place(zone: &TimeZone) -> Option<String> {
    let (area, place) = zone.iana_name()?.rsplit_once('/')?;
    (area != "Etc").then(|| place.replace('_', " "))
}

#[cfg(test)]
mod tests {
    use jiff::{civil::date, tz::Offset};

    use super::*;
    use crate::metadata::Position;

    fn zone(name: &str) -> TimeZone {
        TimeZone::get(name).unwrap()
    }

    /// Filmed in Barbados by a camera that was still on another time.
    fn swim() -> Metadata {
        Metadata {
            taken: Some(date(2026, 11, 15).at(20, 35, 50, 0)),
            offset: Offset::from_seconds(3600).ok(),
            position: Some(Position {
                latitude: 13.0969,
                longitude: -59.6145,
            }),
            ..Metadata::default()
        }
    }

    #[test]
    fn prefers_the_time_of_the_place() {
        let local = local_time(&swim(), &zone("Europe/London")).unwrap();
        assert_eq!(local.time, date(2026, 11, 15).at(15, 35, 50, 0));
        assert_eq!(local.clock, Clock::There(zone("America/Barbados")));
    }

    #[test]
    fn uses_the_time_here_without_a_place() {
        let mut metadata = swim();
        metadata.position = None;
        let local = local_time(&metadata, &zone("Europe/London")).unwrap();
        assert_eq!(local.time, date(2026, 11, 15).at(19, 35, 50, 0));
        assert_eq!(local.clock, Clock::Here(zone("Europe/London")));
        // In summer, London is an hour ahead of UTC.
        metadata.taken = Some(date(2026, 7, 15).at(20, 35, 50, 0));
        let local = local_time(&metadata, &zone("Europe/London")).unwrap();
        assert_eq!(local.time, date(2026, 7, 15).at(20, 35, 50, 0));
    }

    #[test]
    fn keeps_the_time_of_a_camera_without_a_time_zone() {
        let mut metadata = swim();
        metadata.offset = None;
        let local = local_time(&metadata, &zone("Europe/London")).unwrap();
        assert_eq!(Some(local.time), metadata.taken);
        assert_eq!(local.clock, Clock::Camera);
        metadata.taken = None;
        assert_eq!(local_time(&metadata, &zone("Europe/London")), None);
    }

    #[test]
    fn names_the_place_of_a_time_zone() {
        let name = |name| place(&zone(name));
        assert_eq!(name("America/Barbados").as_deref(), Some("Barbados"));
        assert_eq!(
            name("America/Argentina/Buenos_Aires").as_deref(),
            Some("Buenos Aires")
        );
        assert_eq!(name("Etc/GMT+3"), None);
        assert_eq!(place(&TimeZone::UTC), None);
    }
}
