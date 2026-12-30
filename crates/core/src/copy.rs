//! Bringing a file into the import folder, so that it appears there complete or not at all.

use std::{
    fs::{self, File},
    io::{self, ErrorKind},
    ops::ControlFlow,
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;

use crate::hash::{Checksum, copy_and_hash};

/// How far [`import_file`] has got, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyStep {
    /// This much of the original has been read.
    Copying(u64),
    /// This much of the copy has been read back.
    Checking(u64),
}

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
/// `on_step` is called often. If it breaks, the import of this file stops there, and this returns the same value.
///
/// # Errors
///
/// Returns an error if the file can't be read or copied, if the copy is not the same, or if `to` already exists.
/// Nothing is then left at `to` that wasn't there before, and neither is if it was stopped.
pub fn import_file<B>(
    from: &Path,
    to: &Path,
    mut on_step: impl FnMut(CopyStep) -> ControlFlow<B>,
) -> Result<ControlFlow<B, Checksum>, CopyError> {
    let failed = CopyError::copying(from, to);
    let original = File::open(from).map_err(|source| CopyError::Open {
        path: from.to_owned(),
        source,
    })?;
    let folder = to.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder).map_err(failed)?;

    match fs::hard_link(from, to) {
        Ok(()) => {
            let result = copy_and_hash(&original, io::sink(), |read| {
                on_step(CopyStep::Copying(read))
            });
            if !matches!(result, Ok(ControlFlow::Continue(_))) {
                // Only removes the new name.
                let _ = fs::remove_file(to);
            }
            result.map_err(failed)
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            Err(CopyError::Taken(to.to_owned()))
        }
        // Not possible between two filesystems, and some have no hard links at all.
        Err(_) => copy_file(&original, from, to, on_step),
    }
}

/// Copies `original`, which was opened from `from`, keeping its modified time.
fn copy_file<B>(
    original: &File,
    from: &Path,
    to: &Path,
    mut on_step: impl FnMut(CopyStep) -> ControlFlow<B>,
) -> Result<ControlFlow<B, Checksum>, CopyError> {
    let failed = CopyError::copying(from, to);
    let folder = to.parent().unwrap_or(Path::new("."));
    // Has a temporary name until it has been checked, and is deleted when dropped if it never gets its final one.
    let copy = temporary_file(folder).map_err(failed)?;
    let on_read = |read| on_step(CopyStep::Copying(read));
    let checksum = match copy_and_hash(original, copy.as_file(), on_read).map_err(failed)? {
        ControlFlow::Continue(checksum) => checksum,
        stopped @ ControlFlow::Break(_) => return Ok(stopped),
    };
    // Writing the last of it to the disk can take a while too.
    if let ControlFlow::Break(value) = on_step(CopyStep::Checking(0)) {
        return Ok(ControlFlow::Break(value));
    }
    finish_copy(original, copy.as_file()).map_err(failed)?;
    let written = File::open(copy.path()).map_err(failed)?;
    let on_read = |read| on_step(CopyStep::Checking(read));
    match copy_and_hash(written, io::sink(), on_read).map_err(failed)? {
        ControlFlow::Continue(copied) if copied == checksum => {}
        ControlFlow::Continue(_) => return Err(CopyError::Mismatch(from.to_owned())),
        stopped @ ControlFlow::Break(_) => return Ok(stopped),
    }

    match copy.persist_noclobber(to) {
        Ok(_) => Ok(ControlFlow::Continue(checksum)),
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

/// Gives a copy the modified time of the original, and makes sure that it is on the disk.
fn finish_copy(original: &File, copy: &File) -> io::Result<()> {
    // Immich falls back on this for files that don't say when they were taken.
    copy.set_modified(original.metadata()?.modified()?)?;
    copy.sync_all()
}

#[cfg(test)]
mod tests {
    use std::{
        convert::Infallible,
        time::{Duration, SystemTime},
    };

    use tempfile::TempDir;

    use super::*;
    use crate::hash::hash_file;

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

    fn carry_on(_: CopyStep) -> ControlFlow<Infallible> {
        ControlFlow::Continue(())
    }

    fn import_file(from: &Path, to: &Path) -> Result<Checksum, CopyError> {
        let ControlFlow::Continue(checksum) = super::import_file(from, to, carry_on)?;
        Ok(checksum)
    }

    /// Copies even though the temporary folder is on one filesystem, where `import_file` would make a link.
    fn copy(from: &Path, to: &Path) -> Result<Checksum, CopyError> {
        let original = File::open(from).unwrap();
        let ControlFlow::Continue(checksum) = copy_file(&original, from, to, carry_on)?;
        Ok(checksum)
    }

    #[test]
    fn stopping_leaves_nothing_behind() {
        let (root, photo) = card_with_photo();
        let to = root.path().join("photos/a.jpg");
        let stopped = super::import_file(&photo, &to, |_| ControlFlow::Break(()));
        assert_eq!(stopped.unwrap(), ControlFlow::Break(()));
        assert!(names_in(to.parent().unwrap()).is_empty());

        let original = File::open(&photo).unwrap();
        for stop_at in [
            CopyStep::Copying(5),
            CopyStep::Checking(0),
            CopyStep::Checking(5),
        ] {
            let stopped = copy_file(&original, &photo, &to, |step| {
                if step == stop_at {
                    ControlFlow::Break(step)
                } else {
                    ControlFlow::Continue(())
                }
            });
            // Each round reads the same open file.
            io::Seek::rewind(&mut &original).unwrap();
            assert_eq!(stopped.unwrap(), ControlFlow::Break(stop_at));
            assert!(names_in(to.parent().unwrap()).is_empty());
        }
        assert_eq!(fs::read(&photo).unwrap(), b"photo");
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
