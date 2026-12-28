//! Bringing everything new in a folder into the import folder.

pub(crate) mod plan;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs, io,
    path::{self, Path, PathBuf},
};

use jiff::{Timestamp, ZonedDateTime};
use tokio_util::sync::CancellationToken;

use crate::{
    ServerId,
    copy::{CopyError, import_file},
    database::{Database, DatabaseError},
    hash::{Checksum, hash_file},
    media::MediaKind,
    scan::{MediaFile, ScanError, scan},
};

pub use plan::PlanError;
use plan::{PlannedCopy, check_overlap, group_into_sets, plan_set, split_extension};

/// Something that happened during an import, for showing progress.
#[derive(Debug)]
pub enum ImportEvent {
    /// The scan finished, having found this many files. Each one ends up imported, skipped or failed.
    Found {
        files: usize,
    },
    /// The files that are known to have been imported before have been skipped, and this many are left.
    Remaining {
        files: usize,
    },
    /// A file is about to be checked. It is only read if it has changed since the last time.
    Hashing {
        path: PathBuf,
    },
    Importing {
        path: PathBuf,
    },
    Imported {
        from: PathBuf,
        to: PathBuf,
    },
    /// In a preview: what an import would do with this file.
    Planned {
        from: PathBuf,
        to: PathBuf,
    },
    Skipped {
        path: PathBuf,
        reason: SkipReason,
    },
    /// One file failed. The import carries on with the rest.
    Failed {
        error: FileError,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// Now or before, even if the imported file has since been deleted.
    AlreadyImported,
    /// Another file in the same import has the same contents.
    Duplicate,
    /// A sidecar whose photo or video isn't being imported.
    SidecarAlone,
    /// A comparison found it there.
    InImmich,
}

/// Why one file could not be imported.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error(transparent)]
    Scan(#[from] ScanError),
    #[error("could not read {}", path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Copy(#[from] CopyError),
}

impl FileError {
    /// The file or folder it is about, if known.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Scan(error) => error.path(),
            Self::Read { path, .. } => Some(path),
            Self::Copy(error) => Some(error.path()),
        }
    }
}

/// Why the whole import stopped.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("could not open the folder {}", path.display())]
    Source { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error(transparent)]
    Database(#[from] DatabaseError),
}

/// What to do with the files of a source, by their paths. Mostly what a comparison with Immich found out about them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Compared {
    /// What the server with this ID calls its versions of files. They count as imported, but aren't copied.
    pub matches: Option<(ServerId, HashMap<PathBuf, String>)>,
    /// Files to copy although they are in `matches`, or were in an earlier comparison.
    pub copies: HashSet<PathBuf>,
    /// To be imported, but not uploaded by themselves.
    pub passed_over: HashSet<PathBuf>,
    /// Import just this file and its sidecars, if given.
    pub only: Option<PathBuf>,
}

impl Compared {
    /// Whether the import looks at a file at all.
    fn considers(&self, file: &MediaFile) -> bool {
        self.only.as_ref().is_none_or(|only| {
            let is_its_sidecar = file.kind == MediaKind::Sidecar
                && split_extension(&file.path).0 == split_extension(only).0;
            file.path == *only || is_its_sidecar
        })
    }

    /// Whether a file isn't copied, as Immich has it.
    fn leaves(&self, path: &Path) -> bool {
        let is_match = |(_, asset_ids): &(_, HashMap<PathBuf, _>)| asset_ids.contains_key(path);
        self.matches.as_ref().is_some_and(is_match) && !self.copies.contains(path)
    }
}

/// How many files ended each way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    /// In a preview, how many would be.
    pub imported: usize,
    pub skipped: usize,
    pub failed: usize,
    /// Whether it was cancelled before every file was dealt with.
    pub is_cancelled: bool,
}

