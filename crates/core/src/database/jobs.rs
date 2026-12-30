//! The history of what Picha was asked to do, with what happened to each file.

use std::{path::PathBuf, time::Duration};

use jiff::Timestamp;
use rusqlite::{
    Params, Row, ToSql,
    types::{FromSql, FromSqlError, FromSqlResult, ToSqlOutput, ValueRef},
};

use super::{Database, DatabaseError, moment};
use crate::hash::Checksum;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Import,
    Upload,
    /// A change to metadata.
    Edit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobOutcome {
    /// It got to the end, although some files may have failed.
    Completed,
    Cancelled,
    /// It had to stop before the end.
    Failed,
}

/// Why a job left a file alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftOut {
    /// Immich has another version of it.
    InImmich,
    /// The user chose not to import it.
    Declined,
    /// Another file in the same job has the same contents.
    Duplicate,
    /// A sidecar whose photo or video wasn't imported.
    SidecarAlone,
    /// Immich doesn't accept sidecars as files of their own.
    Sidecar,
    NoLocation,
    /// It was deleted from the server.
    Deleted,
    /// Another program changed it after its upload.
    Changed,
    /// The user had probably left it out of Immich before importing it.
    PassedOver,
    /// The user left it out by hand.
    ByUser,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileResult {
    /// It was imported, uploaded or changed.
    Done,
    LeftOut(LeftOut),
    /// With the error, as text.
    Failed(String),
}

/// What happened to one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobFile {
    /// Within the folder of the job. `None` if an error doesn't say which file it is about.
    pub path: Option<PathBuf>,
    /// `None` if it couldn't be read, and for sidecars. For a change to metadata, it is that of the changed file.
    pub checksum: Option<Checksum>,
    /// In bytes.
    pub size: Option<u64>,
    pub result: FileResult,
}

/// A job, with how many files ended each way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: i64,
    pub kind: JobKind,
    /// The name that the source had, the ID of the server, or a description of the change.
    pub name: String,
    /// Where its files are. `None` for changes from before jobs were recorded.
    pub folder: Option<PathBuf>,
    pub started: Timestamp,
    /// How long it took, without the time it was paused. `None` if that isn't known.
    pub duration: Option<Duration>,
    /// `None` if it is still running, or if Picha was stopped before the end.
    pub outcome: Option<JobOutcome>,
    /// Why all of it failed.
    pub error: Option<String>,
    pub done: u64,
    /// The size of those files, in bytes.
    pub bytes: u64,
    pub left_out: u64,
    /// How many of those the user chose not to import.
    pub declined: u64,
    pub failed: u64,
    /// How many files earlier jobs had dealt with. They aren't among its files.
    pub known: u64,
    /// How many files it didn't get to.
    pub not_reached: u64,
    /// The change to metadata, to undo it with.
    pub edit_batch: Option<i64>,
}

/// What is known about a job when it starts.
#[derive(Debug)]
pub(crate) struct NewJob<'a> {
    pub kind: JobKind,
    pub name: &'a str,
    pub folder: &'a str,
    pub edit_batch: Option<i64>,
}

/// What is known about a job once it has ended.
#[derive(Debug)]
pub(crate) struct JobEnd {
    pub outcome: JobOutcome,
    pub error: Option<String>,
    pub paused: Duration,
    pub not_reached: usize,
}

