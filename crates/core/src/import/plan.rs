//! Working out where imported files go.

use std::{
    collections::{BTreeMap, HashSet},
    ffi::{OsStr, OsString},
    fs,
    io::{self, ErrorKind},
    path::{self, Path, PathBuf},
};

use jiff::civil::Date;

use crate::{media::MediaKind, scan::MediaFile};

/// The folder in which cameras keep their own folders.
const CAMERA_ROOT: &str = "DCIM";

/// A file to copy, and where to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PlannedCopy {
    pub from: PathBuf,
    pub to: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("{} and the import folder {} can't be inside one another", source_folder.display(), import_folder.display())]
    Overlap {
        source_folder: PathBuf,
        import_folder: PathBuf,
    },
    #[error("{} is not in the folder being imported", .0.display())]
    OutsideSource(PathBuf),
    #[error("could not look at {}", path.display())]
    Read { path: PathBuf, source: io::Error },
}

/// Groups files that differ only in their extension, such as a RAW file, its JPEG and their sidecars. Each group is
/// keyed by the path its files share.
pub(super) fn group_into_sets(
    files: impl IntoIterator<Item = MediaFile>,
) -> BTreeMap<PathBuf, Vec<MediaFile>> {
    let mut sets: BTreeMap<PathBuf, Vec<MediaFile>> = BTreeMap::new();
    for file in files {
        let (stem, _) = split_extension(&file.path);
        sets.entry(stem).or_default().push(file);
    }
    sets
}

/// Works out where the files of one set should be copied to, without copying anything. `stem` is the path they share.
///
/// They go in a folder named after `date`, and keep their path within `source`, apart from a leading `DCIM`. If any of
/// their names is taken, they all get the same number. A name is taken if it is on disk, or in `given`, which holds the
/// names given to other sets. Those of this set are added to it.
///
/// # Errors
///
/// Returns an error if the set isn't in `source`, or if the import folder can't be read.
pub(super) fn plan_set(
    source: &Path,
    import_folder: &Path,
    date: Date,
    stem: &Path,
    files: Vec<PathBuf>,
    given: &mut HashSet<PathBuf>,
) -> Result<Vec<PlannedCopy>, PlanError> {
    let Ok(relative) = stem.strip_prefix(source) else {
        return Err(PlanError::OutsideSource(stem.to_owned()));
    };
    let target = import_folder
        .join(date.to_string())
        .join(relative.strip_prefix(CAMERA_ROOT).unwrap_or(relative));
    let extensions: Vec<_> = files.iter().map(|file| split_extension(file).1).collect();
    let target = free_name(&target, &extensions, given)?;

    let mut copies = Vec::new();
    for (from, extension) in files.into_iter().zip(extensions) {
        let to = append(&target, extension);
        given.insert(to.clone());
        copies.push(PlannedCopy { from, to });
    }
    Ok(copies)
}

/// Splits `IMG_1.JPG` into `IMG_1` and `.JPG`. A sidecar can be named after the whole file, so `IMG_1.JPG.xmp` becomes
/// `IMG_1` and `.JPG.xmp`.
pub(super) fn split_extension(file: &Path) -> (PathBuf, OsString) {
    let stem = file.with_extension("");
    let Some(extension) = file.extension() else {
        return (stem, OsString::new());
    };
    let is_sidecar = MediaKind::from_path(file) == Some(MediaKind::Sidecar);
    let (stem, mut suffix) = if is_sidecar && MediaKind::from_path(&stem).is_some() {
        split_extension(&stem)
    } else {
        (stem, OsString::new())
    };
    suffix.push(".");
    suffix.push(extension);
    (stem, suffix)
}

/// Adds to the end of the file name. `with_extension` would replace part of a name like `Lamu 1.2`.
fn append(path: &Path, suffix: impl AsRef<OsStr>) -> PathBuf {
    let mut path = path.as_os_str().to_owned();
    path.push(suffix);
    path.into()
}

/// Returns `target`, with a number added if any of its files would replace another.
fn free_name(
    target: &Path,
    extensions: &[OsString],
    given: &HashSet<PathBuf>,
) -> Result<PathBuf, PlanError> {
    let mut candidate = target.to_owned();
    let mut number = 2;
    while is_any_taken(&candidate, extensions, given)? {
        candidate = append(target, format!("-{number}"));
        number += 1;
    }
    Ok(candidate)
}

