//! Reading GPMF, the format of a GoPro's telemetry.
//!
//! A packet is a tree of items. Each has a name of four letters, a type, and rows of data. `DEVC` is a camera, and has
//! a `STRM` for each sensor. In there, the last item has the values, and those before it describe them, such as `STNM`
//! with a name and `SCAL` with what to divide by.
//!
//! The format is described at <https://github.com/gopro/gpmf-parser>.

use std::iter;

/// An item says it is longer than what it is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the telemetry is damaged")]
pub struct Damaged;

/// One item of a packet, which it borrows its data from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Item<'a> {
    pub name: [u8; 4],
    /// A letter for the type of its numbers, `?` if they are of several types, or 0 if there are more items inside.
    kind: u8,
    /// In bytes.
    row_size: u8,
    /// All rows, without the padding after them.
    data: &'a [u8],
}

/// Reads the items of a packet one by one, without those inside them.
#[must_use]
pub fn read_items(packet: &[u8]) -> Items<'_> {
    Items { rest: packet }
}

/// Goes through items that follow one another. It stops after the first that is damaged, as there is no telling where
/// the next one starts.
#[derive(Debug, Clone)]
pub struct Items<'a> {
    rest: &'a [u8],
}

impl<'a> Iterator for Items<'a> {
    type Item = Result<Item<'a>, Damaged>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.rest.is_empty() {
            return None;
        }
        let item = read_item(&mut self.rest).ok_or(Damaged);
        if item.is_err() {
            self.rest = &[];
        }
        Some(item)
    }
}

/// Takes an item from the front of `rest`, or returns `None` if it doesn't fit.
fn read_item<'a>(rest: &mut &'a [u8]) -> Option<Item<'a>> {
    let name = take(rest)?;
    let [kind, row_size] = take(rest)?;
    let rows = u16::from_be_bytes(take(rest)?);
    let size = usize::from(row_size) * usize::from(rows);
    let (data, after) = rest.split_at_checked(size)?;
    // The next item starts at a multiple of 4 bytes.
    let padding = size.next_multiple_of(4) - size;
    *rest = after.get(padding..).unwrap_or_default();
    Some(Item {
        name,
        kind,
        row_size,
        data,
    })
}

/// Takes the first `N` bytes from the front of `rest`.
fn take<const N: usize>(rest: &mut &[u8]) -> Option<[u8; N]> {
    let (first, after) = rest.split_first_chunk()?;
    *rest = after;
    Some(*first)
}

impl<'a> Item<'a> {
    /// The items inside this one. There are none if it has values instead.
    #[must_use]
    pub fn children(&self) -> Items<'a> {
        let rest = if self.kind == 0 { self.data } else { &[] };
        Items { rest }
    }

    /// Its text or date, or `None` if it has something else.
    #[must_use]
    pub fn text(&self) -> Option<String> {
        // It is in Latin-1, for the likes of "m/s²", where each byte is the number of a Unicode character.
        let text: String = self.data.iter().copied().map(char::from).collect();
        // A shorter text than there is room for has zeros after it.
        matches!(self.kind, b'c' | b'U').then(|| text.trim_end_matches('\0').to_owned())
    }

    /// Its numbers, row by row, or `None` if it has anything else.
    ///
    /// If they are of several types, `types` has a letter for each number of a row. It is the text of the `TYPE` item
    /// before this one.
    #[must_use]
    pub fn rows(&self, types: &str) -> Option<Vec<Vec<f64>>> {
        if self.row_size == 0 {
            return None;
        }
        let rows = self.data.chunks_exact(self.row_size.into());
        if self.kind == b'?' {
            rows.map(|row| read_row(row, types.bytes())).collect()
        } else {
            rows.map(|row| read_row(row, iter::repeat(self.kind)))
                .collect()
        }
    }
}

/// Reads numbers until the row is used up.
fn read_row(mut row: &[u8], mut types: impl Iterator<Item = u8>) -> Option<Vec<f64>> {
    let mut numbers = Vec::new();
    while !row.is_empty() {
        numbers.push(read_number(&mut row, types.next()?)?);
    }
    Some(numbers)
}

