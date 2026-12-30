//! Correcting the metadata of files in the import folder, in a way that can be undone.

mod jpeg;
pub(crate) mod plan;
mod report;
mod write;

use std::{
    collections::HashMap,
    fs, io,
    path::{self, Path, PathBuf},
    time::{Duration, SystemTime},
};

use jiff::Timestamp;
use serde_json::Value;
use tokio::sync::mpsc::Sender;
use tokio_util::sync::CancellationToken;

use crate::{
    database::{Database, DatabaseError, FileResult, JobKind},
    exiftool::{Exiftool, ExiftoolError},
    metadata::Location,
    recorder::Recorder,
    scan::{MediaFile, ScanError},
};

pub use plan::{Change, TagChange, Taken};
use plan::{TAGS, Tags};
use report::Reporter;
pub use report::{Step, Working};
use write::{Expected, Rewrite, WriteError, Writer};

/// How many files are read with one request.
const BATCH: usize = 50;

/// What would change in a file.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedEdit {
    pub file: MediaFile,
    /// Empty if there is nothing to change, such as when the file doesn't say when it was taken.
    pub tags: Vec<TagChange>,
    pub before: Taken,
    pub after: Taken,
    pub location_before: Option<Location>,
    pub location_after: Option<Location>,
    /// The modified time it gets, which is never the one it has. That is how Picha notices that a file has changed.
    modified: SystemTime,
}

/// Something that happened while changing files, for showing progress.
#[derive(Debug)]
pub enum EditEvent {
    /// The job was added to the history with this ID.
    Recorded {
        job: i64,
    },
    /// How many files there are to change. Each one ends up written or failed.
    Found {
        files: usize,
    },
    Writing {
        path: PathBuf,
    },
    /// How far it has got. Some can be missing if they come faster than they are received.
    Working(Working),
    Written {
        path: PathBuf,
        original: Original,
    },
    /// One file failed, and is as it was. The rest are still changed.
    Failed {
        error: FileError,
    },
}

/// What happened to the file that this one was imported from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Original {
    /// The import made a copy, so the original isn't affected.
    Separate,
    /// It was the same file under another name, and has the change too.
    Changed,
    /// It was the same file, but wasn't found where it was, or couldn't be replaced. It is as it was before.
    Missed,
}

/// Why one file could not be changed.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error(transparent)]
    Scan(#[from] ScanError),
    #[error("{} is gone", .0.display())]
    Gone(PathBuf),
    #[error("{} has changed since", .0.display())]
    Changed(PathBuf),
    #[error("{} is already uploaded", .0.display())]
    Uploaded(PathBuf),
    #[error("could not change {}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("`exiftool` could not change {}: {message}", path.display())]
    Refused { path: PathBuf, message: String },
    #[error("the changed copy of {} isn't as it should be ({problem}), so it was discarded", path.display())]
    Mismatch { path: PathBuf, problem: String },
}

impl FileError {
    /// The file it is about, if that is known.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Scan(_) => None,
            Self::Gone(path) | Self::Changed(path) | Self::Uploaded(path) => Some(path),
            Self::Io { path, .. } | Self::Refused { path, .. } | Self::Mismatch { path, .. } => {
                Some(path)
            }
        }
    }
}

