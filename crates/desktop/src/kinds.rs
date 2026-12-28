//! Showing only the photos, the videos, or the frames saved from videos in the library.

use picha_core::{media::MediaKind, scan::MediaFile, still};

/// Which kinds of file are shown. Goes together with [`Filter`](crate::file_set::Filter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kinds {
    All,
    Photos,
    Videos,
    /// Photos that were saved from a video. They count as photos too.
    Frames,
}

impl Kinds {
    pub const EVERY: [Self; 4] = [Self::All, Self::Photos, Self::Videos, Self::Frames];

    /// What the menu calls it.
    pub fn title(self) -> &'static str {
        match self {
            Self::All => "Everything",
            Self::Photos => "Photos",
            Self::Videos => "Videos",
            Self::Frames => "Saved Frames",
        }
    }

    /// What the action of the menu calls it.
    pub fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Photos => "photos",
            Self::Videos => "videos",
            Self::Frames => "frames",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::EVERY.into_iter().find(|kinds| kinds.name() == name)
    }

    pub fn shows(self, file: &MediaFile) -> bool {
        match self {
            Self::All => true,
            Self::Photos => matches!(file.kind, MediaKind::Photo | MediaKind::Raw),
            Self::Videos => file.kind == MediaKind::Video,
            Self::Frames => still::is_still(&file.path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_the_files_of_its_kind() {
        let files = [
            ("a.jpg", MediaKind::Photo),
            ("a.raf", MediaKind::Raw),
            ("a.mp4", MediaKind::Video),
            ("a_frame12.png", MediaKind::Photo),
        ];
        let shows = |kinds: Kinds| {
            files.map(|(path, kind)| {
                kinds.shows(&MediaFile {
                    path: path.into(),
                    kind,
                    size: 1,
                    modified: std::time::UNIX_EPOCH,
                })
            })
        };
        assert_eq!(shows(Kinds::All), [true, true, true, true]);
        assert_eq!(shows(Kinds::Photos), [true, true, false, true]);
        assert_eq!(shows(Kinds::Videos), [false, false, true, false]);
        assert_eq!(shows(Kinds::Frames), [false, false, false, true]);
    }

    #[test]
    fn finds_kinds_by_their_name() {
        for kinds in Kinds::EVERY {
            assert_eq!(Kinds::from_name(kinds.name()), Some(kinds));
        }
    }
}
