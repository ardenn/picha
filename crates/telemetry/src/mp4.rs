//! Finding the telemetry in an MP4.
//!
//! An MP4 is a tree of boxes: a size, a name of four letters, and then either data or more boxes. `moov` is the index,
//! with a `trak` for the video, one for the sound, and so on. The packets of all tracks are mixed together in `mdat`,
//! which can be many gigabytes, so it is skipped.

use std::{
    io::{self, Read, Seek, SeekFrom},
    iter,
    time::Duration,
};

/// The most that is read of one box. The index of an hour of video has boxes of around 1 MB.
const MAX_CONTENTS: u64 = 64 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Mp4Error {
    #[error("could not read the video")]
    Read(#[from] io::Error),
    #[error("the video has no telemetry")]
    NoTelemetry,
    /// Also for files that aren't MP4s at all.
    #[error("not a valid MP4: {0}")]
    Invalid(&'static str),
}

/// Where one piece of telemetry is in the file, and which part of the video it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet {
    /// In bytes from the start of the file.
    pub position: u64,
    pub size: u32,
    /// From the start of the video.
    pub start: Duration,
    pub duration: Duration,
}

impl Packet {
    /// Reads its contents, for [`gpmf::read_items`](crate::gpmf::read_items).
    ///
    /// # Errors
    ///
    /// Returns an error if the file can't be read.
    pub fn read(&self, file: &mut (impl Read + Seek)) -> io::Result<Vec<u8>> {
        file.seek(SeekFrom::Start(self.position))?;
        let mut contents = vec![0; self.size as usize];
        file.read_exact(&mut contents)?;
        Ok(contents)
    }
}

/// Finds the packets of the telemetry track, in the order they were recorded.
///
/// # Errors
///
/// Returns an error if the file can't be read, isn't a complete MP4, or has no telemetry.
pub fn find_packets(file: &mut (impl Read + Seek)) -> Result<Vec<Packet>, Mp4Error> {
    let length = file.seek(SeekFrom::End(0))?;
    let whole = Span {
        start: 0,
        end: length,
    };
    // The camera writes it last, so a recording that was cut short has none.
    let index = find_box(file, whole, *b"moov")?.ok_or(Mp4Error::Invalid("it has no index"))?;
    for (name, track) in read_boxes(file, index)? {
        if name == *b"trak"
            && let Some(tables) = find_telemetry(file, track)?
        {
            return tables.packets(length);
        }
    }
    Err(Mp4Error::NoTelemetry)
}

/// The contents of a box, without its size and name.
#[derive(Debug, Clone, Copy)]
struct Span {
    start: u64,
    end: u64,
}

/// Lists the boxes directly inside `parent`, reading only their sizes and names.
fn read_boxes(
    file: &mut (impl Read + Seek),
    parent: Span,
) -> Result<Vec<([u8; 4], Span)>, Mp4Error> {
    let mut boxes = Vec::new();
    let mut position = parent.start;
    // Anything shorter than a size and a name is padding.
    while parent.end - position >= 8 {
        file.seek(SeekFrom::Start(position))?;
        let short_size = u32::from_be_bytes(read_array(file)?);
        let name = read_array(file)?;
        let (header, size) = match short_size {
            // It goes on to the end.
            0 => (8, parent.end - position),
            // The size doesn't fit in 32 bits, and comes after the name.
            1 => (16, u64::from_be_bytes(read_array(file)?)),
            size => (8, size.into()),
        };
        let end = position
            .checked_add(size)
            .filter(|&end| size >= header && end <= parent.end)
            .ok_or(Mp4Error::Invalid("a box has an impossible size"))?;
        let start = position + header;
        boxes.push((name, Span { start, end }));
        position = end;
    }
    Ok(boxes)
}

fn read_array<const N: usize>(file: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// Finds the first box with this name directly inside `parent`.
fn find_box(
    file: &mut (impl Read + Seek),
    parent: Span,
    name: [u8; 4],
) -> Result<Option<Span>, Mp4Error> {
    let boxes = read_boxes(file, parent)?;
    let found = boxes.into_iter().find(|(other, _)| *other == name);
    Ok(found.map(|(_, span)| span))
}

fn read_contents(file: &mut (impl Read + Seek), span: Span) -> Result<Vec<u8>, Mp4Error> {
    let size = span.end - span.start;
    if size > MAX_CONTENTS {
        return Err(Mp4Error::Invalid("its index is too large"));
    }
    file.seek(SeekFrom::Start(span.start))?;
    let mut contents = Vec::new();
    file.take(size).read_to_end(&mut contents)?;
    Ok(contents)
}

/// Reads the tables of a track, or returns `None` if it isn't telemetry.
fn find_telemetry(file: &mut (impl Read + Seek), track: Span) -> Result<Option<Tables>, Mp4Error> {
    let Some(media) = find_box(file, track, *b"mdia")? else {
        return Ok(None);
    };
    let Some(information) = find_box(file, media, *b"minf")? else {
        return Ok(None);
    };
    let Some(tables) = find_box(file, information, *b"stbl")? else {
        return Ok(None);
    };
    let Some(format) = find_box(file, tables, *b"stsd")? else {
        return Ok(None);
    };
    // After a version, a count, and the size of the first format comes its name.
    if read_contents(file, format)?.get(12..16) != Some(b"gpmd") {
        return Ok(None);
    }

    let mut read = |parent, name| {
        let span = find_box(file, parent, name)?.ok_or(Mp4Error::Invalid("a table is missing"))?;
        read_contents(file, span)
    };
    let header = read(media, *b"mdhd")?;
    let durations = read(tables, *b"stts")?;
    let chunks = read(tables, *b"stsc")?;
    let sizes = read(tables, *b"stsz")?;
    // A file has one or the other, depending on whether it is larger than 4 GB.
    let positions = match find_box(file, tables, *b"stco")? {
        Some(span) => Positions::Short(read_contents(file, span)?),
        None => match find_box(file, tables, *b"co64")? {
            Some(span) => Positions::Long(read_contents(file, span)?),
            None => return Err(Mp4Error::Invalid("a table is missing")),
        },
    };
    Ok(Some(Tables {
        header,
        durations,
        chunks,
        sizes,
        positions,
    }))
}

/// The tables that say where the packets of a track are, as they are in the file.
///
/// Packets are stored in chunks, with no gaps between those of the same chunk.
struct Tables {
    /// `mdhd`, with the length of a tick, which all times are counted in.
    header: Vec<u8>,
    /// `stts`: a number of packets, and how long each of them lasts.
    durations: Vec<u8>,
    /// `stsc`: the first chunk it is about, counted from 1, how many packets each has, and their format. It holds until
    /// the first chunk of the next entry.
    chunks: Vec<u8>,
    /// `stsz`, the size of each packet.
    sizes: Vec<u8>,
    positions: Positions,
}

/// Where each chunk starts.
enum Positions {
    /// `stco`, in 32 bits.
    Short(Vec<u8>),
    /// `co64`, in 64 bits.
    Long(Vec<u8>),
}

impl Tables {
    fn packets(&self, length: u64) -> Result<Vec<Packet>, Mp4Error> {
        let ticks_per_second = self.ticks_per_second()?;
        let chunks: Vec<[u32; 3]> = entries(&self.chunks)?
            .iter()
            .map(|entry| entry.map(u32::from_be_bytes))
            .collect();
        let mut sizes = self.sizes(length)?.into_iter();
        let mut durations = entries(&self.durations)?.iter().flat_map(|entry| {
            let [count, duration] = entry.map(u32::from_be_bytes);
            iter::repeat_n(duration, count as usize)
        });

        let mut packets = Vec::new();
        // Counted in ticks, as rounding each duration would add up over thousands of packets.
        let mut ticks = 0;
        for (chunk, mut position) in (1..).zip(self.positions.read()?) {
            let after = chunks.partition_point(|[first, ..]| *first <= chunk);
            let Some([_, count, _]) = after.checked_sub(1).and_then(|entry| chunks.get(entry))
            else {
                return Err(Mp4Error::Invalid("a chunk has no number of packets"));
            };
            for size in sizes.by_ref().take(*count as usize) {
                let end = position
                    .checked_add(size.into())
                    .filter(|&end| end <= length)
                    .ok_or(Mp4Error::Invalid("a packet is outside the file"))?;
                let duration = durations
                    .next()
                    .ok_or(Mp4Error::Invalid("a packet has no duration"))?;
                let start = to_duration(ticks, ticks_per_second);
                ticks += u64::from(duration);
                packets.push(Packet {
                    position,
                    size,
                    start,
                    duration: to_duration(ticks, ticks_per_second).saturating_sub(start),
                });
                position = end;
            }
        }
        if sizes.next().is_some() {
            return Err(Mp4Error::Invalid("a packet has no position"));
        }
        Ok(packets)
    }

    fn ticks_per_second(&self) -> Result<u32, Mp4Error> {
        // The two dates before it have 64 bits each in version 1, and 32 in version 0.
        let position = if self.header.first() == Some(&1) {
            20
        } else {
            12
        };
        try_number(&self.header, position)
            .filter(|&ticks| ticks > 0)
            .ok_or(Mp4Error::Invalid("the telemetry has no unit of time"))
    }

    fn sizes(&self, length: u64) -> Result<Vec<u32>, Mp4Error> {
        // If all packets have the same size, it is here, and there is no list.
        let shared = try_number(&self.sizes, 4).ok_or(CUT_SHORT)?;
        if shared == 0 {
            // The count is one number further along than in the other tables.
            let sizes = entries(&self.sizes[4..])?;
            return Ok(sizes
                .iter()
                .map(|&[size]| u32::from_be_bytes(size))
                .collect());
        }
        let count = try_number(&self.sizes, 8).ok_or(CUT_SHORT)?;
        if u64::from(shared) * u64::from(count) > length {
            return Err(Mp4Error::Invalid("its packets are larger than the file"));
        }
        Ok(vec![shared; count as usize])
    }
}

impl Positions {
    fn read(&self) -> Result<Vec<u64>, Mp4Error> {
        Ok(match self {
            Self::Short(table) => entries(table)?
                .iter()
                .map(|&[position]| u32::from_be_bytes(position).into())
                .collect(),
            Self::Long(table) => entries(table)?
                .iter()
                .map(|entry| {
                    let [high, low] = entry.map(u32::from_be_bytes);
                    u64::from(high) << 32 | u64::from(low)
                })
                .collect(),
        })
    }
}

const CUT_SHORT: Mp4Error = Mp4Error::Invalid("a table is cut short");

/// The entries of a table, of `N` numbers each. They come after a version and a count, of 4 bytes each.
///
/// The numbers are still bytes, as they are in the file, so nothing is copied.
fn entries<const N: usize>(table: &[u8]) -> Result<&[[[u8; 4]; N]], Mp4Error> {
    let count = try_number(table, 4).ok_or(CUT_SHORT)?;
    let (numbers, _) = table[8..].as_chunks();
    let (entries, _) = numbers.as_chunks();
    entries.get(..count as usize).ok_or(CUT_SHORT)
}

fn try_number(bytes: &[u8], position: usize) -> Option<u32> {
    let bytes = bytes.get(position..)?.first_chunk()?;
    Some(u32::from_be_bytes(*bytes))
}

fn to_duration(ticks: u64, per_second: u32) -> Duration {
    let per_second = u64::from(per_second);
    let nanoseconds = ticks % per_second * 1_000_000_000 / per_second;
    Duration::from_secs(ticks / per_second) + Duration::from_nanos(nanoseconds)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn make_box(name: [u8; 4], contents: &[u8]) -> Vec<u8> {
        let size = u32::try_from(contents.len() + 8).unwrap();
        [&size.to_be_bytes(), &name, contents].concat()
    }

    /// A box with nothing but numbers of 32 bits.
    fn make_table(name: [u8; 4], numbers: &[u32]) -> Vec<u8> {
        let bytes: Vec<u8> = numbers.iter().flat_map(|n| n.to_be_bytes()).collect();
        make_box(name, &bytes)
    }

    fn make_track(format: [u8; 4], tables: &[Vec<u8>]) -> Vec<u8> {
        let format = make_table(*b"stsd", &[0, 1, 16, u32::from_be_bytes(format)]);
        let tables = make_box(*b"stbl", &[format, tables.concat()].concat());
        // 1000 ticks a second.
        let header = make_table(*b"mdhd", &[0, 0, 0, 1000, 0, 0]);
        let media = [header, make_box(*b"minf", &tables)].concat();
        make_box(*b"trak", &make_box(*b"mdia", &media))
    }

    /// A video with 1000 bytes of packets before its index.
    fn make_video(tracks: &[Vec<u8>]) -> Vec<u8> {
        let packets = make_box(*b"mdat", &[0; 1000]);
        [packets, make_box(*b"moov", &tracks.concat())].concat()
    }

    fn find(video: Vec<u8>) -> Result<Vec<Packet>, Mp4Error> {
        find_packets(&mut Cursor::new(video))
    }

    fn packet(position: u64, size: u32, start: u64, duration: u64) -> Packet {
        Packet {
            position,
            size,
            start: Duration::from_millis(start),
            duration: Duration::from_millis(duration),
        }
    }

    /// Three packets, with one to a chunk.
    fn tables() -> [Vec<u8>; 4] {
        [
            make_table(*b"stts", &[0, 2, 2, 1001, 1, 500]),
            make_table(*b"stsc", &[0, 1, 1, 1, 1]),
            make_table(*b"stsz", &[0, 0, 3, 10, 20, 30]),
            make_table(*b"stco", &[0, 3, 100, 200, 300]),
        ]
    }

    #[test]
    fn finds_the_telemetry_among_other_tracks() {
        let video = make_video(&[make_track(*b"hvc1", &[]), make_track(*b"gpmd", &tables())]);
        let expected = [
            packet(100, 10, 0, 1001),
            packet(200, 20, 1001, 1001),
            packet(300, 30, 2002, 500),
        ];
        assert_eq!(find(video).unwrap(), expected);
    }

    #[test]
    fn reads_chunks_with_several_packets() {
        let [durations, _, _, _] = tables();
        let chunks = make_table(*b"stsc", &[0, 2, 1, 2, 1, 2, 1, 1]);
        let sizes = make_table(*b"stsz", &[0, 10, 3]);
        let positions = make_table(*b"co64", &[0, 2, 0, 100, 0, 200]);
        let video = make_video(&[make_track(*b"gpmd", &[durations, chunks, sizes, positions])]);
        let positions: Vec<u64> = find(video).unwrap().iter().map(|p| p.position).collect();
        assert_eq!(positions, [100, 110, 200]);
    }

    #[test]
    fn reads_boxes_with_a_64_bit_size() {
        let track = make_track(*b"gpmd", &tables());
        let mut video = [1_u32.to_be_bytes(), *b"mdat"].concat();
        video.extend(1016_u64.to_be_bytes());
        video.extend([0; 1000]);
        video.extend(make_box(*b"moov", &track));
        assert_eq!(find(video).unwrap().len(), 3);
    }

    #[test]
    fn rounding_does_not_add_up() {
        // A third of a second, 30,000 times.
        assert_eq!(to_duration(30_000, 3), Duration::from_secs(10_000));
        assert_eq!(to_duration(1, 3), Duration::from_nanos(333_333_333));
    }

    #[test]
    fn tells_a_video_without_telemetry_from_a_broken_one() {
        let without = make_video(&[make_track(*b"hvc1", &[])]);
        assert!(matches!(find(without), Err(Mp4Error::NoTelemetry)));
        let unfinished = make_box(*b"mdat", &[0; 1000]);
        assert!(matches!(find(unfinished), Err(Mp4Error::Invalid(_))));
        let text = b"This is not a video at all.".to_vec();
        assert!(matches!(find(text), Err(Mp4Error::Invalid(_))));
    }

    #[test]
    fn rejects_a_packet_outside_the_file() {
        let [durations, chunks, sizes, _] = tables();
        let positions = make_table(*b"stco", &[0, 3, 100, 200, 1_000_000]);
        let video = make_video(&[make_track(*b"gpmd", &[durations, chunks, sizes, positions])]);
        assert!(matches!(find(video), Err(Mp4Error::Invalid(_))));
    }

    #[test]
    fn survives_damage_anywhere() {
        let video = make_video(&[make_track(*b"gpmd", &tables())]);
        for position in (0..8).chain(1008..video.len()) {
            for value in [0, 1, 0x7f, 0xff] {
                let mut damaged = video.clone();
                damaged[position] = value;
                // An error or a wrong result are both fine, but not a panic.
                let _ = find(damaged);
            }
        }
        for length in 0..video.len() {
            assert!(find(video[..length].to_vec()).is_err());
        }
    }
}
