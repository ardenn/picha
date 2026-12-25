//! Recognising media files.

use std::path::Path;

/// The kinds of file Picha handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaKind {
    Photo,
    Raw,
    Video,
    /// Metadata stored alongside a media file, such as `IMG_0001.xmp`.
    Sidecar,
}

impl MediaKind {
    /// Works out the kind from the file extension, ignoring case. The file itself is not opened.
    ///
    /// Returns `None` if the extension is missing or not a media type. A name like `.jpg` has no extension: the leading
    /// dot marks a hidden file.
    #[must_use]
    pub fn from_path(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        match extension.as_str() {
            "jpg" | "jpeg" | "png" | "heic" | "heif" | "webp" => Some(Self::Photo),
            "cr2" | "cr3" | "nef" | "arw" | "raf" | "orf" | "rw2" | "dng" => Some(Self::Raw),
            "mp4" | "mov" => Some(Self::Video),
            "xmp" => Some(Self::Sidecar),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(path: &str) -> Option<MediaKind> {
        MediaKind::from_path(Path::new(path))
    }

    #[test]
    fn recognises_each_kind() {
        assert_eq!(kind("DCIM/IMG_0001.jpg"), Some(MediaKind::Photo));
        assert_eq!(kind("DCIM/IMG_0001.cr3"), Some(MediaKind::Raw));
        assert_eq!(kind("DCIM/GX010123.mp4"), Some(MediaKind::Video));
        assert_eq!(kind("DCIM/IMG_0001.xmp"), Some(MediaKind::Sidecar));
    }

    #[test]
    fn ignores_case() {
        assert_eq!(kind("IMG_0001.JPG"), Some(MediaKind::Photo));
    }

    #[test]
    fn uses_only_the_last_extension() {
        assert_eq!(kind("IMG_0001.jpg.xmp"), Some(MediaKind::Sidecar));
    }

    #[test]
    fn rejects_everything_else() {
        assert_eq!(kind("notes.txt"), None);
        assert_eq!(kind("no_extension"), None);
        assert_eq!(kind(".jpg"), None);
    }
}