/// Why nothing, or nothing more, was changed.
#[derive(Debug, thiserror::Error)]
pub enum EditError {
    #[error(transparent)]
    Database(#[from] DatabaseError),
    #[error(transparent)]
    Exiftool(#[from] ExiftoolError),
    #[error("could not understand the output of `exiftool`")]
    Parse(#[from] serde_json::Error),
    #[error("this can't be undone, as some of the files are already uploaded")]
    Uploaded,
}

/// How many files ended each way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    /// The batch in the history, to undo it with. `None` if there was nothing to change.
    pub batch: Option<i64>,
    pub changed: usize,
    pub failed: usize,
    /// Whether it was cancelled before every file was dealt with.
    pub is_cancelled: bool,
}

/// A file whose tags have been read, to work out changes from.
#[derive(Debug, Clone)]
pub struct Editable {
    pub file: MediaFile,
    tags: Tags,
}

impl Editable {
    #[must_use]
    pub fn taken(&self) -> Taken {
        plan::taken(self.file.kind, &self.tags)
    }

    /// The model of the camera.
    #[must_use]
    pub fn camera(&self) -> Option<&str> {
        self.tags
            .iter()
            .find(|(tag, _)| tag.ends_with(":Model"))
            .map(|(_, model)| model.trim())
    }

    #[must_use]
    pub fn location(&self) -> Option<Location> {
        plan::location(&self.tags)
    }

    /// Whether Picha has already corrected when this photo was taken, and that wasn't undone.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn is_time_corrected(
        &self,
        database: &Database,
        import_folder: &Path,
    ) -> Result<bool, DatabaseError> {
        let Some(time) = self.tags.get(plan::PHOTO_TIME) else {
            return Ok(false);
        };
        let history = database.tag_history(import_folder, &self.file, plan::PHOTO_TIME)?;
        // If the last value is another one, the history is about a different file that had this name.
        Ok(history.is_some_and(|(first, last)| last == *time && first != *time))
    }

    /// Works out what `change` would do, without changing the file.
    #[must_use]
    pub fn plan(&self, change: Change) -> PlannedEdit {
        let tags = plan::plan(self.file.kind, &self.tags, change);
        let changed = plan::changed(&self.tags, &tags);
        PlannedEdit {
            before: self.taken(),
            after: plan::taken(self.file.kind, &changed),
            location_before: self.location(),
            location_after: plan::location(&changed),
            tags,
            modified: new_modified(self.file.modified, change),
            file: self.file.clone(),
        }
    }
}

/// Reads what is needed to change these files. One that can't be read has no tags, and so nothing to change.
///
/// # Errors
///
/// Returns an error if `exiftool` can't be used.
pub async fn read(exiftool: &Exiftool, files: &[MediaFile]) -> Result<Vec<Editable>, EditError> {
    let mut editable = Vec::with_capacity(files.len());
    for batch in files.chunks(BATCH) {
        let paths: Vec<&Path> = batch.iter().map(|file| file.path.as_path()).collect();
        let mut found = read_tags(exiftool, &TAGS, &paths).await?;
        editable.extend(batch.iter().map(|file| {
            let tags = path::absolute(&file.path)
                .ok()
                .and_then(|path| found.remove(path.to_str()?));
            Editable {
                file: file.clone(),
                tags: tags.unwrap_or_default(),
            }
        }));
    }
    Ok(editable)
}

/// The library goes by the modified time, so a file whose clock is corrected moves to the right day there too.
fn new_modified(modified: SystemTime, change: Change) -> SystemTime {
    let shift = change.shift();
    let moved = if shift.is_negative() {
        modified.checked_sub(shift.unsigned_abs())
    } else {
        modified.checked_add(shift.unsigned_abs())
    };
    moved
        .filter(|moved| *moved != modified)
        .unwrap_or(modified + Duration::from_millis(1))
}

/// Reads tags of several files at once, by the full path of each. The values are as they are stored.
async fn read_tags(
    exiftool: &Exiftool,
    tags: &[&str],
    files: &[&Path],
) -> Result<HashMap<String, Tags>, EditError> {
    // With their groups, as the same name can be in several.
    let mut options = vec!["-json", "-n", "-G1", "-a"];
    options.extend(tags);
    let answer = exiftool.run(&options, files).await?;
    // Nothing is printed if none of the files can be opened.
    if answer.output.is_empty() {
        return Ok(HashMap::new());
    }
    let files: Vec<HashMap<String, Value>> = serde_json::from_slice(&answer.output)?;
    let files = files.into_iter().filter_map(|tags| {
        let mut tags: Tags = tags
            .into_iter()
            .map(|(tag, value)| match value {
                Value::String(text) => (tag, text),
                value => (tag, value.to_string()),
            })
            .collect();
        Some((tags.remove("SourceFile")?, tags))
    });
    Ok(files.collect())
}

/// Makes these changes, one file at a time, and saves them in the history as one batch with this description.
///
/// Each file is replaced only once a changed copy of it is complete and checked, so it is never half written. If it is a
/// hard link to the file it was imported from, that one is replaced too. A file that any server has is left alone.
///
/// Cancelling stops it before the next file. What was already changed stays changed, and can be undone.
///
/// Takes ownership of `events` so that the channel closes when this ends.
///
/// # Errors
///
/// Returns an error if the database fails, or if `exiftool` can't be used. Problems with single files are sent as events.
pub async fn apply(
    exiftool: &Exiftool,
    database: Database,
    import_folder: &Path,
    description: &str,
    edits: Vec<PlannedEdit>,
    cancel: &CancellationToken,
    events: Sender<EditEvent>,
) -> Result<Summary, EditError> {
    let rewrites: Vec<_> = edits
        .into_iter()
        .filter(|edit| !edit.tags.is_empty())
        .map(|edit| Rewrite {
            path: edit.file.path.clone(),
            size: edit.file.size,
            expected: Expected::Look(edit.file),
            tags: edit.tags,
            modified: edit.modified,
        })
        .collect();
    if rewrites.is_empty() {
        return Ok(Summary::default());
    }
    let batch = database.add_edit_batch(description, None, Timestamp::now())?;
    run(
        exiftool,
        database,
        import_folder,
        (batch, description),
        rewrites,
        cancel,
        events,
    )
    .await
}

/// Gives every file of a batch the values it had before. This is a batch of its own, so it can be undone as well.
///
/// A file that has changed in the meantime is left alone. The others get their old values and modified time back, but
/// aren't the same to the byte, as `exiftool` may arrange them differently.
///
/// # Errors
///
/// Returns an error if any server has one of the files, and in the same cases as [`apply`].
pub async fn undo(
    exiftool: &Exiftool,
    database: Database,
    import_folder: &Path,
    batch: i64,
    cancel: &CancellationToken,
    events: Sender<EditEvent>,
) -> Result<Summary, EditError> {
    let files = database.edited_files(batch)?;
    for file in &files {
        if database.is_on_any_server(&file.new_checksum)? {
            return Err(EditError::Uploaded);
        }
    }
    if files.is_empty() {
        return Ok(Summary::default());
    }
    let rewrites = files
        .into_iter()
        .map(|file| {
            let path = import_folder.join(file.path);
            Rewrite {
                // Only for showing progress. If the file is gone, changing it says so.
                size: fs::metadata(&path).map_or(0, |file| file.len()),
                path,
                expected: Expected::Contents(file.new_checksum),
                tags: file.tags.into_iter().map(reversed).collect(),
                modified: file.old_modified,
            }
        })
        .collect();
    let description = undo_description(&database.edit_description(batch)?);
    let undo = database.add_edit_batch(&description, Some(batch), Timestamp::now())?;
    run(
        exiftool,
        database,
        import_folder,
        (undo, &description),
        rewrites,
        cancel,
        events,
    )
    .await
}

/// The description of what undoes a change with this one. Undoing an undo is called a redo.
#[must_use]
pub fn undo_description(description: &str) -> String {
    match description.split_once(' ') {
        Some(("Undo", rest)) => format!("Redo {rest}"),
        Some(("Redo", rest)) => format!("Undo {rest}"),
        _ => format!("Undo {description}"),
    }
}

fn reversed(change: TagChange) -> TagChange {
    TagChange {
        old: change.new,
        new: change.old,
        ..change
    }
}

async fn run(
    exiftool: &Exiftool,
    database: Database,
    import_folder: &Path,
    (batch, description): (i64, &str),
    rewrites: Vec<Rewrite>,
    cancel: &CancellationToken,
    events: Sender<EditEvent>,
) -> Result<Summary, EditError> {
    let kind = JobKind::Edit;
    let mut recorder = Recorder::start(&database, kind, description, import_folder, Some(batch))?;
    for rewrite in &rewrites {
        recorder.found(&rewrite.path, rewrite.size);
    }
    if let Some(job) = recorder.job() {
        // Fails only if nobody is listening any more, which is no reason to stop.
        let _ = events.send(EditEvent::Recorded { job }).await;
    }
    let mut writer = Writer {
        exiftool,
        database,
        import_folder,
        batch,
    };
    let result = rewrite_all(&mut writer, rewrites, &mut recorder, cancel, events).await;
    recorder.end(&writer.database, result, |summary| summary.is_cancelled)
}

async fn rewrite_all(
    writer: &mut Writer<'_>,
    rewrites: Vec<Rewrite>,
    recorder: &mut Recorder,
    cancel: &CancellationToken,
    events: Sender<EditEvent>,
) -> Result<Summary, EditError> {
    let mut summary = Summary {
        batch: Some(writer.batch),
        ..Summary::default()
    };
    let files = rewrites.len();
    let mut reporter = Reporter::new(
        events.clone(),
        rewrites.iter().map(|rewrite| rewrite.size).sum(),
    );
    // Sending fails only if nobody is listening any more, which is no reason to stop.
    let _ = events.send(EditEvent::Found { files }).await;
    for rewrite in rewrites {
        if cancel.is_cancelled() {
            summary.is_cancelled = true;
            break;
        }
        let path = rewrite.path.clone();
        let _ = events.send(EditEvent::Writing { path: path.clone() }).await;
        reporter.start_file(rewrite.size);
        let event = match writer.rewrite(rewrite, &reporter).await {
            Ok(original) => {
                summary.changed += 1;
                recorder.ended(Some(&path), FileResult::Done);
                EditEvent::Written { path, original }
            }
            Err(WriteError::Fatal(error)) => return Err(error),
            Err(WriteError::File(error)) => {
                summary.failed += 1;
                recorder.failed(Some(&path), &error);
                EditEvent::Failed { error }
            }
        };
        recorder.save_if_due(&writer.database)?;
        let _ = events.send(event).await;
    }
    Ok(summary)
}

#[cfg(test)]
mod tests;
