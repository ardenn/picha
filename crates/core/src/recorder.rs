//! Recording a job in the history while it runs.

use std::{
    collections::HashMap,
    error::Error,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use jiff::Timestamp;

use crate::{
    database::{Database, DatabaseError, FileResult, JobEnd, JobFile, JobKind, JobOutcome, NewJob},
    hash::Checksum,
    scan::MediaFile,
};

/// How long results are kept before they are saved, as saving each on its own would be slow. If Picha is stopped, only
/// those are missing from the history.
const SAVE_INTERVAL: Duration = Duration::from_secs(1);

/// Collects what happens to the files of a job. Doesn't hold on to the database, as the job uses it too.
#[derive(Debug)]
pub(crate) struct Recorder {
    /// `None` if nothing is to be recorded.
    job: Option<i64>,
    folder: PathBuf,
    /// The files that the job has found, by their full paths.
    files: HashMap<PathBuf, Found>,
    /// Results that aren't saved yet.
    unsaved: Vec<JobFile>,
    /// How many files earlier jobs had dealt with.
    known: usize,
    saved_at: Instant,
    paused_at: Option<Instant>,
    paused: Duration,
}

#[derive(Debug)]
struct Found {
    size: u64,
    checksum: Option<Checksum>,
    has_result: bool,
}

impl Recorder {
    /// Adds a job to the history. `edit_batch` is the change to metadata it makes, if any.
    pub fn start(
        database: &Database,
        kind: JobKind,
        name: &str,
        folder: &Path,
        edit_batch: Option<i64>,
    ) -> Result<Self, DatabaseError> {
        let job = NewJob {
            kind,
            name,
            folder: &folder.to_string_lossy(),
            edit_batch,
        };
        let job = database.start_job(&job, Timestamp::now())?;
        Ok(Self {
            job: Some(job),
            folder: folder.to_owned(),
            ..Self::off()
        })
    }

    /// Records nothing, for a job that only tries things out.
    pub fn off() -> Self {
        Self {
            job: None,
            folder: PathBuf::new(),
            files: HashMap::new(),
            unsaved: Vec::new(),
            known: 0,
            saved_at: Instant::now(),
            paused_at: None,
            paused: Duration::ZERO,
        }
    }

    /// The ID of the job in the history. `None` if nothing is recorded.
    pub fn job(&self) -> Option<i64> {
        self.job
    }

    /// Takes in a file that the job has to deal with.
    pub fn found(&mut self, path: &Path, size: u64) {
        let found = Found {
            size,
            checksum: None,
            has_result: false,
        };
        self.files.insert(path.to_owned(), found);
    }

    pub fn found_all(&mut self, files: &[MediaFile]) {
        for file in files {
            self.found(&file.path, file.size);
        }
    }

    pub fn hashed(&mut self, path: &Path, checksum: Checksum) {
        if let Some(found) = self.files.get_mut(path) {
            found.checksum = Some(checksum);
        }
    }

    /// Takes in that an earlier job had dealt with a file. These are only counted, as there can be thousands each time.
    pub fn known(&mut self, path: &Path) {
        self.known += 1;
        if let Some(found) = self.files.get_mut(path) {
            found.has_result = true;
        }
    }

    pub fn failed(&mut self, path: Option<&Path>, error: &dyn Error) {
        self.ended(path, FileResult::Failed(with_causes(error)));
    }

    /// Takes in how a file ended. If it had ended before, this replaces that.
    pub fn ended(&mut self, path: Option<&Path>, result: FileResult) {
        let found = path.and_then(|path| self.files.get_mut(path));
        let (size, checksum) = match found {
            Some(found) => {
                found.has_result = true;
                (Some(found.size), found.checksum)
            }
            None => (None, None),
        };
        self.unsaved.push(JobFile {
            path: path.map(|path| path.strip_prefix(&self.folder).unwrap_or(path).to_owned()),
            checksum,
            size,
            result,
        });
    }

    pub fn pause(&mut self) {
        self.paused_at.get_or_insert_with(Instant::now);
    }

    pub fn resume(&mut self) {
        if let Some(paused_at) = self.paused_at.take() {
            self.paused += paused_at.elapsed();
        }
    }

    /// Saves the results so far, if the last time was a while ago.
    pub fn save_if_due(&mut self, database: &Database) -> Result<(), DatabaseError> {
        if self.saved_at.elapsed() < SAVE_INTERVAL {
            return Ok(());
        }
        self.save(database)
    }

    fn save(&mut self, database: &Database) -> Result<(), DatabaseError> {
        if let Some(job) = self.job {
            database.add_job_files(job, &self.unsaved, self.known)?;
        }
        self.unsaved.clear();
        self.saved_at = Instant::now();
        Ok(())
    }

    /// Saves how the job ended, and passes its result on. `is_cancelled` tells that from a result that isn't an error.
    pub fn end<T, E: Error + From<DatabaseError>>(
        mut self,
        database: &Database,
        result: Result<T, E>,
        is_cancelled: impl FnOnce(&T) -> bool,
    ) -> Result<T, E> {
        self.resume();
        let (outcome, error) = match &result {
            Ok(summary) if is_cancelled(summary) => (JobOutcome::Cancelled, None),
            Ok(_) => (JobOutcome::Completed, None),
            Err(error) => (JobOutcome::Failed, Some(with_causes(error))),
        };
        let end = JobEnd {
            outcome,
            error,
            paused: self.paused,
            not_reached: self.files.values().filter(|file| !file.has_result).count(),
        };
        let saved = self.save(database).and_then(|()| match self.job {
            Some(job) => database.end_job(job, &end, Timestamp::now()),
            None => Ok(()),
        });
        // What stopped the job matters more than that this couldn't be saved.
        let summary = result?;
        saved?;
        Ok(summary)
    }
}

/// Describes an error along with what caused it, such as `could not read a.jpg: Permission denied`.
fn with_causes(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        text = format!("{text}: {error}");
        cause = error.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    #[test]
    fn a_later_result_replaces_the_earlier_one() {
        let database = Database::open(":memory:".as_ref()).unwrap();
        let folder = Path::new("/photos");
        let start = || Recorder::start(&database, JobKind::Upload, "home", folder, None);
        let mut recorder = start().unwrap();
        for name in ["/photos/a.jpg", "/photos/b.jpg"] {
            recorder.found(name.as_ref(), 5);
        }
        let error = io::Error::other("no answer");
        recorder.failed(Some("/photos/a.jpg".as_ref()), &error);
        // Both are kept, as they can be about different files.
        recorder.failed(None, &error);
        recorder.failed(None, &error);
        recorder.save(&database).unwrap();
        recorder.ended(Some("/photos/a.jpg".as_ref()), FileResult::Done);
        let result: Result<(), DatabaseError> = Ok(());
        recorder.end(&database, result, |()| true).unwrap();

        let [job] = &database.jobs(None, 10).unwrap()[..] else {
            panic!("there should be one job");
        };
        assert_eq!(job.outcome, Some(JobOutcome::Cancelled));
        assert_eq!(
            (job.done, job.bytes, job.failed, job.not_reached),
            (1, 5, 2, 1)
        );
        let files = database.job_files(job.id).unwrap();
        assert_eq!(files[0].path, Some("a.jpg".into()));
        assert_eq!(files[1].result, FileResult::Failed("no answer".to_owned()));
    }
}
