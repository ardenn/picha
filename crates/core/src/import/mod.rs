//! Bringing everything new in a folder into the import folder.

pub(crate) mod plan;
mod tally;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs, io,
    ops::ControlFlow,
    path::{self, Path, PathBuf},
    time::Instant,
};

use jiff::{Timestamp, ZonedDateTime};
use tokio_util::sync::CancellationToken;

use crate::{
    ServerId,
    copy::{CopyError, CopyStep, import_file},
    database::{Database, DatabaseError, FileResult, JobKind, LeftOut, Source},
    hash::{Checksum, copy_and_hash},
    media::MediaKind,
    recorder::Recorder,
    scan::{MediaFile, ScanError, scan},
};

pub use plan::PlanError;
use plan::{PlannedCopy, check_overlap, group_into_sets, plan_set, split_extension};
use tally::Tally;
pub use tally::{FileReading, Reading, ReadingPace, Step};

/// Something that happened during an import, for showing progress.
#[derive(Debug)]
pub enum ImportEvent {
    /// The job was added to the history with this ID.
    Recorded {
        job: i64,
    },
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
    /// How far it has got by size. Comes after [`Remaining`](Self::Remaining), at most ten times a second from then on,
    /// and once more at the end.
    Reading(Reading),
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
    /// The user doesn't want it, as this import was told.
    Declined,
    /// The user didn't want it in an earlier import.
    DeclinedBefore,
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
    /// The same, but because the user chose that.
    pub left_out: HashSet<PathBuf>,
    /// Not to be imported, now or later. They are read to recognise them, but aren't copied.
    pub declined: HashSet<PathBuf>,
    /// Look at just these files and their sidecars, if given. That includes those that were declined before.
    pub only: Option<HashSet<PathBuf>>,
}

impl Compared {
    /// Whether the import looks at a file at all.
    fn considers(&self, file: &MediaFile) -> bool {
        self.only.as_ref().is_none_or(|only| {
            let stem = split_extension(&file.path).0;
            let is_sidecar_of = |path: &PathBuf| split_extension(path).0 == stem;
            only.contains(&file.path)
                || file.kind == MediaKind::Sidecar && only.iter().any(is_sidecar_of)
        })
    }

    /// Whether an imported file can be uploaded, and by itself. `copies` are in Immich already.
    fn is_for_upload(&self, path: &Path) -> bool {
        !is_sidecar(path) && !self.is_left_out(path)
    }

    /// Whether an imported file stays out of uploads.
    fn is_left_out(&self, path: &Path) -> bool {
        let sets = [&self.copies, &self.passed_over, &self.left_out];
        !is_sidecar(path) && sets.iter().any(|set| set.contains(path))
    }

    /// Whether nothing is to be imported, and it is only about files that the user doesn't want.
    #[must_use]
    pub fn only_declines(&self) -> bool {
        self.only.as_ref() == Some(&self.declined)
    }

    /// Whether a file isn't copied, as Immich has it or the user doesn't want it.
    fn leaves(&self, path: &Path) -> bool {
        self.declined.contains(path) || self.has_match(path)
    }

    /// Whether a file isn't copied, as Immich has it.
    fn has_match(&self, path: &Path) -> bool {
        let is_match = |(_, asset_ids): &(_, HashMap<PathBuf, _>)| asset_ids.contains_key(path);
        self.matches.as_ref().is_some_and(is_match) && !self.copies.contains(path)
    }
}

/// How many files ended each way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    /// In a preview, how many would be.
    pub imported: usize,
    /// How many of those are there to be uploaded. That leaves out sidecars, and what isn't uploaded by itself. Stays 0 in
    /// a preview.
    pub for_upload: usize,
    /// How many of those are photos and videos that aren't uploaded by themselves.
    pub left_out: usize,
    pub skipped: usize,
    /// How many of those that were skipped the user didn't want, as this import was told.
    pub declined: usize,
    pub failed: usize,
    /// Whether it was cancelled before every file was dealt with.
    pub is_cancelled: bool,
}