/// Imports the files in `source` that were never imported before, one at a time. `now` decides the folder they go in.
///
/// Files that belong together, such as a photo and its sidecar, form a set. Each set is checked and imported before the
/// next one is read. Cancelling leaves the remaining sets for the next import, and never splits one.
///
/// This reads every file in `source` that it hasn't read before, so it can take minutes and must not run on a thread
/// that has to stay responsive.
///
/// # Errors
///
/// Returns an error if `source` isn't there, if one folder is inside the other, if the import folder can't be read, or
/// if the database fails. Problems with single files are sent as events.
pub fn import(
    database: &Database,
    source: &Path,
    import_folder: &Path,
    now: &ZonedDateTime,
    cancel: &CancellationToken,
    on_event: impl FnMut(ImportEvent),
) -> Result<Summary, ImportError> {
    let compared = Compared::default();
    import_compared(
        &compared,
        database,
        source,
        import_folder,
        now,
        cancel,
        on_event,
    )
}

/// Does the same as [`import`], going by what is known about the files from a comparison with Immich.
///
/// Files that are there already still have to be read once, to recognise them later. That is left until the end.
///
/// # Errors
///
/// Returns an error in the same cases as [`import`].
pub fn import_compared(
    compared: &Compared,
    database: &Database,
    source: &Path,
    import_folder: &Path,
    now: &ZonedDateTime,
    cancel: &CancellationToken,
    on_event: impl FnMut(ImportEvent),
) -> Result<Summary, ImportError> {
    run(
        Mode::Import(compared),
        database,
        source,
        import_folder,
        now,
        cancel,
        on_event,
    )
}

/// Works out what [`import`] would do, without copying anything or recording it as imported.
///
/// Files are read as they would be for an import, and their checksums are saved, so an import afterwards doesn't have
/// to check them again. It can still choose other names, if the day or the import folder has changed by then.
///
/// # Errors
///
/// Returns an error in the same cases as [`import`].
pub fn preview(
    database: &Database,
    source: &Path,
    import_folder: &Path,
    now: &ZonedDateTime,
    cancel: &CancellationToken,
    on_event: impl FnMut(ImportEvent),
) -> Result<Summary, ImportError> {
    run(
        Mode::Preview,
        database,
        source,
        import_folder,
        now,
        cancel,
        on_event,
    )
}

#[derive(Debug, Clone, Copy)]
enum Mode<'a> {
    Import(&'a Compared),
    Preview,
}

fn run(
    mode: Mode<'_>,
    database: &Database,
    source: &Path,
    import_folder: &Path,
    now: &ZonedDateTime,
    cancel: &CancellationToken,
    on_event: impl FnMut(ImportEvent),
) -> Result<Summary, ImportError> {
    // Recorded with each file, so it has to make sense from any folder.
    let source = path::absolute(source).map_err(|error| PlanError::Read {
        path: source.to_owned(),
        source: error,
    })?;
    // The scan would report this as one file that failed.
    if let Err(error) = fs::metadata(&source) {
        return Err(ImportError::Source {
            path: source,
            source: error,
        });
    }
    check_overlap(&source, import_folder)?;
    let mut progress = Progress {
        on_event,
        cancel,
        summary: Summary::default(),
    };

    let nothing = Compared::default();
    let compared = match mode {
        Mode::Import(compared) => compared,
        Mode::Preview => &nothing,
    };
    let files = find_files(&source, compared, &mut progress);
    let sets = group_into_sets(files);
    let mut sets = skip_known(database, &source, sets, compared, &mut progress)?;
    // `false` comes first.
    sets.sort_by_key(|(_, set)| {
        set.iter()
            .all(|file| file.kind == MediaKind::Sidecar || compared.leaves(&file.path))
    });
    let mut checksums = HashSet::new();
    let mut names = HashSet::new();
    for (stem, set) in sets {
        if progress.should_stop() {
            break;
        }
        let new = keep_new(
            database,
            &source,
            set,
            compared,
            &mut checksums,
            &mut progress,
        )?;
        if new.is_empty() {
            continue;
        }
        // Checking a long video can take a while.
        if progress.should_stop() {
            break;
        }
        for copy in plan_set(&source, import_folder, now.date(), &stem, new, &mut names)? {
            let event = match mode {
                Mode::Import(compared) => {
                    let path = copy.from.clone();
                    let is_passed_over = compared.passed_over.contains(&path);
                    progress.report(ImportEvent::Importing { path });
                    import_and_record(database, import_folder, now, copy, is_passed_over)?
                }
                Mode::Preview => ImportEvent::Planned {
                    from: copy.from,
                    to: copy.to,
                },
            };
            progress.report(event);
        }
    }
    Ok(progress.summary)
}