/// Takes a number from the front of `row`, or returns `None` if this type isn't a number.
// An `f64` is exact up to 2^53. The only numbers of 64 bits are times in microseconds, which stay far below that.
#[expect(clippy::cast_precision_loss)]
fn read_number(row: &mut &[u8], kind: u8) -> Option<f64> {
    Some(match kind {
        b'b' => i8::from_be_bytes(take(row)?).into(),
        b'B' => u8::from_be_bytes(take(row)?).into(),
        b's' => i16::from_be_bytes(take(row)?).into(),
        b'S' => u16::from_be_bytes(take(row)?).into(),
        b'l' => i32::from_be_bytes(take(row)?).into(),
        b'L' => u32::from_be_bytes(take(row)?).into(),
        b'f' => f32::from_be_bytes(take(row)?).into(),
        b'd' => f64::from_be_bytes(take(row)?),
        b'j' => i64::from_be_bytes(take(row)?) as f64,
        b'J' => u64::from_be_bytes(take(row)?) as f64,
        _ => return None,
    })
}

#[cfg(test)]
pub(crate) fn make_item(name: [u8; 4], kind: u8, row_size: u8, data: &[u8]) -> Vec<u8> {
    let rows = u16::try_from(data.len() / usize::from(row_size)).unwrap();
    let mut item = [name, [kind, row_size, 0, 0]].concat();
    item[6..].copy_from_slice(&rows.to_be_bytes());
    item.extend(data);
    item.resize(item.len().next_multiple_of(4), 0);
    item
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only_item(packet: &[u8]) -> Item<'_> {
        let items: Vec<_> = read_items(packet).collect();
        assert_eq!(items.len(), 1);
        items[0].unwrap()
    }

    #[test]
    fn reads_items_inside_others() {
        // Five letters are followed by three bytes of padding.
        let name = make_item(*b"STNM", b'c', 1, b"Speed");
        let values = make_item(*b"SPED", b'B', 1, &[7]);
        let stream = make_item(*b"STRM", 0, 1, &[name, values].concat());
        let packet = make_item(*b"DEVC", 0, 1, &stream);

        let stream = only_item(&packet).children().next().unwrap().unwrap();
        let items: Vec<_> = stream.children().map(Result::unwrap).collect();
        let names: Vec<_> = items.iter().map(|item| item.name).collect();
        assert_eq!(names, [*b"STNM", *b"SPED"]);
        assert_eq!(items[0].text().unwrap(), "Speed");
        assert_eq!(items[1].rows("").unwrap(), [[7.0]]);
        assert_eq!(items[1].children().count(), 0);
    }

    #[test]
    fn reads_rows_of_one_type() {
        let packet = make_item(*b"ACCL", b's', 4, &[0, 1, 0xff, 0xff, 1, 0, 0x80, 0]);
        let rows = only_item(&packet).rows("").unwrap();
        assert_eq!(rows, [[1.0, -1.0], [256.0, -32768.0]]);
    }

    #[test]
    fn reads_rows_of_several_types() {
        let packet = make_item(*b"GPS9", b'?', 6, &[0xff, 0xff, 0xff, 0xfe, 0xff, 0xfe]);
        let item = only_item(&packet);
        assert_eq!(item.rows("lS").unwrap(), [[-2.0, 65534.0]]);
        // The types are missing, too short, or not all numbers.
        for types in ["", "l", "lc"] {
            assert_eq!(item.rows(types), None);
        }
    }

    #[test]
    fn reads_text_with_symbols_and_padding() {
        let packet = make_item(*b"SIUN", b'c', 1, b"m/s\xb2\0\0");
        let item = only_item(&packet);
        assert_eq!(item.text().unwrap(), "m/s²");
        assert_eq!(item.rows(""), None);
    }

    #[test]
    fn stops_at_damage() {
        let first = make_item(*b"ISOE", b'S', 2, &[1, 2]);
        let second = make_item(*b"SHUT", b'f', 4, &[0; 8]);
        let packet = [first, second].concat();
        let items: Vec<_> = read_items(&packet[..packet.len() - 1]).collect();
        assert_eq!(items.len(), 2);
        assert!(items[0].is_ok());
        assert_eq!(items[1], Err(Damaged));
    }

    #[test]
    fn survives_rows_without_a_size() {
        let packet = [*b"FACE", [b'?', 0, 0, 3]].concat();
        assert_eq!(only_item(&packet).rows("B"), None);
    }
}