/// Imports the files in `source` that were never imported before, one at a time. `now` decides the folder they go in.
///
/// Files that belong together, such as a photo and its sidecar, form a set. Each set is checked and imported before the
/// next one is read. Cancelling leaves the remaining sets for the next import, and never splits one. It stops within a
/// file, unless another file of its set was copied already.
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

impl Mode<'_> {
    /// How much copying a file will have to read, as far as is known before it has been checked.
    fn copy_size(self, file: &MediaFile) -> u64 {
        match self {
            Self::Import(compared) if !compared.leaves(&file.path) => file.size,
            Self::Import(_) | Self::Preview => 0,
        }
    }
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
    let recorder = match mode {
        Mode::Import(_) => {
            let name = source_name(database, &source)?;
            Recorder::start(database, JobKind::Import, &name, &source, None)?
        }
        Mode::Preview => Recorder::off(),
    };
    let mut progress = Progress {
        on_event,
        cancel,
        summary: Summary::default(),
        tally: Tally::default(),
        recorder,
    };
    if let Some(job) = progress.recorder.job() {
        progress.report(ImportEvent::Recorded { job });
    }
    let result = import_sets(mode, database, &source, import_folder, now, &mut progress);
    let result = result.map(|()| progress.summary);
    progress
        .recorder
        .end(database, result, |summary| summary.is_cancelled)
}

fn is_sidecar(path: &Path) -> bool {
    MediaKind::from_path(path) == Some(MediaKind::Sidecar)
}

/// What the user calls a source, or the name of its folder if it isn't saved as one.
fn source_name(database: &Database, folder: &Path) -> Result<String, DatabaseError> {
    let sources = database.sources()?;
    let saved = sources.into_iter().find(|source| source.folder == folder);
    let source = saved.unwrap_or_else(|| Source::from_folder(folder.to_owned()));
    Ok(source.name)
}

fn import_sets(
    mode: Mode<'_>,
    database: &Database,
    source: &Path,
    import_folder: &Path,
    now: &ZonedDateTime,
    progress: &mut Progress<'_, impl FnMut(ImportEvent)>,
) -> Result<(), ImportError> {
    let nothing = Compared::default();
    let compared = match mode {
        Mode::Import(compared) => compared,
        Mode::Preview => &nothing,
    };
    let files = find_files(source, compared, progress);
    let sets = group_into_sets(files);
    let mut sets = skip_known(mode, database, source, sets, compared, progress)?;
    progress.report_reading();
    // `false` comes first.
    sets.sort_by_key(|(_, set)| {
        set.iter()
            .all(|file| file.kind == MediaKind::Sidecar || compared.leaves(&file.path))
    });
    let mut checksums = HashSet::new();
    let mut names = HashSet::new();
    'sets: for (stem, set) in sets {
        if progress.should_stop() {
            break;
        }
        let checked = keep_new(
            mode,
            database,
            source,
            set,
            compared,
            &mut checksums,
            progress,
        )?;
        let ControlFlow::Continue(new) = checked else {
            progress.should_stop();
            break;
        };
        progress.recorder.save_if_due(database)?;
        if new.is_empty() {
            continue;
        }
        // Checking a long video can take a while.
        if progress.should_stop() {
            break;
        }
        let (paths, sizes): (Vec<_>, Vec<_>) =
            new.into_iter().map(|file| (file.path, file.size)).unzip();
        let mut is_begun = false;
        // The copies are in the same order as the paths.
        let copies = plan_set(source, import_folder, now.date(), &stem, paths, &mut names)?;
        for (copy, size) in copies.into_iter().zip(sizes) {
            let event = match mode {
                Mode::Import(compared) => {
                    let path = copy.from.clone();
                    let is_for_upload = compared.is_for_upload(&path);
                    let is_left_out = compared.is_left_out(&path);
                    progress.report(ImportEvent::Importing { path });
                    let on_step = |step| {
                        let can_stop = progress.copied(step, size);
                        if is_begun {
                            ControlFlow::Continue(())
                        } else {
                            can_stop
                        }
                    };
                    let outcome =
                        import_and_record(database, import_folder, now, copy, compared, on_step)?;
                    progress.tally.end_copy(size);
                    let ControlFlow::Continue(event) = outcome else {
                        progress.should_stop();
                        break 'sets;
                    };
                    let is_imported = matches!(event, ImportEvent::Imported { .. });
                    is_begun |= is_imported;
                    progress.summary.for_upload += usize::from(is_imported && is_for_upload);
                    progress.summary.left_out += usize::from(is_imported && is_left_out);
                    event
                }
                Mode::Preview => ImportEvent::Planned {
                    from: copy.from,
                    to: copy.to,
                },
            };
            progress.report(event);
            progress.recorder.save_if_due(database)?;
        }
    }
    progress.report_reading();
    Ok(())
}