impl Database {
    /// Adds a job that starts at `now`, and returns its ID.
    pub(crate) fn start_job(&self, job: &NewJob, now: Timestamp) -> Result<i64, DatabaseError> {
        self.connection.execute(
            "INSERT INTO jobs (kind, name, folder, started_at, edit_batch) VALUES (?1, ?2, ?3, ?4, ?5)",
            (job.kind, job.name, job.folder, moment(now), job.edit_batch),
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    /// Adds what happened to these files, and sets how many were known already. A file that is there already gets the
    /// new result.
    pub(crate) fn add_job_files(
        &self,
        job: i64,
        files: &[JobFile],
        known: usize,
    ) -> Result<(), DatabaseError> {
        let transaction = self.connection.unchecked_transaction()?;
        let mut statement = self.connection.prepare_cached(
            "INSERT INTO job_files (job, path, sha1, size, result, reason)
             VALUES (?1, ?2, coalesce(?3, (
               SELECT new_sha1 FROM edited_files JOIN jobs ON jobs.edit_batch = edited_files.batch
               WHERE jobs.id = ?1 AND edited_files.path = ?2
             )), ?4, ?5, ?6)
             ON CONFLICT DO UPDATE SET sha1 = excluded.sha1, size = excluded.size, result = excluded.result,
                 reason = excluded.reason",
        )?;
        for file in files {
            let (result, reason) = match &file.result {
                FileResult::Done => ("done", None),
                FileResult::LeftOut(reason) => ("left_out", Some(name_of(LEFT_OUT, *reason))),
                FileResult::Failed(error) => ("failed", Some(error.as_str())),
            };
            statement.execute((
                job,
                // Approximate if it isn't valid UTF-8, as it is only shown.
                file.path.as_deref().map(|path| path.to_string_lossy()),
                file.checksum,
                file.size.map(u64::cast_signed),
                result,
                reason,
            ))?;
        }
        self.connection
            .prepare_cached("UPDATE jobs SET known = ?2 WHERE id = ?1")?
            .execute((job, known.cast_signed()))?;
        transaction.commit()?;
        Ok(())
    }

    pub(crate) fn end_job(
        &self,
        job: i64,
        end: &JobEnd,
        now: Timestamp,
    ) -> Result<(), DatabaseError> {
        self.connection.execute(
            "UPDATE jobs SET ended_at = ?2, outcome = ?3, error = ?4, paused_s = ?5, not_reached = ?6 WHERE id = ?1",
            (
                job,
                moment(now),
                end.outcome,
                &end.error,
                end.paused.as_secs().cast_signed(),
                end.not_reached.cast_signed(),
            ),
        )?;
        Ok(())
    }

    /// Returns the latest jobs, newest first, but not more than `limit`. If a kind is given, only jobs of that kind.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn jobs(&self, kind: Option<JobKind>, limit: u32) -> Result<Vec<Job>, DatabaseError> {
        self.select_jobs(
            "WHERE ?1 IS NULL OR kind = ?1 ORDER BY id DESC LIMIT ?2",
            (kind, limit),
        )
    }

    /// Returns the job with this ID, if there is one.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn job(&self, id: i64) -> Result<Option<Job>, DatabaseError> {
        Ok(self.select_jobs("WHERE id = ?1", [id])?.pop())
    }

    /// Returns the jobs that `which` selects, a piece of SQL with these parameters, newest first.
    fn select_jobs(&self, which: &str, parameters: impl Params) -> Result<Vec<Job>, DatabaseError> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT jobs.*,
               count(*) FILTER (WHERE result = 'done') AS done,
               coalesce(sum(size) FILTER (WHERE result = 'done'), 0) AS bytes,
               count(*) FILTER (WHERE result = 'left_out') AS left_out,
               count(*) FILTER (WHERE result = 'left_out' AND reason = 'declined') AS declined,
               count(*) FILTER (WHERE result = 'failed') AS failed
             FROM (SELECT * FROM jobs {which}) AS jobs
             LEFT JOIN job_files ON job_files.job = jobs.id
             GROUP BY jobs.id ORDER BY jobs.id DESC",
        ))?;
        let jobs = statement.query_map(parameters, read_job)?;
        Ok(jobs.collect::<Result<_, _>>()?)
    }

    /// Returns what happened to the files of a job, in the order it got to them.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn job_files(&self, job: i64) -> Result<Vec<JobFile>, DatabaseError> {
        let mut statement = self.connection.prepare(
            "SELECT path, sha1, size, result, reason FROM job_files WHERE job = ?1 ORDER BY id",
        )?;
        let files = statement.query_map([job], |row| {
            let result = match row.get_ref("result")?.as_str()? {
                "done" => FileResult::Done,
                "left_out" => FileResult::LeftOut(row.get("reason")?),
                _ => FileResult::Failed(row.get::<_, Option<_>>("reason")?.unwrap_or_default()),
            };
            Ok(JobFile {
                path: row.get::<_, Option<String>>("path")?.map(Into::into),
                checksum: row.get("sha1")?,
                size: row.get::<_, Option<i64>>("size")?.map(i64::cast_unsigned),
                result,
            })
        })?;
        Ok(files.collect::<Result<_, _>>()?)
    }
}