fn is_any_taken(
    target: &Path,
    extensions: &[OsString],
    given: &HashSet<PathBuf>,
) -> Result<bool, PlanError> {
    for extension in extensions {
        let path = append(target, extension);
        if given.contains(&path) || is_on_disk(&path)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Unlike `Path::exists`, this counts a broken link, and doesn't take a folder it can't read to be empty.
fn is_on_disk(path: &Path) -> Result<bool, PlanError> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(source) => Err(PlanError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

/// Otherwise, an import could pick up its own copies.
pub(crate) fn check_overlap(source: &Path, import_folder: &Path) -> Result<(), PlanError> {
    let real_source = real_path(source)?;
    let real_import_folder = real_path(import_folder)?;
    if real_source.starts_with(&real_import_folder) || real_import_folder.starts_with(&real_source)
    {
        return Err(PlanError::Overlap {
            source_folder: source.to_owned(),
            import_folder: import_folder.to_owned(),
        });
    }
    Ok(())
}

/// Follows any links in a path, the end of which may not exist yet.
fn real_path(path: &Path) -> Result<PathBuf, PlanError> {
    let read_error = |source| PlanError::Read {
        path: path.to_owned(),
        source,
    };
    let absolute = path::absolute(path).map_err(read_error)?;
    for ancestor in absolute.ancestors() {
        match ancestor.canonicalize() {
            Ok(real) => {
                let rest = absolute.strip_prefix(ancestor).unwrap_or(Path::new(""));
                return Ok(real.join(rest));
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(read_error(error)),
        }
    }
    Ok(absolute)
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use jiff::civil::date;
    use tempfile::TempDir;

    use super::*;

    /// A temporary folder with a `card` to import from. The import folder, `photos`, doesn't exist yet.
    struct Folders {
        root: TempDir,
    }

    impl Folders {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            fs::create_dir(root.path().join("card")).unwrap();
            Self { root }
        }

        fn card(&self) -> PathBuf {
            self.root.path().join("card")
        }

        fn photos(&self) -> PathBuf {
            self.root.path().join("photos")
        }

        /// Puts a file in the import folder.
        fn already_imported(&self, path: &str) {
            let path = self.photos().join("2026-12-26").join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "data").unwrap();
        }

        /// Plans to import these files from the card, and returns where each goes within the dated folder.
        fn plan(&self, files: &[&str]) -> Vec<(String, String)> {
            let card = self.card();
            let dated_folder = self.photos().join("2026-12-26");
            let text = |path: &Path, folder: &Path| {
                let path = path.strip_prefix(folder).unwrap();
                path.to_str().unwrap().to_owned()
            };
            let mut planned = Vec::new();
            let mut given = HashSet::new();
            for (stem, set) in group_into_sets(files.iter().map(|file| media_file(card.join(file))))
            {
                let paths = set.into_iter().map(|file| file.path).collect();
                let day = date(2026, 12, 26);
                for copy in plan_set(&card, &self.photos(), day, &stem, paths, &mut given).unwrap()
                {
                    planned.push((text(&copy.from, &card), text(&copy.to, &dated_folder)));
                }
            }
            planned
        }
    }

    fn media_file(path: PathBuf) -> MediaFile {
        MediaFile {
            kind: MediaKind::from_path(&path).unwrap(),
            path,
            size: 0,
            modified: SystemTime::UNIX_EPOCH,
        }
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected
            .iter()
            .map(|(from, to)| ((*from).to_owned(), (*to).to_owned()))
            .collect()
    }

    #[test]
    fn keeps_folders_apart_from_dcim() {
        let copies = Folders::new().plan(&[
            "DCIM/100CANON/IMG_1.JPG",
            "DCIM/101CANON/IMG_1.JPG",
            "Lamu/DCIM/a.jpg",
            "b.jpg",
        ]);
        assert_eq!(
            copies,
            pairs(&[
                ("DCIM/100CANON/IMG_1.JPG", "100CANON/IMG_1.JPG"),
                ("DCIM/101CANON/IMG_1.JPG", "101CANON/IMG_1.JPG"),
                ("Lamu/DCIM/a.jpg", "Lamu/DCIM/a.jpg"),
                ("b.jpg", "b.jpg"),
            ])
        );
    }

    #[test]
    fn numbers_a_whole_set_when_one_name_is_taken() {
        let folders = Folders::new();
        folders.already_imported("IMG_1.JPG");
        folders.already_imported("IMG_1-2.CR3");
        let copies = folders.plan(&["IMG_1.CR3", "IMG_1.JPG", "IMG_1.JPG.xmp", "IMG_2.JPG"]);
        assert_eq!(
            copies,
            pairs(&[
                ("IMG_1.CR3", "IMG_1-3.CR3"),
                ("IMG_1.JPG", "IMG_1-3.JPG"),
                ("IMG_1.JPG.xmp", "IMG_1-3.JPG.xmp"),
                ("IMG_2.JPG", "IMG_2.JPG"),
            ])
        );
    }

    #[test]
    fn two_files_never_get_the_same_name() {
        let copies = Folders::new().plan(&["100CANON/IMG_1.JPG", "DCIM/100CANON/IMG_1.JPG"]);
        assert_eq!(
            copies,
            pairs(&[
                ("100CANON/IMG_1.JPG", "100CANON/IMG_1.JPG"),
                ("DCIM/100CANON/IMG_1.JPG", "100CANON/IMG_1-2.JPG"),
            ])
        );
    }

    #[test]
    fn a_dot_in_a_name_is_kept() {
        let folders = Folders::new();
        folders.already_imported("Lamu 1.2.jpg");
        let copies = folders.plan(&["Lamu 1.2.jpg"]);
        assert_eq!(copies, pairs(&[("Lamu 1.2.jpg", "Lamu 1.2-2.jpg")]));
    }

    #[test]
    fn refuses_folders_inside_one_another() {
        let folders = Folders::new();
        let card = folders.card();
        for (source, import_folder) in [
            (card.clone(), card.clone()),
            (card.clone(), card.join("new/photos")),
            (card.clone(), folders.root.path().to_owned()),
        ] {
            let error = check_overlap(&source, &import_folder).unwrap_err();
            assert!(matches!(error, PlanError::Overlap { .. }), "{error}");
        }
        // Only the start of the name is the same.
        check_overlap(&card, &folders.root.path().join("card-copies")).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn sees_through_links_when_checking_for_overlap() {
        let folders = Folders::new();
        let link = folders.root.path().join("link");
        std::os::unix::fs::symlink(folders.card(), &link).unwrap();
        let import_folder = link.join("photos");
        let error = check_overlap(&folders.card(), &import_folder).unwrap_err();
        assert!(matches!(error, PlanError::Overlap { .. }), "{error}");
    }

    #[test]
    fn refuses_a_file_from_elsewhere() {
        let folders = Folders::new();
        let error = plan_set(
            &folders.card(),
            &folders.photos(),
            date(2026, 12, 26),
            Path::new("/elsewhere/a"),
            vec!["/elsewhere/a.jpg".into()],
            &mut HashSet::new(),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "/elsewhere/a is not in the folder being imported"
        );
    }
}