/// Returns how it went, as an event to report, or breaks if `on_step` does. Only a problem with the database is an error.
fn import_and_record(
    database: &Database,
    import_folder: &Path,
    now: &ZonedDateTime,
    PlannedCopy { from, to }: PlannedCopy,
    compared: &Compared,
    on_step: impl FnMut(CopyStep) -> ControlFlow<()>,
) -> Result<ControlFlow<(), ImportEvent>, DatabaseError> {
    let checksum = match import_file(&from, &to, on_step) {
        Ok(ControlFlow::Continue(checksum)) => checksum,
        Ok(ControlFlow::Break(())) => return Ok(ControlFlow::Break(())),
        Err(error) => {
            let error = error.into();
            return Ok(ControlFlow::Continue(ImportEvent::Failed { error }));
        }
    };
    if MediaKind::from_path(&from) != Some(MediaKind::Sidecar) {
        // First, so that the file can't end up without it.
        if compared.left_out.contains(&from) {
            database.leave_out(&checksum)?;
        } else if compared.passed_over.contains(&from) {
            database.record_passed_over(&checksum)?;
        }
        let import_path = to.strip_prefix(import_folder).unwrap_or(&to);
        database.record_import(&checksum, &from, import_path, now.timestamp())?;
        // Saves the library and the sync from reading the copy again. If this can't look at it, they will.
        if let Some(Ok(copy)) = scan(&to).next() {
            database.save_checksum(import_folder, &copy, &checksum)?;
        }
    }
    Ok(ControlFlow::Continue(ImportEvent::Imported { from, to }))
}

/// Sends events and keeps count of the outcomes.
struct Progress<'a, F> {
    on_event: F,
    cancel: &'a CancellationToken,
    summary: Summary,
    tally: Tally,
    recorder: Recorder,
}

