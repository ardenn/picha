//! Replacing one file by a copy with other metadata.

use std::{
    ffi::OsString,
    fs::{self, File},
    io,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use tempfile::TempDir;
use tokio::{pin, select, time};

use super::{
    EditError, FileError, Original, TagChange,
    jpeg::is_same_picture,
    plan::is_same_value,
    read_tags,
    report::{Reporter, Step},
};
use crate::{
    database::{Database, DatabaseError, NewEdit},
    exiftool::{Exiftool, ExiftoolError},
    hash::{Checksum, hash_file_with},
    scan::{MediaFile, scan},
    sync::run_blocking,
};

/// A checksum of only the photo or video itself, which metadata doesn't affect.
const IMAGE_HASH: &str = "File:ImageDataHash";

/// How often to look at how large a copy has become.
const LOOK_INTERVAL: Duration = Duration::from_millis(250);

/// One file to change.
pub(super) struct Rewrite {
    pub path: PathBuf,
    pub size: u64,
    pub expected: Expected,
    pub tags: Vec<TagChange>,
    /// The modified time to give it.
    pub modified: SystemTime,
}

/// How to tell that a file is still the one the changes are for.
pub(super) enum Expected {
    /// It has the same size and modified time.
    Look(MediaFile),
    /// It has the same contents.
    Contents(Checksum),
}

pub(super) enum WriteError {
    /// Only this file is affected, and it is as it was.
    File(FileError),
    /// The other files would fail too.
    Fatal(EditError),
}

impl From<FileError> for WriteError {
    fn from(error: FileError) -> Self {
        Self::File(error)
    }
}

impl From<EditError> for WriteError {
    fn from(error: EditError) -> Self {
        Self::Fatal(error)
    }
}

impl From<DatabaseError> for WriteError {
    fn from(error: DatabaseError) -> Self {
        Self::Fatal(error.into())
    }
}

pub(super) struct Writer<'a> {
    pub exiftool: &'a Exiftool,
    pub database: Database,
    pub import_folder: &'a Path,
    pub batch: i64,
}

