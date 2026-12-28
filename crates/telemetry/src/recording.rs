//! Turning telemetry into places and sensor readings.

use std::{
    fs::File,
    io::{Read, Seek},
    iter,
    path::Path,
    time::Duration,
};

use jiff::{SignedDuration, Timestamp, civil::DateTime, tz::TimeZone};

use crate::{
    gpmf::{Damaged, Items, read_items},
    mp4::{Mp4Error, Packet, find_packets},
    track,
};

/// The dates of GPS points are counted in days from 1 January 2000.
const YEAR_2000: Timestamp = Timestamp::constant(946_684_800, 0);
/// With a dilution of precision above this, a place can be off by a lot. This is common just after the GPS was lost,
/// such as in a tunnel, when the speed can be wrong by hundreds of km/h as well.
const MAX_DILUTION: f64 = 5.0;

/// What the sensors recorded during a video.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Recording {
    /// Such as `HERO13 Black`.
    pub camera: Option<String>,
    pub duration: Duration,
    /// Including those where the camera wasn't sure where it was, see [`GpsPoint::is_reliable`].
    pub gps: Vec<GpsPoint>,
    /// In m/s², with gravity.
    pub acceleration: Vec<Reading>,
    /// In radians per second.
    pub rotation: Vec<Reading>,
    /// How many packets could only be read in part.
    pub damaged_packets: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpsPoint {
    /// From the start of the video.
    pub video_time: Duration,
    /// By the clock of the GPS satellites, not that of the camera.
    pub time: Timestamp,
    /// In degrees.
    pub latitude: f64,
    pub longitude: f64,
    /// In metres. Above sea level for recent cameras, but above the ellipsoid of WGS 84 for older ones, which can be
    /// tens of metres different.
    pub altitude: f64,
    /// Over the ground, in m/s. It can jump for a moment, even in reliable points, but not in [`Recording::stretches`].
    pub speed: f64,
    /// The same, but with going up and down.
    pub speed_3d: f64,
    /// How much worse the position is because of where the satellites are. 1 is ideal, and 99.99 means unknown.
    pub dilution: f64,
    pub fix: Fix,
}

/// Whether the GPS knew where it was.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Fix {
    /// The point has the last known place, or zeros.
    #[default]
    None,
    /// Without the altitude.
    TwoD,
    ThreeD,
}

/// What a sensor measured along three axes, at one moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    /// From the start of the video.
    pub video_time: Duration,
    /// In the order of the file. Which axis is which, and which way it points, differs between cameras.
    pub axes: [f64; 3],
}

impl GpsPoint {
    #[must_use]
    pub fn is_reliable(&self) -> bool {
        self.fix == Fix::ThreeD && self.dilution <= MAX_DILUTION
    }
}

impl Reading {
    /// The strength in whatever direction it is.
    #[must_use]
    pub fn magnitude(&self) -> f64 {
        self.axes.iter().map(|axis| axis * axis).sum::<f64>().sqrt()
    }
}

impl From<f64> for Fix {
    fn from(number: f64) -> Self {
        match number {
            2.0 => Self::TwoD,
            3.0 => Self::ThreeD,
            _ => Self::None,
        }
    }
}

impl Recording {
    /// Reads the telemetry of a single video.
    ///
    /// # Errors
    ///
    /// Returns an error if the file can't be read, isn't a complete MP4, or has no telemetry.
    pub fn open(path: &Path) -> Result<Self, Mp4Error> {
        Self::read(&mut File::open(path)?)
    }

    /// Like [`Recording::open`], for a file that is already open.
    ///
    /// # Errors
    ///
    /// The same as for [`Recording::open`].
    pub fn read(file: &mut (impl Read + Seek)) -> Result<Self, Mp4Error> {
        let mut recording = Self::default();
        for packet in find_packets(file)? {
            let contents = packet.read(file)?;
            if recording.add_packet(&packet, &contents).is_err() {
                recording.damaged_packets += 1;
            }
            recording.duration = packet.start + packet.duration;
        }
        Ok(recording)
    }