impl<F: FnMut(ImportEvent)> Progress<'_, F> {
    fn report(&mut self, event: ImportEvent) {
        match event {
            ImportEvent::Imported { .. } | ImportEvent::Planned { .. } => {
                self.summary.imported += 1;
            }
            ImportEvent::Skipped { reason, .. } => {
                self.summary.skipped += 1;
                self.summary.declined += usize::from(reason == SkipReason::Declined);
            }
            ImportEvent::Failed { .. } => self.summary.failed += 1,
            ImportEvent::Recorded { .. }
            | ImportEvent::Found { .. }
            | ImportEvent::Remaining { .. }
            | ImportEvent::Hashing { .. }
            | ImportEvent::Importing { .. }
            | ImportEvent::Reading(_) => {}
        }
        self.record(&event);
        (self.on_event)(event);
    }

    /// Takes in what an event says about a file for the history.
    fn record(&mut self, event: &ImportEvent) {
        let (path, result) = match event {
            ImportEvent::Imported { from, .. } => (from, FileResult::Done),
            ImportEvent::Skipped { path, reason } => {
                let reason = match reason {
                    SkipReason::AlreadyImported | SkipReason::DeclinedBefore => {
                        return self.recorder.known(path);
                    }
                    SkipReason::Declined => LeftOut::Declined,
                    SkipReason::Duplicate => LeftOut::Duplicate,
                    SkipReason::SidecarAlone => LeftOut::SidecarAlone,
                    SkipReason::InImmich => LeftOut::InImmich,
                };
                (path, FileResult::LeftOut(reason))
            }
            ImportEvent::Failed { error } => return self.recorder.failed(error.path(), error),
            _ => return,
        };
        self.recorder.ended(Some(path), result);
    }

    /// Takes in that a step has read this much of a file. Breaks if it should stop there.
    fn read(&mut self, step: Step, done: u64, size: u64) -> ControlFlow<()> {
        self.tally.read(step, done, size);
        if self.tally.is_due(Instant::now()) {
            self.report_reading();
        }
        // With nothing left to read, it is quicker to finish than to do it all again next time.
        if done < size && self.cancel.is_cancelled() {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }

    /// Does the same as [`read`](Self::read) while a file is copied.
    fn copied(&mut self, step: CopyStep, size: u64) -> ControlFlow<()> {
        match step {
            CopyStep::Copying(done) => self.read(Step::Copying, done, size),
            CopyStep::Checking(done) => self.read(Step::CheckingCopy, done, size),
        }
    }

    fn report_reading(&mut self) {
        let reading = self.tally.report(Instant::now());
        self.report(ImportEvent::Reading(reading));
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
    progress.recorder.found_all(&files);
    progress.report(ImportEvent::Found { files: files.len() });
    files
}

/// Leaves out the files that are known to have been imported or declined before, without reading any. The rest may still turn out to
/// have been imported, such as from another card.
///
/// Sidecars are left out if no photo or video of their set remains.
fn skip_known(
    mode: Mode<'_>,
    database: &Database,
    source: &Path,
    sets: BTreeMap<PathBuf, Vec<MediaFile>>,
    compared: &Compared,
    progress: &mut Progress<'_, impl FnMut(ImportEvent)>,
) -> Result<Vec<(PathBuf, Vec<MediaFile>)>, DatabaseError> {
    let mut remaining = Vec::new();
    for (stem, set) in sets {
        let mut unknown = Vec::new();
        let (mut to_check, mut to_copy) = (0, 0);
        for file in set {
            let mut known = None;
            if file.kind != MediaKind::Sidecar {
                match database.saved_checksum(source, &file)? {
                    Some(checksum) => {
                        known = known_reason(database, compared, &file.path, &checksum)?;
                    }
                    None => to_check += file.size,
                }
            }
            if let Some(reason) = known {
                progress.report(ImportEvent::Skipped {
                    path: file.path,
                    reason,
                });
            } else {
                to_copy += mode.copy_size(&file);
                unknown.push(file);
            }
        }
        if unknown.iter().any(|file| file.kind != MediaKind::Sidecar) {
            progress.tally.expect_check(to_check);
            progress.tally.expect_copy(to_copy);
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

/// Why nothing is left to do for a file, if an earlier import dealt with it.
fn known_reason(
    database: &Database,
    compared: &Compared,
    path: &Path,
    checksum: &Checksum,
) -> Result<Option<SkipReason>, DatabaseError> {
    if database.is_imported(checksum)? {
        let is_to_be_copied = compared.copies.contains(path) && database.is_uncopied(checksum)?;
        return Ok((!is_to_be_copied).then_some(SkipReason::AlreadyImported));
    }
    let is_asked_for = compared
        .only
        .as_ref()
        .is_some_and(|only| only.contains(path));
    let is_declined = !is_asked_for && database.is_declined(checksum)?;
    Ok(is_declined.then_some(SkipReason::DeclinedBefore))
}

/// Leaves out the files of a set that were imported or declined before, or that are the same as one checked earlier in this import.
/// `checksums` holds those of every file checked so far.
///
/// Sidecars are kept if any other file in the set is. Their own contents don't matter, because the sidecars of two
/// photos can be identical.
///
/// Breaks if it was cancelled within a file.
fn keep_new(
    mode: Mode<'_>,
    database: &Database,
    source: &Path,
    set: Vec<MediaFile>,
    compared: &Compared,
    checksums: &mut HashSet<Checksum>,
    progress: &mut Progress<'_, impl FnMut(ImportEvent)>,
) -> Result<ControlFlow<(), Vec<MediaFile>>, DatabaseError> {
    let (sidecars, media): (Vec<_>, Vec<_>) = set
        .into_iter()
        .partition(|file| file.kind == MediaKind::Sidecar);

    let mut new = Vec::new();
    for file in media {
        let path = file.path.clone();
        progress.report(ImportEvent::Hashing { path: path.clone() });
        let saved = database.saved_checksum(source, &file)?;
        let checked = match saved {
            Some(checksum) => Ok(ControlFlow::Continue(checksum)),
            None if compared.declined.contains(&path) => check(&file, Step::Declining, progress),
            None if compared.leaves(&path) => check(&file, Step::Noting, progress),
            None => check(&file, Step::Checking, progress),
        };
        let checksum = match checked {
            Ok(ControlFlow::Continue(checksum)) => checksum,
            Ok(ControlFlow::Break(())) => return Ok(ControlFlow::Break(())),
            Err(source) => {
                progress.tally.forgo_copy(mode.copy_size(&file));
                let error = FileError::Read { path, source };
                progress.report(ImportEvent::Failed { error });
                continue;
            }
        };
        progress.recorder.hashed(&path, checksum);
        if saved.is_none() {
            database.save_checksum(source, &file, &checksum)?;
        }
        // Asked first, as the database already has the files imported a moment ago.
        if !checksums.insert(checksum) {
            progress.tally.forgo_copy(mode.copy_size(&file));
            let reason = SkipReason::Duplicate;
            progress.report(ImportEvent::Skipped { path, reason });
        } else if let Some(reason) = known_reason(database, compared, &path, &checksum)? {
            progress.tally.forgo_copy(mode.copy_size(&file));
            progress.report(ImportEvent::Skipped { path, reason });
        } else if compared.declined.contains(&path) {
            database.record_declined(&checksum)?;
            let reason = SkipReason::Declined;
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
                new.push(file);
            }
        }
    }

    let has_new_media = !new.is_empty();
    for sidecar in sidecars {
        if has_new_media {
            new.push(sidecar);
        } else {
            progress.tally.forgo_copy(mode.copy_size(&sidecar));
            let path = sidecar.path;
            let reason = SkipReason::SidecarAlone;
            progress.report(ImportEvent::Skipped { path, reason });
        }
    }
    Ok(ControlFlow::Continue(new))
}

/// Reads a file to work out its checksum. Breaks if it was cancelled before the end.
fn check(
    file: &MediaFile,
    step: Step,
    progress: &mut Progress<'_, impl FnMut(ImportEvent)>,
) -> io::Result<ControlFlow<(), Checksum>> {
    let result = fs::File::open(&file.path).and_then(|opened| {
        copy_and_hash(opened, io::sink(), |done| {
            progress.read(step, done, file.size)
        })
    });
    progress.tally.end_check(file.size);
    result
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::{
        database::{JobOutcome, Withheld},
        hash::hash_file,
    };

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
                    if !matches!(
                        event,
                        ImportEvent::Reading(_) | ImportEvent::Recorded { .. }
                    ) {
                        events.push(self.describe(&event));
                    }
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
                ImportEvent::Recorded { job } => format!("recorded as {job}"),
                ImportEvent::Found { files } => format!("found {files}"),
                ImportEvent::Remaining { files } => format!("{files} remaining"),
                ImportEvent::Hashing { path } => format!("hashing {}", name(path)),
                ImportEvent::Importing { path } => format!("importing {}", name(path)),
                ImportEvent::Reading(reading) => format!("{reading:?}"),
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

    /// The same summary, for an import that also brought in sidecars, or a preview.
    fn with_uploads(for_upload: usize, summary: Summary) -> Summary {
        Summary {
            for_upload,
            ..summary
        }
    }

    /// Every file that was imported is there to be uploaded.
    fn summary(imported: usize, skipped: usize, failed: usize) -> Summary {
        Summary {
            imported,
            for_upload: imported,
            left_out: 0,
            skipped,
            declined: 0,
            failed,
            is_cancelled: false,
        }
    }

    #[test]
    fn records_what_happened_to_each_file() {
        let files = [("a.jpg", "one"), ("b.jpg", "one"), ("c.xmp", "sidecar")];
        let setup = Setup::new(&files);
        let source = Source {
            name: "My Camera".to_owned(),
            folder: setup.card(),
        };
        setup.database.add_source(&source).unwrap();
        setup.import("2026-12-26");
        setup.import("2026-12-27");

        let jobs = setup.database.jobs(None, 10).unwrap();
        let [second, first] = &jobs[..] else {
            panic!("there should be two jobs: {jobs:?}");
        };
        assert_eq!(
            (first.kind, first.name.as_str()),
            (JobKind::Import, "My Camera")
        );
        assert_eq!(first.outcome, Some(JobOutcome::Completed));
        assert_eq!((first.done, first.bytes, first.left_out), (1, 3, 2));
        // The second time, there is nothing to say about the photos.
        assert_eq!((second.done, second.known, second.left_out), (0, 2, 1));

        let files = setup.database.job_files(first.id).unwrap();
        let checksum = hash_file(&setup.card().join("a.jpg")).unwrap();
        let expected = [
            ("a.jpg", Some(checksum), FileResult::Done),
            (
                "b.jpg",
                Some(checksum),
                FileResult::LeftOut(LeftOut::Duplicate),
            ),
            ("c.xmp", None, FileResult::LeftOut(LeftOut::SidecarAlone)),
        ];
        for (path, checksum, result) in expected {
            let file = files
                .iter()
                .find(|file| file.path.as_deref() == Some(Path::new(path)))
                .unwrap();
            assert_eq!((file.checksum, &file.result), (checksum, &result), "{path}");
        }
    }

    #[test]
    fn a_preview_is_not_recorded() {
        let setup = Setup::new(&[("a.jpg", "a")]);
        let (card, photos) = (setup.card(), setup.photos());
        let cancel = CancellationToken::new();
        let now = ZonedDateTime::now();
        preview(&setup.database, &card, &photos, &now, &cancel, |_| {}).unwrap();
        assert_eq!(setup.database.jobs(None, 10).unwrap(), []);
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
            ..with_uploads(1, summary(2, 0, 0))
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

    /// More than is read at a time.
    const LARGE: usize = 3 * 1024 * 1024;

    /// Imports the card, and cancels at the first event that `is_moment` accepts. Returns the summary, with what it had
    /// read at the start and at the end.
    fn import_until(
        setup: &Setup,
        is_moment: impl Fn(&ImportEvent) -> bool,
    ) -> (Summary, Reading, Reading) {
        let cancel = CancellationToken::new();
        let mut readings = Vec::new();
        let summary = import(
            &setup.database,
            &setup.card(),
            &setup.photos(),
            &"2026-12-26T12:00[Africa/Nairobi]".parse().unwrap(),
            &cancel,
            |event| {
                if is_moment(&event) {
                    cancel.cancel();
                }
                if let ImportEvent::Reading(reading) = event {
                    readings.push(reading);
                }
            },
        );
        (summary.unwrap(), readings[0], *readings.last().unwrap())
    }

    #[test]
    fn cancelling_stops_within_a_large_file() {
        let large = "a".repeat(LARGE);
        let setup = Setup::new(&[("a.jpg", &large)]);
        let is_check = |event: &ImportEvent| matches!(event, ImportEvent::Hashing { .. });
        let (result, _, end) = import_until(&setup, is_check);
        assert!(result.is_cancelled);
        assert!(end.done < LARGE as u64);
        let file = scan(&setup.card()).next().unwrap().unwrap();
        let saved = setup.database.saved_checksum(&setup.card(), &file);
        assert_eq!(saved.unwrap(), None);

        let is_copy = |event: &ImportEvent| matches!(event, ImportEvent::Importing { .. });
        let (result, _, end) = import_until(&setup, is_copy);
        let nothing = summary(0, 0, 0);
        let is_cancelled = true;
        assert_eq!(
            result,
            Summary {
                is_cancelled,
                ..nothing
            }
        );
        assert!((LARGE as u64..2 * LARGE as u64).contains(&end.done));
        assert_eq!(scan(&setup.photos()).count(), 0);

        assert_eq!(setup.import("2026-12-26").0, summary(1, 0, 0));
    }

    #[test]
    fn cancelling_finishes_a_set_that_was_begun() {
        let [raw, jpeg] = ["a", "b"].map(|text| text.repeat(LARGE));
        let setup = Setup::new(&[("a.cr3", &raw), ("a.jpg", &jpeg), ("b.jpg", "b")]);
        let is_second = |event: &ImportEvent| matches!(event, ImportEvent::Importing { path } if path.ends_with("a.jpg"));
        let (result, ..) = import_until(&setup, is_second);
        assert_eq!((result.imported, result.is_cancelled), (2, true));
    }

    #[test]
    fn counts_what_it_reads() {
        let setup = Setup::new(&[
            ("a.jpg", "12345"),
            ("a.xmp", "123"),
            // The same as the first, so it isn't copied.
            ("b.jpg", "12345"),
            ("b.xmp", "123"),
        ]);
        let (_, start, end) = import_until(&setup, |_| false);
        assert_eq!((start.done, start.total), (0, 26));
        assert_eq!((end.done, end.total), (18, 18));
        assert_eq!(end.file, None);

        let (_, start, end) = import_until(&setup, |_| false);
        assert_eq!((start.total, end.total), (0, 0));
    }

    #[test]
    fn a_file_that_was_checked_before_only_counts_for_copying() {
        let setup = Setup::new(&[("a.jpg", "12345")]);
        import_until(&setup, |event| matches!(event, ImportEvent::Hashing { .. }));
        let (_, start, end) = import_until(&setup, |_| false);
        assert_eq!((start.total, end.done), (5, 5));
    }

    #[test]
    fn a_file_in_immich_only_counts_for_checking() {
        let setup = Setup::new(&[("a.jpg", "12345"), ("b.jpg", "123")]);
        let asset_ids = HashMap::from([(setup.card().join("a.jpg"), "1".to_owned())]);
        let compared = Compared {
            matches: Some(("home".parse().unwrap(), asset_ids)),
            ..Compared::default()
        };
        let mut readings = Vec::new();
        import_compared(
            &compared,
            &setup.database,
            &setup.card(),
            &setup.photos(),
            &"2026-12-26T12:00[Africa/Nairobi]".parse().unwrap(),
            &CancellationToken::new(),
            |event| {
                if let ImportEvent::Reading(reading) = event {
                    readings.push((reading.done, reading.total));
                }
            },
        )
        .unwrap();
        assert_eq!(readings.first(), Some(&(0, 11)));
        assert_eq!(readings.last(), Some(&(11, 11)));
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
    fn counts_and_marks_what_is_left_out_of_uploads() {
        let names = ["a.jpg", "a.xmp", "b.jpg", "c.jpg", "d.jpg"];
        let setup = Setup::new(&names.map(|name| (name, name)));
        let set = |name| HashSet::from([setup.card().join(name)]);
        let compared = Compared {
            left_out: set("b.jpg"),
            passed_over: set("c.jpg"),
            declined: set("d.jpg"),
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
        )
        .unwrap();
        assert_eq!(
            (
                result.imported,
                result.for_upload,
                result.left_out,
                result.declined
            ),
            (4, 1, 2, 1)
        );
        let withheld = ["a.jpg", "b.jpg", "c.jpg"].map(|name| {
            let photos = setup.photos();
            let path = photos.join("2026-10-11").join(name);
            let file = scan(&path).next().unwrap().unwrap();
            let checksum = hash_file(&path).unwrap();
            let server = "home".parse().unwrap();
            let database = &setup.database;
            database
                .withheld(&server, &photos, &file, &checksum)
                .unwrap()
        });
        let expected = [None, Some(Withheld::ByUser), Some(Withheld::PassedOver)];
        assert_eq!(withheld, expected);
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
            only: Some(HashSet::from([setup.card().join("a.jpg")])),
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
        assert_eq!(result.unwrap(), with_uploads(1, summary(2, 0, 0)));
        let day = setup.photos().join("2026-10-11");
        assert!(day.join("a.jpg").exists() && day.join("a.xmp").exists());
        assert!(!day.join("a.raf").exists());
    }

    #[test]
    fn declined_files_are_left_alone_until_they_are_asked_for() {
        let setup = Setup::new(&[
            ("a.jpg", "a"),
            ("a.xmp", "about a"),
            ("b.jpg", "b"),
            ("c.jpg", "c"),
        ]);
        let run = |compared: &Compared| {
            let mut skipped = Vec::new();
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
            );
            (summary.unwrap(), skipped)
        };
        let paths = |names: &[&str]| -> HashSet<_> {
            names.iter().map(|name| setup.card().join(name)).collect()
        };
        let decline = Compared {
            declined: paths(&["a.jpg", "b.jpg"]),
            only: Some(paths(&["a.jpg", "b.jpg"])),
            ..Compared::default()
        };
        assert!(decline.only_declines());
        let (result, skipped) = run(&decline);
        assert_eq!((result.imported, result.declined), (0, 2));
        let alone = SkipReason::SidecarAlone;
        assert_eq!(skipped, [SkipReason::Declined, alone, SkipReason::Declined]);
        let job = &setup.database.jobs(None, 1).unwrap()[0];
        assert_eq!((job.done, job.left_out, job.declined), (0, 3, 2));

        // One with another name is recognised too, as it would be on another card.
        fs::rename(setup.card().join("b.jpg"), setup.card().join("d.jpg")).unwrap();
        let (result, skipped) = run(&Compared::default());
        assert_eq!(result.imported, 1);
        let before = SkipReason::DeclinedBefore;
        assert_eq!(skipped, [before, alone, before]);

        let import = Compared {
            only: Some(paths(&["a.jpg"])),
            ..Compared::default()
        };
        assert_eq!(run(&import).0.imported, 2);
        let a = hash_file(&setup.card().join("a.jpg")).unwrap();
        assert!(!setup.database.is_declined(&a).unwrap());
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
        assert_eq!(
            setup.import("2026-12-26").0,
            with_uploads(2, summary(4, 1, 0))
        );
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
            |event| {
                if !matches!(event, ImportEvent::Reading(_)) {
                    planned.push(setup.describe(&event));
                }
            },
        );
        assert_eq!(result.unwrap(), with_uploads(0, summary(3, 1, 0)));
        assert!(!setup.photos().exists());

        let (result, events) = setup.import("2026-12-26");
        assert_eq!(result, with_uploads(2, summary(3, 1, 0)));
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