impl Writer<'_> {
    /// Replaces a file, and the one it was imported from if both are the same file.
    // Not `&self`: a database can't be used from two threads at once, so a shared reference to it can't be sent to another.
    pub async fn rewrite(
        &mut self,
        rewrite: Rewrite,
        reporter: &Reporter,
    ) -> Result<Original, WriteError> {
        let Rewrite {
            path,
            size: _,
            expected,
            tags,
            modified,
        } = rewrite;
        let (file, checksum) = self.identify(&path, expected, reporter).await?;
        if self.database.is_on_any_server(&checksum)? {
            return Err(FileError::Uploaded(path).into());
        }
        let copy = self.write_copy(&path, &tags, reporter).await?;
        let io_error = |source| FileError::Io {
            path: path.clone(),
            source,
        };
        let (new_checksum, size) = run_blocking({
            let (from, to) = (path.clone(), copy.path.clone());
            let on_read = reporter.clone().reading(Step::CheckingCopy);
            move || finish(&from, &to, modified, on_read)
        })
        .await
        .map_err(io_error)?;
        // Making the copy can take a while.
        if look(&path)? != file {
            return Err(FileError::Changed(path).into());
        }

        let new_file = MediaFile {
            size,
            modified,
            ..file.clone()
        };
        let original = self.database.import_source(&checksum)?;
        let link = find_link(&path, original.as_deref());
        // Before the file is replaced, so that no change can be missing from the history.
        self.database.record_edit(
            self.import_folder,
            &NewEdit {
                batch: self.batch,
                old_file: &file,
                old_checksum: checksum,
                new_file: &new_file,
                new_checksum,
                tags: &tags,
            },
        )?;
        if let Err(source) = fs::rename(&copy.path, &path) {
            self.database
                .forget_edit(self.batch, self.import_folder, &file)?;
            return Err(io_error(source).into());
        }
        let original = match link {
            Link::None => Original::Separate,
            Link::Lost => Original::Missed,
            Link::To(original) => match replace_link(&path, &original) {
                Ok(()) => {
                    self.remember_original(&original, &new_file, &new_checksum)?;
                    Original::Changed
                }
                Err(_) => Original::Missed,
            },
        };
        Ok(original)
    }

    /// Finds the file, and checks that it is still the expected one.
    async fn identify(
        &mut self,
        path: &Path,
        expected: Expected,
        reporter: &Reporter,
    ) -> Result<(MediaFile, Checksum), WriteError> {
        let file = look(path)?;
        let expected = match expected {
            Expected::Look(expected) if expected != file => {
                return Err(FileError::Changed(path.to_owned()).into());
            }
            Expected::Look(_) => {
                if let Some(checksum) = self.database.saved_checksum(self.import_folder, &file)? {
                    return Ok((file, checksum));
                }
                None
            }
            Expected::Contents(checksum) => Some(checksum),
        };
        let checksum = run_blocking({
            let path = path.to_owned();
            let on_read = reporter.clone().reading(Step::Checking);
            move || hash_file_with(&path, on_read).map_err(|source| FileError::Io { path, source })
        })
        .await?;
        if expected.is_some_and(|expected| expected != checksum) {
            return Err(FileError::Changed(path.to_owned()).into());
        }
        Ok((file, checksum))
    }

    /// Makes a changed copy of a file in the same folder, and checks it.
    async fn write_copy(
        &mut self,
        path: &Path,
        tags: &[TagChange],
        reporter: &Reporter,
    ) -> Result<Copy, WriteError> {
        let copy = Copy::new(path).map_err(|source| FileError::Io {
            path: path.to_owned(),
            source,
        })?;
        let mut options = vec![OsString::from("-o"), copy.as_option()];
        // The `#` stores a value as it is. Otherwise, a time without an offset can get that of this computer.
        options.extend(tags.iter().map(|TagChange { tag, new, .. }| {
            format!("-{tag}#={}", new.as_deref().unwrap_or_default()).into()
        }));
        let paths = [path];
        let writing = self.exiftool.run(&options, &paths);
        // Lets it be waited for more than once, as it has to stay in one place in memory from then on.
        pin!(writing);
        let mut looks = time::interval(LOOK_INTERVAL);
        let answer = loop {
            select! {
                answer = &mut writing => break answer,
                // The first one comes at once.
                _ = looks.tick() => reporter.report(Step::Writing, Some(copy.size())),
            }
        };
        let answer = match answer {
            Ok(answer) => answer,
            Err(ExiftoolError::Lost(source)) => {
                let path = path.to_owned();
                return Err(FileError::Io { path, source }.into());
            }
            Err(error) => return Err(EditError::from(error).into()),
        };
        if !answer.is_ok || !copy.path.exists() {
            return Err(FileError::Refused {
                path: path.to_owned(),
                message: answer.messages,
            }
            .into());
        }
        reporter.report(Step::Comparing, None);
        // `exiftool` only warns about a tag it can't write, so success doesn't mean that anything was changed.
        match self.find_problem(path, &copy.path, tags).await? {
            None => Ok(copy),
            Some(problem) => Err(FileError::Mismatch {
                path: path.to_owned(),
                problem,
            }
            .into()),
        }
    }

    /// Compares a changed copy with the file it was made from.
    async fn find_problem(
        &mut self,
        path: &Path,
        copy: &Path,
        tags: &[TagChange],
    ) -> Result<Option<String>, WriteError> {
        let compared = run_blocking({
            let (path, copy) = (path.to_owned(), copy.to_owned());
            move || compare_jpegs(&path, &copy)
        });
        let is_same_jpeg = compared.await.map_err(|source| FileError::Io {
            path: path.to_owned(),
            source,
        })?;
        let mut options: Vec<_> = tags
            .iter()
            .map(|change| format!("-{}", change.tag))
            .collect();
        if is_same_jpeg.is_none() {
            options.push("-ImageDataHash".to_owned());
        }
        let options: Vec<&str> = options.iter().map(String::as_str).collect();
        let mut files = read_tags(self.exiftool, &options, &[path, copy]).await?;
        let mut take = |path: &Path| files.remove(path.to_str()?);
        let (Some(old), Some(new)) = (take(path), take(copy)) else {
            return Ok(Some("it can't be read".to_owned()));
        };
        if is_same_jpeg == Some(false) || old.get(IMAGE_HASH) != new.get(IMAGE_HASH) {
            return Ok(Some("the picture itself is different".to_owned()));
        }
        let wrong = tags
            .iter()
            .find(|change| !is_same_value(&change.tag, new.get(&change.tag), change.new.as_ref()));
        Ok(wrong.map(|change| format!("{} wasn't written", change.tag)))
    }

    /// Saves the checksum of a changed original too, so that its source doesn't show it as new.
    fn remember_original(
        &mut self,
        original: &Path,
        new_file: &MediaFile,
        checksum: &Checksum,
    ) -> Result<(), DatabaseError> {
        let file = MediaFile {
            path: original.to_owned(),
            ..new_file.clone()
        };
        for source in self.database.sources()? {
            if original.starts_with(&source.folder) {
                self.database
                    .save_checksum(&source.folder, &file, checksum)?;
            }
        }
        Ok(())
    }
}

