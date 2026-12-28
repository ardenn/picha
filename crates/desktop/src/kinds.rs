//! Showing only the photos or only the videos in the library.

use picha_core::media::MediaKind;

/// Which kinds of file are shown. Goes together with [`Filter`](crate::file_set::Filter).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kinds {
    All,
    Photos,
    Videos,
}

impl Kinds {
    /// The name of its button.
    pub fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Photos => "photos",
            Self::Videos => "videos",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::All, Self::Photos, Self::Videos]
            .into_iter()
            .find(|kinds| kinds.name() == name)
    }

    pub fn shows(self, kind: MediaKind) -> bool {
        match self {
            Self::All => true,
            Self::Photos => matches!(kind, MediaKind::Photo | MediaKind::Raw),
            Self::Videos => kind == MediaKind::Video,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_photos_are_photos() {
        let shows = |kinds: Kinds| {
            [MediaKind::Photo, MediaKind::Raw, MediaKind::Video].map(|kind| kinds.shows(kind))
        };
        assert_eq!(shows(Kinds::All), [true, true, true]);
        assert_eq!(shows(Kinds::Photos), [true, true, false]);
        assert_eq!(shows(Kinds::Videos), [false, false, true]);
    }

    #[test]
    fn finds_kinds_by_their_name() {
        for kinds in [Kinds::All, Kinds::Photos, Kinds::Videos] {
            assert_eq!(Kinds::from_name(kinds.name()), Some(kinds));
        }
    }
}