fn read_job(row: &Row) -> rusqlite::Result<Job> {
    let time = |text: String| text.parse::<Timestamp>().unwrap_or_default();
    let count = |column| row.get::<_, i64>(column).map(i64::cast_unsigned);
    let started = time(row.get("started_at")?);
    let paused = Duration::from_secs(count("paused_s")?);
    let duration = row.get::<_, Option<String>>("ended_at")?.map(|ended| {
        // Nothing, if the clock was set back meanwhile.
        let elapsed = Duration::try_from(time(ended).duration_since(started)).unwrap_or_default();
        elapsed.saturating_sub(paused)
    });
    Ok(Job {
        id: row.get("id")?,
        kind: row.get("kind")?,
        name: row.get("name")?,
        folder: row.get::<_, Option<String>>("folder")?.map(Into::into),
        started,
        duration,
        outcome: row.get("outcome")?,
        error: row.get("error")?,
        done: count("done")?,
        bytes: count("bytes")?,
        left_out: count("left_out")?,
        declined: count("declined")?,
        failed: count("failed")?,
        known: count("known")?,
        not_reached: count("not_reached")?,
        edit_batch: row.get("edit_batch")?,
    })
}

/// What each value is called in the database. These must never change.
type Names<T> = &'static [(T, &'static str)];

const KINDS: Names<JobKind> = &[
    (JobKind::Import, "import"),
    (JobKind::Upload, "upload"),
    (JobKind::Edit, "edit"),
];

const OUTCOMES: Names<JobOutcome> = &[
    (JobOutcome::Completed, "completed"),
    (JobOutcome::Cancelled, "cancelled"),
    (JobOutcome::Failed, "failed"),
];

const LEFT_OUT: Names<LeftOut> = &[
    (LeftOut::InImmich, "in_immich"),
    (LeftOut::Declined, "declined"),
    (LeftOut::Duplicate, "duplicate"),
    (LeftOut::SidecarAlone, "sidecar_alone"),
    (LeftOut::Sidecar, "sidecar"),
    (LeftOut::NoLocation, "no_location"),
    (LeftOut::Deleted, "deleted"),
    (LeftOut::Changed, "changed"),
    (LeftOut::PassedOver, "passed_over"),
    (LeftOut::ByUser, "by_user"),
];

fn name_of<T: Copy + PartialEq>(names: Names<T>, value: T) -> &'static str {
    let entry = names.iter().find(|(other, _)| *other == value);
    entry.expect("every value has a name").1
}

fn value_of<T: Copy>(names: Names<T>, text: ValueRef<'_>) -> FromSqlResult<T> {
    let text = text.as_str()?;
    let entry = names.iter().find(|(_, name)| *name == text);
    entry
        .map(|(value, _)| *value)
        .ok_or(FromSqlError::InvalidType)
}

impl ToSql for JobKind {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(name_of(KINDS, *self).into())
    }
}

impl FromSql for JobKind {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        value_of(KINDS, value)
    }
}

impl ToSql for JobOutcome {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(name_of(OUTCOMES, *self).into())
    }
}

impl FromSql for JobOutcome {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        value_of(OUTCOMES, value)
    }
}

