//! Telling the picture in a JPEG from its metadata. `exiftool` can do so too, but takes half a second for a large photo.

/// Whether two JPEGs differ only in their metadata. Returns `None` if either isn't a JPEG.
pub(super) fn is_same_picture(a: &[u8], b: &[u8]) -> Option<bool> {
    Some(picture(a)? == picture(b)?)
}

/// The parts of a JPEG that aren't metadata.
#[derive(PartialEq)]
struct Picture<'a> {
    /// What is needed to decode it, such as its size.
    segments: Vec<&'a [u8]>,
    /// The picture itself, and anything after it.
    data: &'a [u8],
}

fn picture(file: &[u8]) -> Option<Picture<'_>> {
    let mut rest = file.strip_prefix(&[0xFF, 0xD8])?;
    let mut segments = Vec::new();
    // Each segment has a marker of two bytes, and then its length, which counts itself but not the marker.
    loop {
        let &[0xFF, marker, high, low, ..] = rest else {
            return None;
        };
        // From here on, there are no more lengths.
        if marker == 0xDA {
            return Some(Picture {
                segments,
                data: rest,
            });
        }
        let length = usize::from(u16::from_be_bytes([high, low]));
        let (segment, after) = rest.split_at_checked(2 + length)?;
        // The segments for applications, and comments.
        if !matches!(marker, 0xE0..=0xEF | 0xFE) {
            segments.push(segment);
        }
        rest = after;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: &[u8] = &[0xFF, 0xD8];
    const EXIF: &[u8] = &[0xFF, 0xE1, 0, 4, 1, 2];
    const SIZE: &[u8] = &[0xFF, 0xC0, 0, 3, 9];
    const DATA: &[u8] = &[0xFF, 0xDA, 7, 7, 7, 0xFF, 0xD9];

    #[test]
    fn ignores_only_metadata() {
        let photo = [START, EXIF, SIZE, DATA].concat();
        let same = |parts: &[&[u8]]| is_same_picture(&photo, &parts.concat());
        assert_eq!(same(&[START, SIZE, DATA]), Some(true));
        assert_eq!(same(&[START, EXIF, DATA]), Some(false));
        assert_eq!(same(&[START, EXIF, SIZE, DATA, &[0]]), Some(false));
        assert_eq!(same(&[START, EXIF, SIZE, &DATA[..5]]), Some(false));
    }

    #[test]
    fn knows_what_is_not_a_jpeg() {
        let photo = [START, DATA].concat();
        assert_eq!(is_same_picture(&photo, b"\x89PNG"), None);
        assert_eq!(is_same_picture(&photo, START), None);
        // A length that goes past the end.
        assert_eq!(is_same_picture(&photo, &[START, &EXIF[..5]].concat()), None);
    }
}