/// Returns how it went, as an event to report. Only a problem with the database is an error.
fn import_and_record(
    database: &Database,
    import_folder: &Path,
    now: &ZonedDateTime,
    PlannedCopy { from, to }: PlannedCopy,
    is_passed_over: bool,
) -> Result<ImportEvent, DatabaseError> {
    let checksum = match import_file(&from, &to) {
        Ok(checksum) => checksum,
        Err(error) => {
            let error = error.into();
            return Ok(ImportEvent::Failed { error });
        }
    };
    if MediaKind::from_path(&from) != Some(MediaKind::Sidecar) {
        // First, so that the file can't end up without it.
        if is_passed_over {
            database.record_passed_over(&checksum)?;
        }
        let import_path = to.strip_prefix(import_folder).unwrap_or(&to);
        database.record_import(&checksum, &from, import_path, now.timestamp())?;
        // Saves the library and the sync from reading the copy again. If this can't look at it, they will.
        if let Some(Ok(copy)) = scan(&to).next() {
            database.save_checksum(import_folder, &copy, &checksum)?;
        }
    }
    Ok(ImportEvent::Imported { from, to })
}

/// Sends events and keeps count of the outcomes.
struct Progress<'a, F> {
    on_event: F,
    cancel: &'a CancellationToken,
    summary: Summary,
}

impl<F: FnMut(ImportEvent)> Progress<'_, F> {
    fn report(&mut self, event: ImportEvent) {
        match event {
            ImportEvent::Imported { .. } | ImportEvent::Planned { .. } => {
                self.summary.imported += 1;
            }
            ImportEvent::Skipped { .. } => self.summary.skipped += 1,
            ImportEvent::Failed { .. } => self.summary.failed += 1,
            ImportEvent::Found { .. }
            | ImportEvent::Remaining { .. }
            | ImportEvent::Hashing { .. }
            | ImportEvent::Importing { .. } => {}
        }
        (self.on_event)(event);
    }

    /// Whether to stop now. This is also what marks the summary as cancelled.
    fn should_stop(&mut self) -> bool {
        self.summary.is_cancelled = self.cancel.is_cancelled();
        self.summary.is_cancelled
    }
}

fn find_files(
    source: &Path,
    compared: &Compared,
    progress: &mut Progress<'_, impl FnMut(ImportEvent)>,
) -> Vec<MediaFile> {
    let mut files = Vec::new();
    for result in scan(source) {
        match result {
            Ok(file) if compared.considers(&file) => files.push(file),
            Ok(_) => {}
            Err(error) => {
                let error = error.into();
                progress.report(ImportEvent::Failed { error });
            }
        }
    }
    progress.report(ImportEvent::Found { files: files.len() });
    files
}

/// Leaves out the files that are known to have been imported before, without reading any. The rest may still turn out to
/// have been imported, such as from another card.
///
/// Sidecars are left out if no photo or video of their set remains.
fn skip_known(
    database: &Database,
    source: &Path,
    sets: BTreeMap<PathBuf, Vec<MediaFile>>,
    compared: &Compared,
    progress: &mut Progress<'_, impl FnMut(ImportEvent)>,
) -> Result<Vec<(PathBuf, Vec<MediaFile>)>, DatabaseError> {
    let mut remaining = Vec::new();
    for (stem, set) in sets {
        let mut unknown = Vec::new();
        for file in set {
            let is_known = file.kind != MediaKind::Sidecar
                && match database.saved_checksum(source, &file)? {
                    Some(checksum) => is_done(database, compared, &file.path, &checksum)?,
                    None => false,
                };
            if is_known {
                progress.report(ImportEvent::Skipped {
                    path: file.path,
                    reason: SkipReason::AlreadyImported,
                });
            } else {
                unknown.push(file);
            }
        }
        if unknown.iter().any(|file| file.kind != MediaKind::Sidecar) {
            remaining.push((stem, unknown));
            continue;
        }
        for sidecar in unknown {
            progress.report(ImportEvent::Skipped {
                path: sidecar.path,
                reason: SkipReason::SidecarAlone,
            });
        }
    }
    let files = remaining.iter().map(|(_, set)| set.len()).sum();
    progress.report(ImportEvent::Remaining { files });
    Ok(remaining)
}

