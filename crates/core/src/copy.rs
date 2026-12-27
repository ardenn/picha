//! Bringing a file into the import folder, so that it appears there complete or not at all.

use std::{
    fs::{self, File},
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;

use crate::hash::{Checksum, copy_and_hash, hash_file, hash_reader};

#[derive(Debug, thiserror::Error)]
pub enum CopyError {
    #[error("could not open {}", path.display())]
    Open { path: PathBuf, source: io::Error },
    #[error("could not copy {} to {}", from.display(), to.display())]
    Copy {
        from: PathBuf,
        to: PathBuf,
        source: io::Error,
    },
    #[error("the copy of {} doesn't match the original", .0.display())]
    Mismatch(PathBuf),
    #[error("{} already exists", .0.display())]
    Taken(PathBuf),
}

impl CopyError {
    /// The original, or the name in the import folder if that is what was in the way.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::Open { path, .. } | Self::Mismatch(path) | Self::Taken(path) => path,
            Self::Copy { from, .. } => from,
        }
    }

    /// Returns a function that turns an I/O error into a failure to copy `from` to `to`.
    fn copying(from: &Path, to: &Path) -> impl Fn(io::Error) -> Self + Copy {
        move |source| Self::Copy {
            from: from.to_owned(),
            to: to.to_owned(),
            source,
        }
    }
}

/// Makes a file available at `to`, creating the folder it goes in if needed. Returns its checksum.
///
/// On the same filesystem, `to` becomes a hard link: a second name for the same file, which takes no more space. Either
/// name can be deleted without affecting the other. A file from a card or another disk is copied.
///
/// `from` must not be a symbolic link. [`scan`](crate::scan::scan) never returns one.
///
/// # Errors
///
/// Returns an error if the file can't be read or copied, if the copy is not the same, or if `to` already exists.
/// Nothing is then left at `to` that wasn't there before.
pub fn import_file(from: &Path, to: &Path) -> Result<Checksum, CopyError> {
    let failed = CopyError::copying(from, to);
    let original = File::open(from).map_err(|source| CopyError::Open {
        path: from.to_owned(),
        source,
    })?;
    let folder = to.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder).map_err(failed)?;

    match fs::hard_link(from, to) {
        Ok(()) => hash_reader(&original).map_err(|error| {
            // Only removes the new name.
            let _ = fs::remove_file(to);
            failed(error)
        }),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            Err(CopyError::Taken(to.to_owned()))
        }
        // Not possible between two filesystems, and some have no hard links at all.
        Err(_) => copy_file(&original, from, to),
    }
}

/// Copies `original`, which was opened from `from`, keeping its modified time.
fn copy_file(original: &File, from: &Path, to: &Path) -> Result<Checksum, CopyError> {
    let failed = CopyError::copying(from, to);
    let folder = to.parent().unwrap_or(Path::new("."));
    // Has a temporary name until it has been checked, and is deleted when dropped if it never gets its final one.
    let copy = temporary_file(folder).map_err(failed)?;
    let checksum = write_copy(original, copy.as_file()).map_err(failed)?;
    if hash_file(copy.path()).map_err(failed)? != checksum {
        return Err(CopyError::Mismatch(from.to_owned()));
    }

    match copy.persist_noclobber(to) {
        Ok(_) => Ok(checksum),
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => {
            Err(CopyError::Taken(to.to_owned()))
        }
        Err(error) => Err(failed(error.error)),
    }
}

/// Creates an empty file in `folder`. Its name starts with a dot, so a scan skips it.
fn temporary_file(folder: &Path) -> io::Result<NamedTempFile> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".picha-");
    // Temporary files are normally private, but a photo should get the same permissions as any other new file.
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o666));
    builder.tempfile_in(folder)
}