/// A file being made, in a hidden folder beside the one it will replace. Whatever is left is deleted when this is dropped.
struct Copy {
    path: PathBuf,
    folder: TempDir,
}

impl Copy {
    fn new(original: &Path) -> io::Result<Self> {
        let parent = original.parent().unwrap_or(Path::new("."));
        let folder = tempfile::Builder::new()
            .prefix(".picha-")
            .tempdir_in(parent)?;
        // `exiftool` goes by the extension.
        let mut name = OsString::from("new.");
        name.push(original.extension().unwrap_or_default());
        Ok(Self {
            path: folder.path().join(name),
            folder,
        })
    }

    /// How large it is by now. `exiftool` may give it another name until it is complete, so this looks at the whole folder.
    fn size(&self) -> u64 {
        let files = fs::read_dir(self.folder.path()).into_iter().flatten();
        files
            .filter_map(|file| Some(file.ok()?.metadata().ok()?.len()))
            .sum()
    }

    /// The path as the value of `-o`, where a `%` has a special meaning.
    fn as_option(&self) -> OsString {
        let mut option = Vec::new();
        for &byte in self.path.as_os_str().as_bytes() {
            option.push(byte);
            if byte == b'%' {
                option.push(byte);
            }
        }
        OsString::from_vec(option)
    }
}

/// Whether both files hold the same picture. Returns `None` if they aren't JPEGs.
fn compare_jpegs(a: &Path, b: &Path) -> io::Result<Option<bool>> {
    let is_jpeg = |path: &Path| {
        path.extension()
            .is_some_and(|end| end.eq_ignore_ascii_case("jpg") || end.eq_ignore_ascii_case("jpeg"))
    };
    // Other files, such as videos, can be too large to hold in memory.
    if !is_jpeg(a) {
        return Ok(None);
    }
    Ok(is_same_picture(&fs::read(a)?, &fs::read(b)?))
}

/// Gives a copy the permissions of the original and this modified time, and makes sure it is on the disk. Returns its
/// checksum and size.
fn finish(
    original: &Path,
    copy: &Path,
    modified: SystemTime,
    on_read: impl FnMut(u64),
) -> io::Result<(Checksum, u64)> {
    fs::set_permissions(copy, fs::metadata(original)?.permissions())?;
    let file = File::open(copy)?;
    file.set_modified(modified)?;
    file.sync_all()?;
    Ok((hash_file_with(copy, on_read)?, file.metadata()?.len()))
}

/// Another name for the same file, in the source it was imported from.
enum Link {
    None,
    To(PathBuf),
    /// There is one, but not where it was.
    Lost,
}

fn find_link(path: &Path, original: Option<&Path>) -> Link {
    let Ok(file) = fs::metadata(path) else {
        return Link::None;
    };
    if file.nlink() < 2 {
        return Link::None;
    }
    let is_same = |original: &&Path| {
        // Not following a symbolic link, which would be replaced itself.
        fs::symlink_metadata(original)
            .is_ok_and(|other| (other.dev(), other.ino()) == (file.dev(), file.ino()))
    };
    original
        .filter(is_same)
        .map_or(Link::Lost, |original| Link::To(original.to_owned()))
}

/// Replaces `original` by a link to `path`, without a moment when it isn't there.
fn replace_link(path: &Path, original: &Path) -> io::Result<()> {
    let folder = original.parent().unwrap_or(Path::new("."));
    let folder = tempfile::Builder::new()
        .prefix(".picha-")
        .tempdir_in(folder)?;
    let link = folder.path().join("link");
    fs::hard_link(path, &link)?;
    fs::rename(&link, original)
}

fn look(path: &Path) -> Result<MediaFile, FileError> {
    match scan(path).next() {
        Some(file) => Ok(file?),
        None => Err(FileError::Gone(path.to_owned())),
    }
}