/// Whether nothing is left to do for a file, as it was imported before.
fn is_done(
    database: &Database,
    compared: &Compared,
    path: &Path,
    checksum: &Checksum,
) -> Result<bool, DatabaseError> {
    let is_to_be_copied = compared.copies.contains(path) && database.is_uncopied(checksum)?;
    Ok(!is_to_be_copied && database.is_imported(checksum)?)
}

/// Leaves out the files of a set that were imported before, or that are the same as one checked earlier in this import.
/// `checksums` holds those of every file checked so far.
///
/// Sidecars are kept if any other file in the set is. Their own contents don't matter, because the sidecars of two
/// photos can be identical.
fn keep_new(
    database: &Database,
    source: &Path,
    set: Vec<MediaFile>,
    compared: &Compared,
    checksums: &mut HashSet<Checksum>,
    progress: &mut Progress<'_, impl FnMut(ImportEvent)>,
) -> Result<Vec<PathBuf>, DatabaseError> {
    let (sidecars, media): (Vec<_>, Vec<_>) = set
        .into_iter()
        .partition(|file| file.kind == MediaKind::Sidecar);

    let mut new = Vec::new();
    for file in media {
        let path = file.path.clone();
        progress.report(ImportEvent::Hashing { path: path.clone() });
        let saved = database.saved_checksum(source, &file)?;
        let checksum = match saved.map_or_else(|| hash_file(&path), Ok) {
            Ok(checksum) => checksum,
            Err(source) => {
                let error = FileError::Read { path, source };
                progress.report(ImportEvent::Failed { error });
                continue;
            }
        };
        if saved.is_none() {
            database.save_checksum(source, &file, &checksum)?;
        }
        // Asked first, as the database already has the files imported a moment ago.
        if !checksums.insert(checksum) {
            let reason = SkipReason::Duplicate;
            progress.report(ImportEvent::Skipped { path, reason });
        } else if is_done(database, compared, &path, &checksum)? {
            let reason = SkipReason::AlreadyImported;
            progress.report(ImportEvent::Skipped { path, reason });
        } else {
            if let Some((server, asset_ids)) = &compared.matches
                && let Some(asset_id) = asset_ids.get(&path)
            {
                database.record_match(server, &checksum, asset_id)?;
            }
            if compared.leaves(&path) {
                database.record_uncopied(&checksum, &path, Timestamp::now())?;
                let reason = SkipReason::InImmich;
                progress.report(ImportEvent::Skipped { path, reason });
            } else {
                new.push(path);
            }
        }
    }

    let has_new_media = !new.is_empty();
    for MediaFile { path, .. } in sidecars {
        if has_new_media {
            new.push(path);
        } else {
            let reason = SkipReason::SidecarAlone;
            progress.report(ImportEvent::Skipped { path, reason });
        }
    }
    Ok(new)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::database::Withheld;

    /// A temporary folder with a `card` to import from, a `photos` folder to import into, and a database.
    struct Setup {
        root: TempDir,
        database: Database,
    }

    impl Setup {
        fn new(files: &[(&str, &str)]) -> Self {
            let root = tempfile::tempdir().unwrap();
            let database = Database::open(&root.path().join("state.db")).unwrap();
            let setup = Self { root, database };
            fs::create_dir(setup.card()).unwrap();
            for (name, contents) in files {
                setup.add(name, contents);
            }
            setup
        }

        fn card(&self) -> PathBuf {
            self.root.path().join("card")
        }

        fn photos(&self) -> PathBuf {
            self.root.path().join("photos")
        }

        fn add(&self, name: &str, contents: &str) {
            let path = self.card().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
        }

        /// Imports the card on this day, and returns the summary with a line for each event.
        fn import(&self, day: &str) -> (Summary, Vec<String>) {
            let now: ZonedDateTime = format!("{day}T23:30[Africa/Nairobi]").parse().unwrap();
            let mut events = Vec::new();
            let summary = import(
                &self.database,
                &self.card(),
                &self.photos(),
                &now,
                &CancellationToken::new(),
                |event| {
                    events.push(self.describe(&event));
                },
            )
            .unwrap();
            (summary, events)
        }

        fn describe(&self, event: &ImportEvent) -> String {
            let name = |path: &Path| {
                let path = path.strip_prefix(self.root.path()).unwrap();
                path.to_str().unwrap().to_owned()
            };
            match event {
                ImportEvent::Found { files } => format!("found {files}"),
                ImportEvent::Remaining { files } => format!("{files} remaining"),
                ImportEvent::Hashing { path } => format!("hashing {}", name(path)),
                ImportEvent::Importing { path } => format!("importing {}", name(path)),
                ImportEvent::Imported { to, .. } => format!("imported {}", name(to)),
                ImportEvent::Planned { to, .. } => format!("planned {}", name(to)),
                ImportEvent::Skipped { path, reason } => {
                    format!("skipped {}: {reason:?}", name(path))
                }
                ImportEvent::Failed { error } => {
                    format!("failed: {error}").replace(self.root.path().to_str().unwrap(), "")
                }
            }
        }
    }

    fn summary(imported: usize, skipped: usize, failed: usize) -> Summary {
        Summary {
            imported,
            skipped,
            failed,
            is_cancelled: false,
        }
    }

    #[test]
    fn cancelling_leaves_the_rest_for_the_next_import() {
        let setup = Setup::new(&[("a.jpg", "a"), ("a.xmp", "sidecar"), ("b.jpg", "b")]);
        let now: ZonedDateTime = "2026-12-26T12:00[Africa/Nairobi]".parse().unwrap();
        let cancel = CancellationToken::new();
        let cancel_on_copy = |event| {
            if matches!(event, ImportEvent::Importing { .. }) {
                cancel.cancel();
            }
        };
        let (card, photos) = (setup.card(), setup.photos());
        let result = import(
            &setup.database,
            &card,
            &photos,
            &now,
            &cancel,
            cancel_on_copy,
        );
        let cancelled = Summary {
            is_cancelled: true,
            // The sidecar comes too, as it would be left out next time.
            ..summary(2, 0, 0)
        };
        assert_eq!(result.unwrap(), cancelled);

        assert_eq!(setup.import("2026-12-26").0, summary(1, 2, 0));
    }

    #[test]
    fn cancelling_during_the_check_imports_nothing() {
        let setup = Setup::new(&[("a.jpg", "a"), ("a.xmp", "sidecar"), ("b.jpg", "b")]);
        let now: ZonedDateTime = "2026-12-26T12:00[Africa/Nairobi]".parse().unwrap();
        let cancel = CancellationToken::new();
        let cancel_on_check = |event| {
            if matches!(event, ImportEvent::Hashing { .. }) {
                cancel.cancel();
            }
        };
        let (card, photos) = (setup.card(), setup.photos());
        let result = import(
            &setup.database,
            &card,
            &photos,
            &now,
            &cancel,
            cancel_on_check,
        );
        let cancelled = Summary {
            is_cancelled: true,
            ..summary(0, 0, 0)
        };
        assert_eq!(result.unwrap(), cancelled);
        assert!(!photos.exists());
    }

    #[test]
    fn imports_what_is_new_and_says_so() {
        let setup = Setup::new(&[("DCIM/100CANON/IMG_1.JPG", "one")]);
        let (result, events) = setup.import("2026-12-26");
        assert_eq!(result, summary(1, 0, 0));
        assert_eq!(
            events,
            [
                "found 1",
                "1 remaining",
                "hashing card/DCIM/100CANON/IMG_1.JPG",
                "importing card/DCIM/100CANON/IMG_1.JPG",
                "imported photos/2026-12-26/100CANON/IMG_1.JPG",
            ]
        );
    }

    #[test]
    fn imports_each_set_before_checking_the_next() {
        let setup = Setup::new(&[("a.cr3", "raw"), ("a.jpg", "jpeg"), ("b.jpg", "b")]);
        let (_, events) = setup.import("2026-12-26");
        let position = |event: &str| events.iter().position(|e| e == event).unwrap();
        let first_import = position("importing card/a.cr3").min(position("importing card/a.jpg"));
        assert!(position("hashing card/a.cr3") < first_import);
        assert!(position("hashing card/a.jpg") < first_import);
        assert!(position("imported photos/2026-12-26/a.cr3") < position("hashing card/b.jpg"));
        assert!(position("imported photos/2026-12-26/a.jpg") < position("hashing card/b.jpg"));
    }

    #[test]
    fn cancelling_during_a_later_check_keeps_what_was_imported() {
        let setup = Setup::new(&[("a.jpg", "a"), ("b.jpg", "b"), ("c.jpg", "c")]);
        let now: ZonedDateTime = "2026-12-26T12:00[Africa/Nairobi]".parse().unwrap();
        let cancel = CancellationToken::new();
        let result = import(
            &setup.database,
            &setup.card(),
            &setup.photos(),
            &now,
            &cancel,
            |event| {
                if matches!(event, ImportEvent::Hashing { path } if path.ends_with("b.jpg")) {
                    cancel.cancel();
                }
            },
        );
        let cancelled = Summary {
            is_cancelled: true,
            ..summary(1, 0, 0)
        };
        assert_eq!(result.unwrap(), cancelled);
        assert_eq!(setup.import("2026-12-26").0, summary(2, 1, 0));
    }

    #[test]
    fn a_second_import_brings_only_what_was_added() {
        let setup = Setup::new(&[("a.jpg", "one")]);
        setup.import("2026-12-26");
        setup.add("b.jpg", "two");

        let (result, events) = setup.import("2026-12-27");

        assert_eq!(result, summary(1, 1, 0));
        assert_eq!(
            events[..3],
            [
                "found 2",
                "skipped card/a.jpg: AlreadyImported",
                "1 remaining"
            ]
        );
        assert!(!setup.photos().join("2026-12-27/a.jpg").exists());
        assert!(setup.photos().join("2026-12-27/b.jpg").exists());
    }

    #[test]
    fn a_deleted_photo_does_not_come_back() {
        let setup = Setup::new(&[("a.jpg", "one")]);
        setup.import("2026-12-26");
        fs::remove_dir_all(setup.photos()).unwrap();
        assert_eq!(setup.import("2026-12-26").0, summary(0, 1, 0));
        assert!(!setup.photos().exists());
    }

    #[test]
    fn goes_by_what_a_comparison_found() {
        let setup = Setup::new(&[
            ("a.jpg", "a"),
            ("a.xmp", "about a"),
            ("b.jpg", "b"),
            ("c.jpg", "c"),
        ]);
        let path = |name| setup.card().join(name);
        let server: ServerId = "home".parse().unwrap();
        let mut skipped = Vec::new();
        let mut import = |compared: &Compared| {
            skipped.clear();
            let summary = import_compared(
                compared,
                &setup.database,
                &setup.card(),
                &setup.photos(),
                &"2026-10-11T23:30[Africa/Nairobi]".parse().unwrap(),
                &CancellationToken::new(),
                |event| {
                    if let ImportEvent::Skipped { reason, .. } = event {
                        skipped.push(reason);
                    }
                },
            )
            .unwrap();
            (summary.imported, skipped.clone())
        };
        let asset_ids = HashMap::from([(path("a.jpg"), "1".to_owned())]);
        let (imported, skipped) = import(&Compared {
            matches: Some((server.clone(), asset_ids)),
            passed_over: HashSet::from([path("b.jpg")]),
            ..Compared::default()
        });
        assert_eq!(imported, 2);
        assert_eq!(skipped, [SkipReason::InImmich, SkipReason::SidecarAlone]);

        let withheld: Vec<_> = scan(&setup.photos())
            .map(|file| {
                let file = file.unwrap();
                let checksum = hash_file(&file.path).unwrap();
                let photos = setup.photos();
                setup
                    .database
                    .withheld(&server, &photos, &file, &checksum)
                    .unwrap()
            })
            .collect();
        assert_eq!(withheld.len(), 2);
        assert_eq!(
            withheld.iter().flatten().collect::<Vec<_>>(),
            [&Withheld::PassedOver]
        );

        let a = hash_file(&path("a.jpg")).unwrap();
        assert!(setup.database.is_matched(&server, &a).unwrap());
        assert!(setup.database.is_uncopied(&a).unwrap());
        assert_eq!(import(&Compared::default()).0, 0);
        // The user wants the photo in the library after all, with its sidecar.
        let copies = Compared {
            copies: HashSet::from([path("a.jpg"), path("b.jpg")]),
            ..Compared::default()
        };
        assert_eq!(import(&copies).0, 2);
        assert!(!setup.database.is_uncopied(&a).unwrap());
        assert!(setup.database.is_matched(&server, &a).unwrap());
        assert_eq!(import(&copies).0, 0);
    }

    #[test]
    fn a_single_file_is_imported_with_its_sidecar() {
        let setup = Setup::new(&[
            ("a.jpg", "a"),
            ("a.raf", "raw"),
            ("a.xmp", "about a"),
            ("b.jpg", "b"),
        ]);
        let compared = Compared {
            only: Some(setup.card().join("a.jpg")),
            ..Compared::default()
        };
        let result = import_compared(
            &compared,
            &setup.database,
            &setup.card(),
            &setup.photos(),
            &"2026-10-11T23:30[Africa/Nairobi]".parse().unwrap(),
            &CancellationToken::new(),
            |_| {},
        );
        assert_eq!(result.unwrap(), summary(2, 0, 0));
        let day = setup.photos().join("2026-10-11");
        assert!(day.join("a.jpg").exists() && day.join("a.xmp").exists());
        assert!(!day.join("a.raf").exists());
    }

    #[test]
    fn a_rejected_match_is_new_again() {
        let setup = Setup::new(&[("a.jpg", "a")]);
        let path = setup.card().join("a.jpg");
        let checksum = hash_file(&path).unwrap();
        let (database, server) = (&setup.database, "home".parse().unwrap());
        database.record_match(&server, &checksum, "1").unwrap();
        database
            .record_uncopied(&checksum, &path, Timestamp::now())
            .unwrap();
        assert!(database.is_on_any_server(&checksum).unwrap());

        database.reject_match(&checksum).unwrap();
        assert!(database.is_match_rejected(&checksum).unwrap());
        assert!(!database.is_matched(&server, &checksum).unwrap());
        assert!(!database.is_on_any_server(&checksum).unwrap());
        let (summary, _) = setup.import("2026-10-12");
        assert_eq!(summary.imported, 1);
        // It has been copied by now, so that is remembered.
        database.reject_match(&checksum).unwrap();
        assert!(database.is_imported(&checksum).unwrap());
    }

    #[test]
    fn the_same_photo_twice_is_imported_once() {
        let setup = Setup::new(&[("a.jpg", "same"), ("b.jpg", "same")]);
        let (result, events) = setup.import("2026-12-26");
        assert_eq!(result, summary(1, 1, 0));
        assert!(events.contains(&"skipped card/b.jpg: Duplicate".to_owned()));
    }

    #[test]
    fn a_reused_name_gets_a_number() {
        let setup = Setup::new(&[("IMG_1.JPG", "one")]);
        setup.import("2026-12-26");
        fs::remove_file(setup.card().join("IMG_1.JPG")).unwrap();
        setup.add("IMG_1.JPG", "two");

        assert_eq!(setup.import("2026-12-26").0, summary(1, 0, 0));

        let day = setup.photos().join("2026-12-26");
        assert_eq!(fs::read_to_string(day.join("IMG_1.JPG")).unwrap(), "one");
        assert_eq!(fs::read_to_string(day.join("IMG_1-2.JPG")).unwrap(), "two");
    }

    #[test]
    fn sidecars_go_with_their_photos() {
        let setup = Setup::new(&[
            ("a.jpg", "one"),
            ("a.xmp", "same edits"),
            ("b.jpg", "two"),
            ("b.jpg.xmp", "same edits"),
            ("alone.xmp", "edits"),
        ]);
        assert_eq!(setup.import("2026-12-26").0, summary(4, 1, 0));
        assert!(setup.photos().join("2026-12-26/b.jpg.xmp").exists());
        // Nothing is new, so the sidecars stay behind too.
        assert_eq!(setup.import("2026-12-27").0, summary(0, 5, 0));
    }

    #[cfg(unix)]
    #[test]
    fn carries_on_after_a_file_that_cannot_be_read() {
        use std::os::unix::fs::PermissionsExt;

        let setup = Setup::new(&[("a.jpg", "one"), ("b.jpg", "two")]);
        let unreadable = fs::Permissions::from_mode(0o000);
        fs::set_permissions(setup.card().join("a.jpg"), unreadable).unwrap();
        let (result, events) = setup.import("2026-12-26");
        assert_eq!(result, summary(1, 0, 1));
        assert!(events.contains(&"failed: could not read /card/a.jpg".to_owned()));
    }

    #[cfg(unix)]
    #[test]
    fn reads_only_files_that_changed() {
        use std::os::unix::fs::PermissionsExt;

        let setup = Setup::new(&[("a.jpg", "one"), ("b.jpg", "two")]);
        setup.import("2026-12-26");
        setup.add("b.jpg", "changed");
        for name in ["a.jpg", "b.jpg"] {
            // Makes reading fail, but leaves the modified time alone.
            let unreadable = fs::Permissions::from_mode(0o000);
            fs::set_permissions(setup.card().join(name), unreadable).unwrap();
        }

        let (result, events) = setup.import("2026-12-27");

        assert_eq!(result, summary(0, 1, 1));
        assert!(events.contains(&"skipped card/a.jpg: AlreadyImported".to_owned()));
        assert!(events.contains(&"failed: could not read /card/b.jpg".to_owned()));
    }

    #[test]
    fn a_preview_matches_the_import_but_changes_nothing() {
        let setup = Setup::new(&[
            ("100CANON/IMG_1.JPG", "one"),
            // Goes to the same place as the one above, so it gets a number.
            ("DCIM/100CANON/IMG_1.JPG", "two"),
            ("DCIM/100CANON/IMG_1.xmp", "edits"),
            ("DCIM/100CANON/IMG_2.JPG", "one"),
        ]);
        let now: ZonedDateTime = "2026-12-26T12:00[Africa/Nairobi]".parse().unwrap();
        let mut planned = Vec::new();
        let result = preview(
            &setup.database,
            &setup.card(),
            &setup.photos(),
            &now,
            &CancellationToken::new(),
            |event| planned.push(setup.describe(&event)),
        );
        assert_eq!(result.unwrap(), summary(3, 1, 0));
        assert!(!setup.photos().exists());

        let (result, events) = setup.import("2026-12-26");
        assert_eq!(result, summary(3, 1, 0));
        let is_result = |event: &String| !event.starts_with("importing ");
        let imported: Vec<_> = events.into_iter().filter(is_result).collect();
        let planned: Vec<_> = planned
            .iter()
            .map(|event| event.replace("planned ", "imported "))
            .collect();
        assert_eq!(planned, imported);
        assert!(planned.contains(&"imported photos/2026-12-26/100CANON/IMG_1-2.xmp".to_owned()));
    }

    #[test]
    fn a_cancelled_import_remembers_what_it_read() {
        let setup = Setup::new(&[("a.jpg", "one")]);
        let now: ZonedDateTime = "2026-12-26T12:00[Africa/Nairobi]".parse().unwrap();
        let cancel = CancellationToken::new();
        let (card, photos) = (setup.card(), setup.photos());
        let on_event = |event| {
            if matches!(event, ImportEvent::Hashing { .. }) {
                cancel.cancel();
            }
        };
        import(&setup.database, &card, &photos, &now, &cancel, on_event).unwrap();
        assert!(!photos.exists());

        let file = scan(&card).next().unwrap().unwrap();
        let saved = setup.database.saved_checksum(&card, &file).unwrap();
        assert_eq!(saved, Some(hash_file(&file.path).unwrap()));
        assert_eq!(setup.import("2026-12-26").0, summary(1, 0, 0));
    }

    #[test]
    fn an_imported_copy_does_not_have_to_be_read_again() {
        let setup = Setup::new(&[("DCIM/a.jpg", "one")]);
        setup.import("2026-12-26");
        let copy = scan(&setup.photos()).next().unwrap().unwrap();
        let saved = setup.database.saved_checksum(&setup.photos(), &copy);
        assert_eq!(saved.unwrap(), Some(hash_file(&copy.path).unwrap()));
    }

    #[test]
    fn refuses_to_import_into_the_source() {
        let setup = Setup::new(&[("a.jpg", "one")]);
        let inside = setup.card().join("photos");
        let mut events = 0;
        let result = import(
            &setup.database,
            &setup.card(),
            &inside,
            &ZonedDateTime::now(),
            &CancellationToken::new(),
            |_| events += 1,
        );
        assert!(matches!(
            result,
            Err(ImportError::Plan(PlanError::Overlap { .. }))
        ));
        assert_eq!(events, 0, "no file should have been read");
    }
}