fn write_copy(original: &File, copy: &File) -> io::Result<Checksum> {
    let checksum = copy_and_hash(original, copy)?;
    // Immich falls back on this for files that don't say when they were taken.
    copy.set_modified(original.metadata()?.modified()?)?;
    copy.sync_all()?;
    Ok(checksum)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use tempfile::TempDir;

    use super::*;

    /// A temporary folder with a `card` holding `a.jpg`, last modified in 2001.
    fn card_with_photo() -> (TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let photo = root.path().join("card/a.jpg");
        fs::create_dir(photo.parent().unwrap()).unwrap();
        fs::write(&photo, "photo").unwrap();
        let file = File::options().write(true).open(&photo).unwrap();
        file.set_modified(taken_at()).unwrap();
        (root, photo)
    }

    fn taken_at() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000)
    }

    fn names_in(folder: &Path) -> Vec<String> {
        fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    /// Copies even though the temporary folder is on one filesystem, where `import_file` would make a link.
    fn copy(from: &Path, to: &Path) -> Result<Checksum, CopyError> {
        copy_file(&File::open(from).unwrap(), from, to)
    }

    #[cfg(unix)]
    #[test]
    fn links_a_file_on_the_same_filesystem() {
        use std::os::unix::fs::MetadataExt;

        let (root, photo) = card_with_photo();
        let to = root.path().join("photos/2026-12-26/a.jpg");

        let checksum = import_file(&photo, &to).unwrap();

        assert_eq!(checksum, hash_file(&photo).unwrap());
        let (original, linked) = (fs::metadata(&photo).unwrap(), fs::metadata(&to).unwrap());
        assert_eq!(original.ino(), linked.ino());

        fs::remove_file(&photo).unwrap();
        assert_eq!(fs::read(&to).unwrap(), b"photo");
    }

    #[test]
    fn deleting_the_imported_file_keeps_the_original() {
        let (root, photo) = card_with_photo();
        let to = root.path().join("a.jpg");
        import_file(&photo, &to).unwrap();
        fs::remove_file(&to).unwrap();
        assert_eq!(fs::read(&photo).unwrap(), b"photo");
    }

    #[test]
    fn copies_a_file_with_its_modified_time() {
        let (root, photo) = card_with_photo();
        let to = root.path().join("copy.jpg");

        let checksum = copy(&photo, &to).unwrap();

        assert_eq!(checksum, hash_file(&photo).unwrap());
        assert_eq!(fs::read(&to).unwrap(), b"photo");
        assert_eq!(fs::metadata(&to).unwrap().modified().unwrap(), taken_at());
        assert_eq!(fs::read(&photo).unwrap(), b"photo");
    }

    #[test]
    fn gets_the_permissions_of_any_other_new_file() {
        let (root, photo) = card_with_photo();
        let to = root.path().join("copy.jpg");
        copy(&photo, &to).unwrap();
        assert_eq!(
            fs::metadata(to).unwrap().permissions(),
            fs::metadata(photo).unwrap().permissions()
        );
    }

    #[test]
    fn never_replaces_a_file() {
        let (root, photo) = card_with_photo();
        let to = root.path().join("photos/a.jpg");
        fs::create_dir(to.parent().unwrap()).unwrap();
        fs::write(&to, "another photo").unwrap();

        for result in [import_file(&photo, &to), copy(&photo, &to)] {
            let error = result.unwrap_err();
            assert!(matches!(error, CopyError::Taken(_)), "{error}");
        }
        assert_eq!(fs::read(&to).unwrap(), b"another photo");
        assert_eq!(names_in(to.parent().unwrap()), ["a.jpg"]);
    }

    #[test]
    fn a_missing_original_creates_nothing() {
        let (root, photo) = card_with_photo();
        let to = root.path().join("photos/b.jpg");
        let error = import_file(&photo.with_file_name("b.jpg"), &to).unwrap_err();
        assert!(matches!(error, CopyError::Open { .. }), "{error}");
        assert!(!to.parent().unwrap().exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_copy_leaves_nothing_behind() {
        let (root, photo) = card_with_photo();
        let to = root.path().join("photos/a.jpg");
        // A folder can be opened like a file, but not linked or read.
        let unreadable = photo.parent().unwrap();
        let error = import_file(unreadable, &to).unwrap_err();
        assert!(matches!(error, CopyError::Copy { .. }), "{error}");
        assert!(names_in(to.parent().unwrap()).is_empty());
    }
}
