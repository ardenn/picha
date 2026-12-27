//! Finding media files in a folder.

use std::{
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use walkdir::{DirEntry, WalkDir};

use crate::media::MediaKind;

/// Folders that cameras and operating systems create for their own use.
const SYSTEM_FOLDERS: [&str; 2] = ["MISC", "System Volume Information"];

/// A media file as found on disk.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MediaFile {
    pub path: PathBuf,
    pub kind: MediaKind,
    /// Size in bytes.
    pub size: u64,
    /// Only good for noticing that a file has changed: camera cards often record it in the wrong time zone.
    pub modified: SystemTime,
}

/// Why one item could not be scanned.
#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    #[error("could not read a file or folder")]
    Walk(#[from] walkdir::Error),
    #[error("could not read the modified time of {}", path.display())]
    Modified { path: PathBuf, source: io::Error },
}

impl ScanError {
    /// The file or folder it is about, if known.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Walk(error) => error.path(),
            Self::Modified { path, .. } => Some(path),
        }
    }
}

/// Finds the media files in `root` and its subfolders, ordered by name within each folder.
///
/// Hidden items, system folders and symbolic links are skipped. The folder is read as the iterator advances, and an
/// item that can't be read yields an error without ending the scan.
pub fn scan(root: &Path) -> impl Iterator<Item = Result<MediaFile, ScanError>> {
    WalkDir::new(root)
        .sort_by_file_name()
        .into_iter()
        // Unlike `filter`, this also stops the walk from entering the folders it rejects.
        .filter_entry(|entry| entry.depth() == 0 || !is_ignored(entry))
        .filter_map(|entry| media_file(entry).transpose())
}

fn is_ignored(entry: &DirEntry) -> bool {
    let is_system_folder =
        entry.file_type().is_dir() && SYSTEM_FOLDERS.iter().any(|name| entry.file_name() == *name);
    // Hidden items include the `._IMG_1.JPG` files macOS leaves on cards, which hold metadata rather than photos.
    entry.is_hidden() || is_system_folder
}

/// Returns `Ok(None)` for anything that isn't a media file.
fn media_file(entry: Result<DirEntry, walkdir::Error>) -> Result<Option<MediaFile>, ScanError> {
    let entry = entry?;
    if !entry.file_type().is_file() {
        return Ok(None);
    }
    let Some(kind) = MediaKind::from_path(entry.path()) else {
        return Ok(None);
    };

    let metadata = entry.metadata()?;
    let path = entry.into_path();
    match metadata.modified() {
        Ok(modified) => Ok(Some(MediaFile {
            path,
            kind,
            size: metadata.len(),
            modified,
        })),
        Err(source) => Err(ScanError::Modified { path, source }),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    /// Creates a temporary folder holding these files, each containing `data`.
    fn folder_with(files: &[&str]) -> TempDir {
        let root = tempfile::tempdir().unwrap();
        for file in files {
            let path = root.path().join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "data").unwrap();
        }
        root
    }

    /// Scans `root`, expecting no errors, and returns the paths found relative to it.
    fn scanned_paths(root: &TempDir) -> Vec<String> {
        scan(root.path())
            .map(|file| {
                let path = file.unwrap().path;
                let relative = path.strip_prefix(root.path()).unwrap();
                relative.to_str().unwrap().to_owned()
            })
            .collect()
    }

    #[test]
    fn finds_media_in_subfolders() {
        let root = folder_with(&["b.jpg", "a.cr3", "DCIM/100CANON/IMG_1.JPG", "notes.txt"]);
        assert_eq!(
            scanned_paths(&root),
            ["DCIM/100CANON/IMG_1.JPG", "a.cr3", "b.jpg"]
        );
    }

    #[test]
    fn records_file_details() {
        let root = folder_with(&["clip.mp4"]);
        let path = root.path().join("clip.mp4");
        let modified = fs::metadata(&path).unwrap().modified().unwrap();

        let files: Vec<_> = scan(root.path()).map(Result::unwrap).collect();

        let expected = MediaFile {
            path,
            kind: MediaKind::Video,
            size: 4,
            modified,
        };
        assert_eq!(files, [expected]);
    }

    #[test]
    fn skips_hidden_items_and_system_folders() {
        let root = folder_with(&[
            "._IMG_1.JPG",
            ".Trashes/old.jpg",
            "MISC/index.jpg",
            "System Volume Information/x.jpg",
            "keep.jpg",
        ]);
        assert_eq!(scanned_paths(&root), ["keep.jpg"]);
    }

    #[test]
    fn scans_a_hidden_folder_when_asked_directly() {
        let root = folder_with(&[".private/a.jpg"]);
        assert_eq!(scan(&root.path().join(".private")).count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn skips_symbolic_links() {
        let root = folder_with(&["a.jpg"]);
        std::os::unix::fs::symlink(root.path().join("a.jpg"), root.path().join("b.jpg")).unwrap();
        assert_eq!(scanned_paths(&root), ["a.jpg"]);
    }

    #[test]
    fn reports_a_missing_folder() {
        let root = folder_with(&[]);
        let results: Vec<_> = scan(&root.path().join("missing")).collect();
        assert!(matches!(results.as_slice(), [Err(ScanError::Walk(_))]));
    }

    #[cfg(unix)]
    #[test]
    fn carries_on_after_an_unreadable_folder() {
        use std::os::unix::fs::PermissionsExt;

        let root = folder_with(&["a.jpg", "locked/b.jpg", "z.jpg"]);
        let locked = root.path().join("locked");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

        let results: Vec<_> = scan(root.path()).collect();

        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(
            results.as_slice(),
            [Ok(_), Err(ScanError::Walk(_)), Ok(_)]
        ));
    }
}