impl FromSql for LeftOut {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        value_of(LEFT_OUT, value)
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::{super::MIGRATIONS, *};

    #[test]
    fn earlier_changes_become_jobs() {
        let mut connection = Connection::open_in_memory().unwrap();
        MIGRATIONS.to_version(&mut connection, 7).unwrap();
        connection
            .execute_batch(
                "INSERT INTO edit_batches VALUES (3, 'Geotag', '2026-12-28T10:09:00Z', NULL),
                   (4, 'Changed nothing', '2026-12-28T10:10:00Z', NULL),
                   (5, 'Undo Geotag', '2026-12-28T10:11:00Z', 3);
                 INSERT INTO edited_files VALUES (1, 3, 'a.jpg', randomblob(20), randomblob(20), 0),
                   (2, 3, 'b.jpg', randomblob(20), randomblob(20), 0),
                   (3, 5, 'a.jpg', randomblob(20), randomblob(20), 0);",
            )
            .unwrap();
        MIGRATIONS.to_latest(&mut connection).unwrap();

        let database = Database { connection };
        let jobs = database.jobs(None, 10).unwrap();
        let summary: Vec<_> = jobs
            .iter()
            .map(|job| (job.name.as_str(), job.edit_batch, job.done))
            .collect();
        assert_eq!(
            summary,
            [("Undo Geotag", Some(5), 1), ("Geotag", Some(3), 2)]
        );
        assert_eq!(jobs[1].outcome, Some(JobOutcome::Completed));
        assert_eq!(jobs[1].duration, None);
        assert_eq!(jobs[1].started, "2026-12-28T10:09:00Z".parse().unwrap());
        let files = database.job_files(jobs[1].id).unwrap();
        assert_eq!(files[1].path, Some("b.jpg".into()));
        assert!(files[1].checksum.is_some());
    }

    #[test]
    fn a_pause_does_not_count_as_time_spent() {
        let database = Database::open(":memory:".as_ref()).unwrap();
        let job = NewJob {
            kind: JobKind::Upload,
            name: "home",
            folder: "/photos",
            edit_batch: None,
        };
        let start: Timestamp = "2026-12-28T10:00:00Z".parse().unwrap();
        let id = database.start_job(&job, start).unwrap();
        let end = JobEnd {
            outcome: JobOutcome::Failed,
            error: Some("lost the server".to_owned()),
            paused: Duration::from_secs(40),
            not_reached: 3,
        };
        let time = "2026-12-28T10:02:00Z".parse().unwrap();
        database.end_job(id, &end, time).unwrap();
        let job = database.jobs(None, 1).unwrap().remove(0);
        assert_eq!(job.duration, Some(Duration::from_secs(80)));
        assert_eq!(job.outcome, Some(JobOutcome::Failed));
        assert_eq!(job.error.as_deref(), Some("lost the server"));
        assert_eq!(job.not_reached, 3);
    }

    #[test]
    fn returns_only_the_latest_jobs() {
        let database = Database::open(":memory:".as_ref()).unwrap();
        for name in ["a", "b", "c"] {
            let job = NewJob {
                kind: JobKind::Import,
                name,
                folder: "/card",
                edit_batch: None,
            };
            database.start_job(&job, Timestamp::UNIX_EPOCH).unwrap();
        }
        let jobs = database.jobs(None, 2).unwrap();
        let names: Vec<_> = jobs.iter().map(|job| job.name.as_str()).collect();
        assert_eq!(names, ["c", "b"]);
        assert_eq!(database.jobs(Some(JobKind::Upload), 2).unwrap(), []);
        assert_eq!(database.jobs(Some(JobKind::Import), 2).unwrap(), jobs);
        assert_eq!((jobs[0].outcome, jobs[0].done), (None, 0));
        assert_eq!(database.job(jobs[1].id).unwrap().unwrap().name, "b");
        assert_eq!(database.job(100).unwrap(), None);
    }
}