    /// Adds the next chapter of the same recording.
    pub fn append(&mut self, next: Self) {
        let start = self.duration;
        let gps = next.gps.into_iter().map(|point| GpsPoint {
            video_time: start + point.video_time,
            ..point
        });
        self.gps.extend(gps);
        let shift = |reading: Reading| Reading {
            video_time: start + reading.video_time,
            ..reading
        };
        self.acceleration
            .extend(next.acceleration.into_iter().map(shift));
        self.rotation.extend(next.rotation.into_iter().map(shift));
        self.duration += next.duration;
        self.damaged_packets += next.damaged_packets;
        self.camera = self.camera.take().or(next.camera);
    }

    /// Where it went, in stretches with nothing in between. Leaves out unreliable points, and also those that don't agree
    /// with the ones around them.
    #[must_use]
    pub fn stretches(&self) -> Vec<Vec<GpsPoint>> {
        track::stretches(self.gps.iter().filter(|point| point.is_reliable()))
    }

    /// Adds what is in a packet. If it is damaged, everything before the damage is kept.
    fn add_packet(&mut self, packet: &Packet, contents: &[u8]) -> Result<(), Damaged> {
        for device in read_items(contents) {
            for item in device?.children() {
                let item = item?;
                match &item.name {
                    b"DVNM" if self.camera.is_none() => self.camera = item.text(),
                    b"STRM" => self.add_stream(packet, item.children())?,
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Adds the values of one sensor. Sensors that aren't known are skipped.
    fn add_stream(&mut self, packet: &Packet, items: Items) -> Result<(), Damaged> {
        let mut types = String::new();
        let mut scale = Vec::new();
        // Older cameras give these once for a whole packet.
        let mut fix = Fix::None;
        let mut dilution = 99.99;
        let mut start = None;
        for item in items {
            let item = item?;
            let read_rows = || item.rows(&types).unwrap_or_default();
            let number = || Some(*read_rows().first()?.first()?);
            match &item.name {
                b"TYPE" => types = item.text().unwrap_or_default(),
                b"SCAL" => scale = read_rows().concat(),
                b"GPSF" => fix = number().map_or(Fix::None, Fix::from),
                b"GPSP" => dilution = number().map_or(dilution, |number| number / 100.0),
                b"GPSU" => start = item.text().and_then(|text| parse_time(&text)),
                b"GPS9" => {
                    let rows = spread(packet, scaled(read_rows(), &scale));
                    let points = rows.filter_map(|(time, row)| read_gps9(time, &row));
                    self.gps.extend(points);
                }
                b"GPS5" => {
                    let Some(start) = start else { continue };
                    let rows = spread(packet, scaled(read_rows(), &scale));
                    let points = rows.filter_map(|(video_time, row)| {
                        let [latitude, longitude, altitude, speed, speed_3d] = row[..] else {
                            return None;
                        };
                        let since = video_time.saturating_sub(packet.start);
                        Some(GpsPoint {
                            video_time,
                            time: start.checked_add(since).ok()?,
                            latitude,
                            longitude,
                            altitude,
                            speed,
                            speed_3d,
                            dilution,
                            fix,
                        })
                    });
                    self.gps.extend(points.filter(is_on_earth));
                }
                b"ACCL" => {
                    let rows = spread(packet, scaled(read_rows(), &scale));
                    self.acceleration.extend(rows.filter_map(read_axes));
                }
                b"GYRO" => {
                    let rows = spread(packet, scaled(read_rows(), &scale));
                    self.rotation.extend(rows.filter_map(read_axes));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

/// Divides each number by its scale. There is one for each column, or one for all.
fn scaled(mut rows: Vec<Vec<f64>>, scale: &[f64]) -> Vec<Vec<f64>> {
    for row in &mut rows {
        match scale {
            [] => {}
            [shared] => row.iter_mut().for_each(|number| *number /= shared),
            _ => iter::zip(row, scale).for_each(|(number, scale)| *number /= scale),
        }
    }
    rows
}

/// Gives each row its time in the video. A packet only has a start and a duration, so they are spread evenly over it.
fn spread(packet: &Packet, rows: Vec<Vec<f64>>) -> impl Iterator<Item = (Duration, Vec<f64>)> {
    let Packet {
        start, duration, ..
    } = *packet;
    // There are at most 65,535 rows, as their count has 16 bits.
    let count = u32::try_from(rows.len()).unwrap_or(u32::MAX);
    iter::zip(0.., rows).map(move |(index, row)| (start + duration * index / count, row))
}

fn read_gps9(video_time: Duration, row: &[f64]) -> Option<GpsPoint> {
    let &[
        latitude,
        longitude,
        altitude,
        speed,
        speed_3d,
        days,
        seconds,
        dilution,
        fix,
    ] = row
    else {
        return None;
    };
    // Rounded, as the time is in whole milliseconds, but the seconds have been divided.
    #[expect(clippy::cast_possible_truncation)]
    let milliseconds = ((days * 86_400.0 + seconds) * 1000.0).round() as i64;
    let since = SignedDuration::from_millis(milliseconds);
    let point = GpsPoint {
        video_time,
        time: YEAR_2000.checked_add(since).ok()?,
        latitude,
        longitude,
        altitude,
        speed,
        speed_3d,
        dilution,
        fix: Fix::from(fix),
    };
    is_on_earth(&point).then_some(point)
}

/// False for damaged points, which would otherwise break the files they are written to.
fn is_on_earth(point: &GpsPoint) -> bool {
    let rest = [point.altitude, point.speed, point.speed_3d, point.dilution];
    (-90.0..=90.0).contains(&point.latitude)
        && (-180.0..=180.0).contains(&point.longitude)
        && rest.iter().all(|number| number.is_finite())
}

fn read_axes((video_time, row): (Duration, Vec<f64>)) -> Option<Reading> {
    let axes: [f64; 3] = row.try_into().ok()?;
    let is_valid = axes.iter().all(|axis| axis.is_finite());
    is_valid.then_some(Reading { video_time, axes })
}

/// Reads a time such as `170417173103.985`, for 17 April 2017 at 17:31:03.985 in UTC.
fn parse_time(text: &str) -> Option<Timestamp> {
    let time = DateTime::strptime("%y%m%d%H%M%S%.f", text).ok()?;
    TimeZone::UTC.to_timestamp(time).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpmf::make_item;

    const PACKET: Packet = Packet {
        position: 0,
        size: 0,
        start: Duration::from_secs(10),
        duration: Duration::from_secs(1),
    };

    fn bytes(numbers: &[i32]) -> Vec<u8> {
        numbers.iter().flat_map(|n| n.to_be_bytes()).collect()
    }

    /// Reads one packet with a single stream.
    fn read(items: &[Vec<u8>]) -> Recording {
        let name = make_item(*b"DVNM", b'c', 1, b"HERO13 Black");
        let stream = make_item(*b"STRM", 0, 1, &items.concat());
        let packet = make_item(*b"DEVC", 0, 1, &[name, stream].concat());
        let mut recording = Recording::default();
        recording.add_packet(&PACKET, &packet).unwrap();
        recording
    }

    /// Two points in Nairobi, the second without a fix.
    fn gps9() -> Vec<Vec<u8>> {
        let point = |seconds, fix: u8| {
            let place = [-12_864_000, 368_172_000, 1_795_000, 5000, 510];
            let mut row = bytes(&[&place[..], &[9500, seconds]].concat());
            row.extend([0, 150, 0, fix]);
            row
        };
        let scale = [10_000_000, 10_000_000, 1000, 1000, 100, 1, 1000, 100, 1];
        vec![
            make_item(*b"TYPE", b'c', 1, b"lllllllSS"),
            make_item(*b"SCAL", b'l', 4, &bytes(&scale)),
            make_item(
                *b"GPS9",
                b'?',
                32,
                &[point(43_200_100, 3), point(43_200_200, 0)].concat(),
            ),
        ]
    }

    #[test]
    fn reads_the_gps_of_recent_cameras() {
        let recording = read(&gps9());
        assert_eq!(recording.camera.as_deref(), Some("HERO13 Black"));
        let expected = GpsPoint {
            video_time: Duration::from_secs(10),
            time: "2026-01-04T12:00:00.1Z".parse().unwrap(),
            latitude: -1.2864,
            longitude: 36.8172,
            altitude: 1795.0,
            speed: 5.0,
            speed_3d: 5.1,
            dilution: 1.5,
            fix: Fix::ThreeD,
        };
        assert_eq!(recording.gps[0], expected);
        assert_eq!(recording.gps[1].video_time, Duration::from_millis(10_500));
        let reliable: Vec<bool> = recording.gps.iter().map(GpsPoint::is_reliable).collect();
        assert_eq!(reliable, [true, false]);
    }

    #[test]
    fn a_poor_position_is_not_reliable() {
        let mut point = read(&gps9()).gps[0];
        point.dilution = 5.0;
        assert!(point.is_reliable());
        point.dilution = 5.01;
        assert!(!point.is_reliable());
    }

    #[test]
    fn reads_the_gps_of_older_cameras() {
        let row = [331_264_974, -1_173_273_584, -20_054, 726, 700];
        let recording = read(&[
            make_item(*b"GPSF", b'L', 4, &bytes(&[3])),
            make_item(*b"GPSU", b'U', 16, b"170417173103.985"),
            make_item(*b"GPSP", b'S', 2, &606_u16.to_be_bytes()),
            make_item(
                *b"SCAL",
                b'l',
                4,
                &bytes(&[10_000_000, 10_000_000, 1000, 1000, 100]),
            ),
            make_item(*b"GPS5", b'l', 20, &bytes(&[row, row].concat())),
        ]);
        let [first, second] = recording.gps[..] else {
            panic!("{recording:?}");
        };
        let time = |text: &str| -> Timestamp { text.parse().unwrap() };
        assert_eq!(first.time, time("2017-04-17T17:31:03.985Z"));
        assert_eq!(second.time, time("2017-04-17T17:31:04.485Z"));
        assert_eq!((first.fix, first.dilution), (Fix::ThreeD, 6.06));
        assert_eq!((first.latitude, first.altitude), (33.126_497_4, -20.054));
    }

    #[test]
    fn reads_sensors_with_one_scale_for_all_axes() {
        let recording = read(&[
            make_item(*b"SCAL", b's', 2, &100_i16.to_be_bytes()),
            make_item(*b"ACCL", b's', 6, &[1, 0x2c, 0, 0, 1, 0x90]),
        ]);
        let [reading] = recording.acceleration[..] else {
            panic!("{recording:?}");
        };
        assert_eq!(reading.axes.map(|axis| axis.to_string()), ["3", "0", "4"]);
        assert!((reading.magnitude() - 5.0).abs() < 1e-9);
        assert_eq!(recording.rotation, []);
    }

    #[test]
    fn leaves_out_impossible_values() {
        let mut stream = gps9();
        stream[1] = make_item(*b"SCAL", b'l', 4, &bytes(&[0; 9]));
        assert_eq!(read(&stream).gps, []);
        stream[1] = make_item(*b"SCAL", b'l', 4, &bytes(&[1; 9]));
        assert_eq!(read(&stream).gps, []);
    }

    #[test]
    fn joins_chapters() {
        let mut recording = read(&gps9());
        recording.duration = Duration::from_mins(1);
        recording.append(recording.clone());
        assert_eq!(recording.duration, Duration::from_mins(2));
        let times: Vec<u128> = recording
            .gps
            .iter()
            .map(|point| point.video_time.as_millis())
            .collect();
        assert_eq!(times, [10_000, 10_500, 70_000, 70_500]);
    }
}
