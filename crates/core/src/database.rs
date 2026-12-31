//! What Picha knows about this computer's files, kept in a small database.

mod jobs;

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, SystemTime},
};

use jiff::{
    Timestamp,
    tz::{Offset, TimeZone},
};
use rusqlite::{
    Connection, OptionalExtension, ToSql,
    types::{FromSql, FromSqlError, FromSqlResult, ToSqlOutput, ValueRef},
};
use rusqlite_migration::{M, MigrationDefinitionError, Migrations};

use crate::{
    ServerId, edit::TagChange, folders, hash::Checksum, local_time::Recorded, recipe::Recipe,
    scan::MediaFile, special::Special,
};

pub use jobs::{FileResult, Job, JobFile, JobKind, JobOutcome, LeftOut};
pub(crate) use jobs::{JobEnd, NewJob};

/// The steps that build the tables. Databases record how many they have had, so a step that has been released must
/// never change: add a new one instead.
const STEPS: &[M] = &[
    M::up(include_str!("migrations/1-initial.sql")),
    M::up(include_str!("migrations/2-made-files.sql")),
];
const MIGRATIONS: Migrations = Migrations::from_slice(STEPS);
/// Held while a database is opened, as two threads that prepare the same one at once get in each other's way.
static OPENING: Mutex<()> = Mutex::new(());

#[derive(Debug)]
pub struct Database {
    connection: Connection,
}

/// A folder to import from, which is what identifies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    /// What the source is called on screen. Another source can have the same name.
    pub name: String,
    pub folder: PathBuf,
}

impl Source {
    /// Names a source after its folder, or its whole path if that has no name, as with `/`.
    #[must_use]
    pub fn from_folder(folder: PathBuf) -> Self {
        let name = folder.file_name().unwrap_or(folder.as_os_str());
        Self {
            name: name.to_string_lossy().into_owned(),
            folder,
        }
    }
}

/// Why a file that isn't on a server is only uploaded there if the user picks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withheld {
    /// The server had it, and it was deleted there.
    Deleted,
    /// An earlier version of it was uploaded, and another program has changed it since. Immich would keep both.
    Changed,
    /// The user had probably left it out of Immich before importing it.
    PassedOver,
    /// The user left it out by hand.
    ByUser,
    /// Picha made it from another file, and the user hasn't included it yet.
    Made,
}

/// Which file another was made from, going by their contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MadeFile {
    pub checksum: Checksum,
    pub source: Checksum,
    pub recipe: Recipe,
}

#[derive(Debug, thiserror::Error)]
pub enum DatabaseError {
    #[error("there is no home folder to keep the database in")]
    NoHomeFolder,
    #[error("could not create the folder {}", path.display())]
    CreateFolder { path: PathBuf, source: io::Error },
    #[error("could not open the database {}", path.display())]
    Open {
        path: PathBuf,
        source: rusqlite::Error,
    },
    #[error("{} was made by a newer version of Picha", .0.display())]
    TooNew(PathBuf),
    #[error("could not prepare the database {}", path.display())]
    Migrate {
        path: PathBuf,
        source: rusqlite_migration::Error,
    },
    #[error("the name of {} isn't valid text, so it can't be saved", .0.display())]
    NotText(PathBuf),
    #[error("could not read or change the database")]
    Query(#[from] rusqlite::Error),
}

/// Where the database is kept, usually `~/.local/share/picha/state.db`.
///
/// # Errors
///
/// Returns an error if the user has no home folder.
pub fn default_path() -> Result<PathBuf, DatabaseError> {
    let folders = folders::project().ok_or(DatabaseError::NoHomeFolder)?;
    Ok(folders.data_local_dir().join("state.db"))
}

impl Database {
    /// Opens the database of the user, at [`default_path`].
    ///
    /// # Errors
    ///
    /// Returns an error if the user has no home folder, or for any of the reasons [`Database::open`] does.
    pub fn open_default() -> Result<Self, DatabaseError> {
        Self::open(&default_path()?)
    }

    /// Opens the database at `path`, creating it if needed, and brings its tables up to date.
    ///
    /// # Errors
    ///
    /// Returns an error if the file can't be created or isn't a database, or if a newer version of Picha made it.
    pub fn open(path: &Path) -> Result<Self, DatabaseError> {
        // There is nothing in the lock that a panic could have left half done.
        let _guard = OPENING.lock().unwrap_or_else(PoisonError::into_inner);
        let folder = path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(folder).map_err(|source| DatabaseError::CreateFolder {
            path: folder.to_owned(),
            source,
        })?;
        let open_error = |source| DatabaseError::Open {
            path: path.to_owned(),
            source,
        };
        let mut connection: Connection = Connection::open(path).map_err(open_error)?;

        MIGRATIONS
            .to_latest(&mut connection)
            .map_err(|error| match error {
                rusqlite_migration::Error::MigrationDefinition(
                    MigrationDefinitionError::DatabaseTooFarAhead,
                ) => DatabaseError::TooNew(path.to_owned()),
                source => DatabaseError::Migrate {
                    path: path.to_owned(),
                    source,
                },
            })?;
        // Lets the window read while a command is writing, and the other way round.
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(open_error)?;
        Ok(Self { connection })
    }

    /// Saves a folder to import from. Its path should be absolute. If the folder is already saved, nothing changes, not
    /// even its name.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder's path isn't valid UTF-8, or if the database can't be changed.
    pub fn add_source(&self, source: &Source) -> Result<(), DatabaseError> {
        self.connection.execute(
            "INSERT INTO sources (path, name) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
            [&source_path(&source.folder)?, &source.name],
        )?;
        Ok(())
    }

    /// Returns the sources, ordered by name. Some of the folders may not be there at the moment.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn sources(&self) -> Result<Vec<Source>, DatabaseError> {
        let mut statement = self
            .connection
            .prepare("SELECT name, path FROM sources ORDER BY name COLLATE NOCASE, path")?;
        let sources = statement.query_map([], |row| {
            Ok(Source {
                name: row.get("name")?,
                folder: row.get::<_, String>("path")?.into(),
            })
        })?;
        Ok(sources.collect::<Result<_, _>>()?)
    }

    /// Changes the name of the source with this folder.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder's path isn't valid UTF-8, or if the database can't be changed.
    pub fn rename_source(&self, folder: &Path, name: &str) -> Result<(), DatabaseError> {
        self.connection.execute(
            "UPDATE sources SET name = ?2 WHERE path = ?1",
            [&source_path(folder)?, name],
        )?;
        Ok(())
    }

    /// Forgets a folder to import from. What was imported from it is still remembered.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder's path isn't valid UTF-8, or if the database can't be changed.
    pub fn remove_source(&self, folder: &Path) -> Result<(), DatabaseError> {
        self.connection.execute(
            "DELETE FROM sources WHERE path = ?1",
            [source_path(folder)?],
        )?;
        Ok(())
    }

    /// Remembers that a file was imported from `source_path`, and is now at `import_path` within the import folder. If
    /// a file with the same contents was already copied, the first one is kept.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed.
    pub fn record_import(
        &self,
        checksum: &Checksum,
        source_path: &Path,
        import_path: &Path,
        imported_at: Timestamp,
    ) -> Result<(), DatabaseError> {
        self.connection.execute(
            "INSERT INTO imports (sha1, source_path, import_path, imported_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT DO UPDATE SET source_path = excluded.source_path, import_path = excluded.import_path,
                 imported_at = excluded.imported_at
             WHERE imports.import_path = ''",
            (
                checksum,
                // Approximate if a path isn't valid UTF-8. The checksum is what identifies the file.
                source_path.to_string_lossy(),
                import_path.to_string_lossy(),
                moment(imported_at),
            ),
        )?;
        Ok(())
    }

    /// Remembers a file that wasn't copied, as Immich has it already. It counts as imported from now on.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed.
    pub fn record_uncopied(
        &self,
        checksum: &Checksum,
        source_path: &Path,
        recorded_at: Timestamp,
    ) -> Result<(), DatabaseError> {
        self.record_import(checksum, source_path, Path::new(""), recorded_at)
    }

    /// Whether a file with these contents counts as imported without ever having been copied.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn is_uncopied(&self, checksum: &Checksum) -> Result<bool, DatabaseError> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT 1 FROM imports WHERE sha1 = ?1 AND import_path = ''")?;
        Ok(statement.exists([checksum])?)
    }

    /// Remembers that the user doesn't want to import a file.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed.
    pub fn record_declined(&self, checksum: &Checksum) -> Result<(), DatabaseError> {
        self.connection.execute(
            "INSERT INTO declined (sha1) VALUES (?1) ON CONFLICT DO NOTHING",
            [checksum],
        )?;
        Ok(())
    }

    /// Whether the user chose not to import a file with these contents, and hasn't imported it since.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn is_declined(&self, checksum: &Checksum) -> Result<bool, DatabaseError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT 1 FROM declined WHERE sha1 = ?1 AND NOT EXISTS (SELECT 1 FROM imports WHERE sha1 = ?1)",
        )?;
        Ok(statement.exists([checksum])?)
    }

    /// Remembers that `server` has another version of a file, which it calls `asset_id`.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed.
    pub fn record_match(
        &self,
        server: &ServerId,
        checksum: &Checksum,
        asset_id: &str,
    ) -> Result<(), DatabaseError> {
        self.connection.execute(
            "INSERT INTO matches (server, sha1, asset_id) VALUES (?1, ?2, ?3)
             ON CONFLICT DO UPDATE SET asset_id = excluded.asset_id, is_rejected = 0",
            (server.to_string(), checksum, asset_id),
        )?;
        Ok(())
    }

    /// Whether `server` has another version of a file with these contents.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn is_matched(
        &self,
        server: &ServerId,
        checksum: &Checksum,
    ) -> Result<bool, DatabaseError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT 1 FROM matches WHERE server = ?1 AND sha1 = ?2 AND NOT is_rejected",
        )?;
        Ok(statement.exists((server.to_string(), checksum))?)
    }

    /// Remembers that what a file was matched with is another photo. It is new again, also in its source if it wasn't
    /// copied.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed. Nothing is changed then.
    pub fn reject_match(&self, checksum: &Checksum) -> Result<(), DatabaseError> {
        // Undone if it is dropped before the commit.
        let transaction = self.connection.unchecked_transaction()?;
        let rejected = self.connection.execute(
            "UPDATE matches SET is_rejected = 1 WHERE sha1 = ?1",
            [checksum],
        )?;
        if rejected > 0 {
            self.connection.execute(
                "DELETE FROM imports WHERE sha1 = ?1 AND import_path = ''",
                [checksum],
            )?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Whether the user said that a file isn't what it was matched with.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn is_match_rejected(&self, checksum: &Checksum) -> Result<bool, DatabaseError> {
        let mut statement = self
            .connection
            .prepare_cached("SELECT 1 FROM matches WHERE sha1 = ?1 AND is_rejected")?;
        Ok(statement.exists([checksum])?)
    }

    /// Remembers that the user had left a file out of Immich before importing it, so that it isn't uploaded by itself.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed.
    pub fn record_passed_over(&self, checksum: &Checksum) -> Result<(), DatabaseError> {
        self.connection.execute(
            "INSERT INTO passed_over (sha1) VALUES (?1) ON CONFLICT DO NOTHING",
            [checksum],
        )?;
        Ok(())
    }

    /// Remembers that the user doesn't want a file to be uploaded with the rest.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed.
    pub fn leave_out(&self, checksum: &Checksum) -> Result<(), DatabaseError> {
        self.connection.execute(
            "INSERT INTO passed_over (sha1, by_user) VALUES (?1, 1) ON CONFLICT DO UPDATE SET by_user = 1",
            [checksum],
        )?;
        Ok(())
    }

    /// Lets a file be uploaded with the rest after all, whoever had left it out.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed.
    pub fn include(&self, checksum: &Checksum) -> Result<(), DatabaseError> {
        self.connection
            .execute("DELETE FROM passed_over WHERE sha1 = ?1", [checksum])?;
        Ok(())
    }

    /// Remembers that Picha made a file in `folder` from another. It isn't uploaded until the user includes it.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed.
    pub fn record_made(
        &self,
        folder: &Path,
        file: &MediaFile,
        made: &MadeFile,
    ) -> Result<(), DatabaseError> {
        let transaction = self.connection.unchecked_transaction()?;
        self.connection.execute(
            "INSERT INTO made_files (sha1, source_sha1, recipe) VALUES (?1, ?2, ?3)
             ON CONFLICT DO UPDATE SET recipe = excluded.recipe",
            (made.checksum, made.source, made.recipe),
        )?;
        self.record_passed_over(&made.checksum)?;
        self.save_checksum(folder, file, &made.checksum)?;
        transaction.commit()?;
        Ok(())
    }

    /// Returns all files that Picha made. A file whose metadata was changed is in there with its old contents too, as
    /// is one made from such a file.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn made_files(&self) -> Result<Vec<MadeFile>, DatabaseError> {
        let mut statement = self
            .connection
            .prepare("SELECT sha1, source_sha1, recipe FROM made_files")?;
        let files = statement.query_map([], |row| {
            Ok(MadeFile {
                checksum: row.get("sha1")?,
                source: row.get("source_sha1")?,
                recipe: row.get("recipe")?,
            })
        })?;
        Ok(files.collect::<Result<_, _>>()?)
    }

    /// Returns the videos that Picha made from the one with the checksum `source`, unless the user has included them in
    /// uploads or left them out by hand. Each comes with its path within the import folder and its checksum. They may
    /// be gone.
    pub(crate) fn untouched_videos_from(
        &self,
        source: &Checksum,
    ) -> Result<Vec<(PathBuf, Checksum)>, DatabaseError> {
        let mut statement = self.connection.prepare(
            "SELECT DISTINCT path, sha1, recipe
             FROM made_files JOIN passed_over USING (sha1) JOIN file_checksums USING (sha1)
             WHERE source_sha1 = ?1 AND NOT by_user
               AND NOT EXISTS (SELECT 1 FROM uploads WHERE uploads.sha1 = made_files.sha1)",
        )?;
        let files = statement.query_map([source], |row| {
            let path = row.get::<_, String>("path")?.into();
            Ok((path, row.get("sha1")?, row.get("recipe")?))
        })?;
        let files = files.collect::<Result<Vec<(PathBuf, Checksum, Recipe)>, _>>()?;
        let is_video = |recipe| matches!(recipe, Recipe::Video { .. });
        let videos = files.into_iter().filter(|(.., recipe)| is_video(*recipe));
        Ok(videos.map(|(path, checksum, _)| (path, checksum)).collect())
    }

    /// Whether a file with these contents was ever imported, even if it has since been deleted.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn is_imported(&self, checksum: &Checksum) -> Result<bool, DatabaseError> {
        // Asked once for each file on a card, so the prepared query is kept.
        let mut statement = self
            .connection
            .prepare_cached("SELECT 1 FROM imports WHERE sha1 = ?1")?;
        Ok(statement.exists([checksum])?)
    }

    /// Whether anything was ever imported.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn has_imports(&self) -> Result<bool, DatabaseError> {
        let mut statement = self.connection.prepare("SELECT 1 FROM imports")?;
        Ok(statement.exists([])?)
    }

    /// Returns the checksum of a file in `folder` from when it was last read, if it still looks the same: its path
    /// within the folder, its size and its modified time.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn saved_checksum(
        &self,
        folder: &Path,
        file: &MediaFile,
    ) -> Result<Option<Checksum>, DatabaseError> {
        let Some(look) = Look::new(folder, file) else {
            return Ok(None);
        };
        let mut statement = self.connection.prepare_cached(
            "SELECT sha1 FROM file_checksums WHERE path = ?1 AND size = ?2 AND modified_ns = ?3",
        )?;
        let checksum = statement
            .query_row((look.path, look.size, look.modified_ns), |row| row.get(0))
            .optional()?;
        Ok(checksum)
    }

    /// Saves the checksum of a file in `folder`, for [`saved_checksum`](Self::saved_checksum) to find.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed.
    pub fn save_checksum(
        &self,
        folder: &Path,
        file: &MediaFile,
        checksum: &Checksum,
    ) -> Result<(), DatabaseError> {
        let Some(look) = Look::new(folder, file) else {
            return Ok(());
        };
        let mut statement = self.connection.prepare_cached(
            "INSERT INTO file_checksums (path, size, modified_ns, sha1) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT DO UPDATE SET sha1 = excluded.sha1",
        )?;
        statement.execute((look.path, look.size, look.modified_ns, checksum))?;
        Ok(())
    }

    /// Returns whether a photo in `folder` had a location when it was last read, if it still looks the same.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn saved_location(
        &self,
        folder: &Path,
        photo: &MediaFile,
    ) -> Result<Option<bool>, DatabaseError> {
        let Some(look) = Look::new(folder, photo) else {
            return Ok(None);
        };
        let mut statement = self.connection.prepare_cached(
            "SELECT has_location FROM photo_locations WHERE path = ?1 AND size = ?2 AND modified_ns = ?3",
        )?;
        let has_location = statement
            .query_row((look.path, look.size, look.modified_ns), |row| row.get(0))
            .optional()?;
        Ok(has_location)
    }

    /// Saves whether a photo in `folder` has a location, for [`saved_location`](Self::saved_location) to find.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed.
    pub fn save_location(
        &self,
        folder: &Path,
        photo: &MediaFile,
        has_location: bool,
    ) -> Result<(), DatabaseError> {
        let Some(look) = Look::new(folder, photo) else {
            return Ok(());
        };
        let mut statement = self.connection.prepare_cached(
            "INSERT INTO photo_locations (path, size, modified_ns, has_location) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT DO UPDATE SET has_location = excluded.has_location",
        )?;
        statement.execute((look.path, look.size, look.modified_ns, has_location))?;
        Ok(())
    }

    /// Returns what a file in `folder` recorded about when it was taken, if it was read before and still looks the same.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn saved_time(
        &self,
        folder: &Path,
        file: &MediaFile,
    ) -> Result<Option<Recorded>, DatabaseError> {
        let Some(look) = Look::new(folder, file) else {
            return Ok(None);
        };
        let mut statement = self.connection.prepare_cached(
            "SELECT taken, utc_offset, time_zone FROM recorded_times
             WHERE path = ?1 AND size = ?2 AND modified_ns = ?3",
        )?;
        let recorded = statement
            .query_row((look.path, look.size, look.modified_ns), |row| {
                let taken: Option<String> = row.get(0)?;
                let offset: Option<i32> = row.get(1)?;
                let zone: Option<String> = row.get(2)?;
                Ok(Recorded {
                    taken: taken.and_then(|taken| taken.parse().ok()),
                    offset: offset.and_then(|offset| Offset::from_seconds(offset).ok()),
                    zone: zone.and_then(|zone| TimeZone::get(&zone).ok()),
                })
            })
            .optional()?;
        Ok(recorded)
    }

    /// Saves what a file in `folder` records about when it was taken, for [`saved_time`](Self::saved_time) to find.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed.
    pub fn save_time(
        &self,
        folder: &Path,
        file: &MediaFile,
        recorded: &Recorded,
    ) -> Result<(), DatabaseError> {
        let Some(look) = Look::new(folder, file) else {
            return Ok(());
        };
        let mut statement = self.connection.prepare_cached(
            "INSERT INTO recorded_times (path, size, modified_ns, taken, utc_offset, time_zone)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT DO UPDATE SET taken = excluded.taken, utc_offset = excluded.utc_offset,
                 time_zone = excluded.time_zone",
        )?;
        statement.execute((
            look.path,
            look.size,
            look.modified_ns,
            recorded.taken.map(|taken| taken.to_string()),
            recorded.offset.map(Offset::seconds),
            recorded.zone.as_ref().and_then(TimeZone::iana_name),
        ))?;
        Ok(())
    }

    /// Returns what was special about a video in `folder` when it was last read, if it still looks the same.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn saved_specials(
        &self,
        folder: &Path,
        video: &MediaFile,
    ) -> Result<Option<Vec<Special>>, DatabaseError> {
        let Some(look) = Look::new(folder, video) else {
            return Ok(None);
        };
        let mut statement = self.connection.prepare_cached(
            "SELECT specials FROM video_specials WHERE path = ?1 AND size = ?2 AND modified_ns = ?3",
        )?;
        let specials: Option<String> = statement
            .query_row((look.path, look.size, look.modified_ns), |row| row.get(0))
            .optional()?;
        // One that can't be understood is read again.
        Ok(specials.and_then(|specials| serde_json::from_str(&specials).ok()))
    }

    /// Saves what is special about a video in `folder`, for [`saved_specials`](Self::saved_specials) to find.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed.
    pub fn save_specials(
        &self,
        folder: &Path,
        video: &MediaFile,
        specials: &[Special],
    ) -> Result<(), DatabaseError> {
        let Some(look) = Look::new(folder, video) else {
            return Ok(());
        };
        let mut statement = self.connection.prepare_cached(
            "INSERT INTO video_specials (path, size, modified_ns, specials) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT DO UPDATE SET specials = excluded.specials",
        )?;
        let specials = serde_json::json!(specials).to_string();
        statement.execute((look.path, look.size, look.modified_ns, specials))?;
        Ok(())
    }

    /// Remembers that `server` has a file with these contents, which it calls `asset_id`.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed.
    pub fn record_upload(
        &self,
        server: &ServerId,
        checksum: &Checksum,
        asset_id: &str,
        recorded_at: Timestamp,
    ) -> Result<(), DatabaseError> {
        let mut statement = self.connection.prepare_cached(
            "INSERT INTO uploads (server, sha1, asset_id, recorded_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT DO UPDATE SET asset_id = excluded.asset_id, recorded_at = excluded.recorded_at,
                 is_deleted = 0",
        )?;
        statement.execute((server.to_string(), checksum, asset_id, moment(recorded_at)))?;
        Ok(())
    }

    /// Remembers what `server` answered when asked about `checksums`: `existing` has the ones it has, with what it calls
    /// them. Any others that it used to have were deleted there.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be changed. Nothing is changed then.
    pub fn record_existing(
        &self,
        server: &ServerId,
        checksums: &[Checksum],
        existing: &HashMap<Checksum, String>,
        recorded_at: Timestamp,
    ) -> Result<(), DatabaseError> {
        // Much quicker than saving each change by itself. Undone if it is dropped before the commit.
        let transaction = self.connection.unchecked_transaction()?;
        for checksum in checksums {
            if let Some(asset_id) = existing.get(checksum) {
                self.record_upload(server, checksum, asset_id, recorded_at)?;
            } else {
                let mut statement = self.connection.prepare_cached(
                    "UPDATE uploads SET is_deleted = 1 WHERE server = ?1 AND sha1 = ?2",
                )?;
                statement.execute((server.to_string(), checksum))?;
            }
        }
        transaction.commit()?;
        Ok(())
    }

    /// Forgets everything about what `server` has, for a new server that gets the ID of an old one.
    pub(crate) fn forget_uploads(&self, server: &ServerId) -> Result<(), DatabaseError> {
        for table in ["uploads", "matches"] {
            self.connection.execute(
                &format!("DELETE FROM {table} WHERE server = ?1"),
                [server.to_string()],
            )?;
        }
        Ok(())
    }

    /// Says why a file in `folder` with these contents shouldn't be uploaded to `server` by itself, if there is a
    /// reason. Only for files that the server doesn't have.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn withheld(
        &self,
        server: &ServerId,
        folder: &Path,
        file: &MediaFile,
        checksum: &Checksum,
    ) -> Result<Option<Withheld>, DatabaseError> {
        let server = server.to_string();
        let is_deleted = self
            .connection
            .prepare_cached("SELECT 1 FROM uploads WHERE server = ?1 AND sha1 = ?2 AND is_deleted")?
            .exists((&server, checksum))?;
        if is_deleted {
            return Ok(Some(Withheld::Deleted));
        }
        let passed_over: Option<(bool, bool)> = self
            .connection
            .prepare_cached(
                "SELECT by_user, EXISTS (SELECT 1 FROM made_files WHERE sha1 = ?1)
                 FROM passed_over WHERE sha1 = ?1",
            )?
            .query_row([checksum], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        if let Some((is_by_user, is_made)) = passed_over {
            return Ok(Some(match (is_by_user, is_made) {
                (true, _) => Withheld::ByUser,
                (false, true) => Withheld::Made,
                (false, false) => Withheld::PassedOver,
            }));
        }
        let Some(look) = Look::new(folder, file) else {
            return Ok(None);
        };
        // Whatever Picha imports, changes or makes itself is in `imports` or `made_files`, so a new photo that took the
        // name of an old one doesn't count as changed.
        let is_changed = self
            .connection
            .prepare_cached(
                "SELECT 1 FROM file_checksums JOIN uploads USING (sha1)
                 WHERE path = ?1 AND server = ?2 AND sha1 != ?3
                   AND NOT EXISTS (SELECT 1 FROM imports WHERE imports.sha1 = ?3)
                   AND NOT EXISTS (SELECT 1 FROM made_files WHERE made_files.sha1 = ?3)",
            )?
            .exists((look.path, &server, checksum))?;
        Ok(is_changed.then_some(Withheld::Changed))
    }

    /// Whether `server` had this file in `folder` at the last sync. Also `false` if the file has changed since it was last
    /// read, or was never read.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn is_uploaded(
        &self,
        server: &ServerId,
        folder: &Path,
        file: &MediaFile,
    ) -> Result<bool, DatabaseError> {
        let Some(checksum) = self.saved_checksum(folder, file)? else {
            return Ok(false);
        };
        let mut statement = self.connection.prepare_cached(
            "SELECT 1 FROM uploads WHERE server = ?1 AND sha1 = ?2 AND NOT is_deleted",
        )?;
        Ok(statement.exists((server.to_string(), checksum))?)
    }

    /// Whether any server had this file in `folder` at the last sync with it, or has another version of it. `false` in the same cases as
    /// [`Self::is_uploaded`].
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn is_uploaded_anywhere(
        &self,
        folder: &Path,
        file: &MediaFile,
    ) -> Result<bool, DatabaseError> {
        match self.saved_checksum(folder, file)? {
            Some(checksum) => self.is_on_any_server(&checksum),
            None => Ok(false),
        }
    }

    /// Whether any server had a file with these contents at the last sync with it, or has another version of it.
    pub(crate) fn is_on_any_server(&self, checksum: &Checksum) -> Result<bool, DatabaseError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT 1 FROM uploads WHERE sha1 = ?1 AND NOT is_deleted
                 UNION ALL SELECT 1 FROM matches WHERE sha1 = ?1 AND NOT is_rejected",
        )?;
        Ok(statement.exists([checksum])?)
    }

    /// Where a file with these contents was imported from, if it was.
    pub(crate) fn import_source(
        &self,
        checksum: &Checksum,
    ) -> Result<Option<PathBuf>, DatabaseError> {
        let source: Option<String> = self
            .connection
            .prepare_cached("SELECT source_path FROM imports WHERE sha1 = ?1")?
            .query_row([checksum], |row| row.get(0))
            .optional()?;
        Ok(source.map(Into::into))
    }

    /// Starts a batch in the history, and returns its ID. `undoes` is the batch it undoes, if any.
    pub(crate) fn add_edit_batch(
        &self,
        description: &str,
        undoes: Option<i64>,
        created_at: Timestamp,
    ) -> Result<i64, DatabaseError> {
        self.connection.execute(
            "INSERT INTO edit_batches (description, created_at, undoes) VALUES (?1, ?2, ?3)",
            (description, moment(created_at), undoes),
        )?;
        Ok(self.connection.last_insert_rowid())
    }

    pub(crate) fn edit_description(&self, batch: i64) -> Result<String, DatabaseError> {
        let description = self.connection.query_row(
            "SELECT description FROM edit_batches WHERE id = ?1",
            [batch],
            |row| row.get(0),
        )?;
        Ok(description)
    }

    /// Adds a file to the history, just before it is replaced. The new contents count as imported from the same place, and
    /// their checksum is saved.
    pub(crate) fn record_edit(
        &self,
        import_folder: &Path,
        edit: &NewEdit,
    ) -> Result<(), DatabaseError> {
        // Undone if it is dropped before the commit.
        let transaction = self.connection.unchecked_transaction()?;
        self.connection.execute(
            "INSERT INTO edited_files (batch, path, old_sha1, new_sha1, old_modified_ns)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            (
                edit.batch,
                import_path(import_folder, edit.old_file)?,
                edit.old_checksum,
                edit.new_checksum,
                nanoseconds(edit.old_file.modified),
            ),
        )?;
        let file = self.connection.last_insert_rowid();
        for TagChange { tag, old, new } in edit.tags {
            self.connection
                .prepare_cached(
                    "INSERT INTO edited_tags (file, tag, old_value, new_value) VALUES (?1, ?2, ?3, ?4)",
                )?
                .execute((file, tag, old, new))?;
        }
        self.connection.execute(
            "INSERT INTO imports (sha1, source_path, import_path, imported_at)
             SELECT ?2, source_path, import_path, imported_at FROM imports WHERE sha1 = ?1
             ON CONFLICT DO NOTHING",
            (edit.old_checksum, edit.new_checksum),
        )?;
        // A photo that was deleted from a server stays deleted there.
        self.connection.execute(
            "INSERT INTO uploads (server, sha1, asset_id, recorded_at, is_deleted)
             SELECT server, ?2, asset_id, recorded_at, 1 FROM uploads WHERE sha1 = ?1 AND is_deleted
             ON CONFLICT DO NOTHING",
            (edit.old_checksum, edit.new_checksum),
        )?;
        self.connection.execute(
            "INSERT INTO passed_over (sha1, by_user) SELECT ?2, by_user FROM passed_over WHERE sha1 = ?1
             ON CONFLICT DO NOTHING",
            (edit.old_checksum, edit.new_checksum),
        )?;
        // Whether it was made from another file, or others from it.
        self.connection.execute(
            "INSERT INTO made_files (sha1, source_sha1, recipe)
             SELECT ?2, source_sha1, recipe FROM made_files WHERE sha1 = ?1
             UNION ALL SELECT sha1, ?2, recipe FROM made_files WHERE source_sha1 = ?1
             ON CONFLICT DO NOTHING",
            (edit.old_checksum, edit.new_checksum),
        )?;
        self.save_checksum(import_folder, edit.new_file, &edit.new_checksum)?;
        // Saves reading the photo again, unless the change was about its location.
        let is_about_location = edit.tags.iter().any(|change| change.tag.contains("GPS"));
        if !is_about_location
            && let Some(has_location) = self.saved_location(import_folder, edit.old_file)?
        {
            self.save_location(import_folder, edit.new_file, has_location)?;
        }
        transaction.commit()?;
        Ok(())
    }

    /// Takes a file out of the history again, as it couldn't be replaced after all.
    pub(crate) fn forget_edit(
        &self,
        batch: i64,
        import_folder: &Path,
        file: &MediaFile,
    ) -> Result<(), DatabaseError> {
        let edited = (batch, import_path(import_folder, file)?);
        let transaction = self.connection.unchecked_transaction()?;
        self.connection.execute(
            "DELETE FROM edited_tags
             WHERE file IN (SELECT id FROM edited_files WHERE batch = ?1 AND path = ?2)",
            edited,
        )?;
        self.connection.execute(
            "DELETE FROM edited_files WHERE batch = ?1 AND path = ?2",
            edited,
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Returns the files of a batch, apart from those that were already undone.
    pub(crate) fn edited_files(&self, batch: i64) -> Result<Vec<EditedFile>, DatabaseError> {
        let mut statement = self.connection.prepare(
            "SELECT id, path, new_sha1, old_modified_ns FROM edited_files AS edited
             WHERE batch = ?1 AND NOT EXISTS (
               SELECT 1 FROM edited_files AS undone
               JOIN edit_batches ON edit_batches.id = undone.batch
               WHERE edit_batches.undoes = edited.batch AND undone.path = edited.path
             )
             ORDER BY path",
        )?;
        let files = statement.query_map([batch], |row| {
            Ok((
                row.get::<_, i64>("id")?,
                EditedFile {
                    path: row.get::<_, String>("path")?.into(),
                    new_checksum: row.get("new_sha1")?,
                    old_modified: from_nanoseconds(row.get("old_modified_ns")?),
                    tags: Vec::new(),
                },
            ))
        })?;
        let mut files = files.collect::<Result<Vec<_>, _>>()?;

        let mut statement = self
            .connection
            .prepare("SELECT tag, old_value, new_value FROM edited_tags WHERE file = ?1")?;
        for (id, file) in &mut files {
            let tags = statement.query_map([*id], |row| {
                Ok(TagChange {
                    tag: row.get("tag")?,
                    old: row.get("old_value")?,
                    new: row.get("new_value")?,
                })
            })?;
            file.tags = tags.collect::<Result<_, _>>()?;
        }
        Ok(files.into_iter().map(|(_, file)| file).collect())
    }

    /// Returns what a tag of a file was before the first change to it, and after the last one. `None` if it was never
    /// changed, added or removed.
    pub(crate) fn tag_history(
        &self,
        import_folder: &Path,
        file: &MediaFile,
        tag: &str,
    ) -> Result<Option<(String, String)>, DatabaseError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT old_value, new_value FROM edited_tags JOIN edited_files ON edited_files.id = edited_tags.file
             WHERE path = ?1 AND tag = ?2 ORDER BY edited_files.id",
        )?;
        let changes = statement
            .query_map((import_path(import_folder, file)?, tag), |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<Result<Vec<(Option<String>, Option<String>)>, _>>()?;
        let first = changes.first().and_then(|(old, _)| old.clone());
        let last = changes.last().and_then(|(_, new)| new.clone());
        Ok(first.zip(last))
    }

    /// Returns what was changed, newest first. Batches in which no file was changed are left out.
    ///
    /// # Errors
    ///
    /// Returns an error if the database can't be read.
    pub fn edit_history(&self) -> Result<Vec<EditBatch>, DatabaseError> {
        let mut statement = self.connection.prepare(
            "SELECT edit_batches.id, description, created_at,
               count(*) AS files,
               sum(EXISTS (
                 SELECT 1 FROM edited_files AS undone
                 JOIN edit_batches AS undo ON undo.id = undone.batch
                 WHERE undo.undoes = edited.batch AND undone.path = edited.path
               )) AS undone,
               max(EXISTS (SELECT 1 FROM uploads WHERE sha1 = edited.new_sha1 AND NOT is_deleted)) AS is_uploaded
             FROM edit_batches JOIN edited_files AS edited ON edited.batch = edit_batches.id
             GROUP BY edit_batches.id ORDER BY edit_batches.id DESC",
        )?;
        let batches = statement.query_map([], |row| {
            let (files, undone): (u32, u32) = (row.get("files")?, row.get("undone")?);
            let state = if undone == files {
                EditState::Undone
            } else if row.get("is_uploaded")? {
                EditState::Uploaded
            } else {
                EditState::InPlace
            };
            Ok(EditBatch {
                id: row.get("id")?,
                description: row.get("description")?,
                created_at: row
                    .get::<_, String>("created_at")?
                    .parse()
                    .unwrap_or_default(),
                files,
                state,
            })
        })?;
        Ok(batches.collect::<Result<_, _>>()?)
    }
}

/// A file that is about to be replaced by one with other metadata.
pub(crate) struct NewEdit<'a> {
    pub batch: i64,
    pub old_file: &'a MediaFile,
    pub old_checksum: Checksum,
    pub new_file: &'a MediaFile,
    pub new_checksum: Checksum,
    pub tags: &'a [TagChange],
}

/// A file in the history.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EditedFile {
    /// Within the import folder.
    pub path: PathBuf,
    pub new_checksum: Checksum,
    pub old_modified: SystemTime,
    pub tags: Vec<TagChange>,
}

/// Files whose metadata was changed in one go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditBatch {
    pub id: i64,
    pub description: String,
    pub created_at: Timestamp,
    pub files: u32,
    pub state: EditState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditState {
    /// It can be undone.
    InPlace,
    Undone,
    /// A server has at least one of the files, so it can't be undone any more.
    Uploaded,
}

/// How a file is recognised without reading it.
struct Look<'a> {
    /// Within its folder, so that it is the same wherever a card is mounted.
    path: &'a str,
    size: i64,
    modified_ns: i64,
}

impl<'a> Look<'a> {
    /// Returns `None` if the file can't be described exactly, such as when its path isn't valid UTF-8. It is then read
    /// every time.
    fn new(folder: &Path, file: &'a MediaFile) -> Option<Self> {
        Some(Self {
            path: file.path.strip_prefix(folder).ok()?.to_str()?,
            size: file.size.try_into().ok()?,
            modified_ns: nanoseconds(file.modified)?,
        })
    }
}

impl ToSql for Checksum {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(self.as_bytes().into())
    }
}

impl FromSql for Checksum {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        FromSql::column_result(value).map(Self::from_bytes)
    }
}

impl ToSql for Recipe {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(serde_json::json!(self).to_string().into())
    }
}

impl FromSql for Recipe {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        serde_json::from_str(value.as_str()?).map_err(|error| FromSqlError::Other(error.into()))
    }
}

/// Returns `None` for a time that is centuries away.
fn nanoseconds(time: SystemTime) -> Option<i64> {
    let time = Timestamp::try_from(time).ok()?;
    time.as_nanosecond().try_into().ok()
}

fn from_nanoseconds(nanoseconds: i64) -> SystemTime {
    let distance = Duration::from_nanos(nanoseconds.unsigned_abs());
    if nanoseconds < 0 {
        SystemTime::UNIX_EPOCH - distance
    } else {
        SystemTime::UNIX_EPOCH + distance
    }
}

/// Returns a file's path within the import folder. It has to be exact, as the file is looked for there later.
fn import_path<'a>(import_folder: &Path, file: &'a MediaFile) -> Result<&'a str, DatabaseError> {
    file.path
        .strip_prefix(import_folder)
        .unwrap_or(&file.path)
        .to_str()
        .ok_or_else(|| DatabaseError::NotText(file.path.clone()))
}

/// Returns a folder's path as it is stored, so that `/photos/` and `/photos` are the same.
fn source_path(folder: &Path) -> Result<String, DatabaseError> {
    let folder: PathBuf = folder.components().collect();
    folder
        .into_os_string()
        .into_string()
        .map_err(|folder| DatabaseError::NotText(folder.into()))
}

/// Writes a moment as it is stored, such as `2026-12-26T10:15:30Z`. Always in whole seconds, so that times sort
/// correctly as text.
fn moment(time: Timestamp) -> String {
    time.strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[cfg(test)]
mod tests {
    use std::thread;

    use tempfile::TempDir;

    use super::*;
    use crate::{hash::hash_reader, media::MediaKind};

    fn database_path() -> (TempDir, PathBuf) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("new/state.db");
        (folder, path)
    }

    #[test]
    fn migrations_are_valid() {
        MIGRATIONS.validate().unwrap();
    }

    #[test]
    fn keeps_its_contents_when_reopened() {
        let (_folder, path) = database_path();
        let database = Database::open(&path).unwrap();
        database.add_source(&source("/photos")).unwrap();
        drop(database);

        let database = Database::open(&path).unwrap();
        assert_eq!(database.sources().unwrap(), [source("/photos")]);
    }

    #[test]
    fn can_be_open_twice() {
        let (_folder, path) = database_path();
        let window = Database::open(&path).unwrap();
        let command = Database::open(&path).unwrap();
        window
            .connection
            .execute_batch("BEGIN IMMEDIATE; INSERT INTO sources (path, name) VALUES ('/a', 'a');")
            .unwrap();
        // Sees the database as it was before the unfinished change.
        assert!(command.sources().unwrap().is_empty());
    }

    #[test]
    fn can_be_created_by_many_threads_at_once() {
        for _ in 0..20 {
            let (_folder, path) = database_path();
            thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(|| Database::open(&path).unwrap());
                }
            });
        }
    }

    #[test]
    fn refuses_a_database_from_a_newer_version() {
        let (_folder, path) = database_path();
        let database = Database::open(&path).unwrap();
        database
            .connection
            .pragma_update(None, "user_version", 1000)
            .unwrap();
        drop(database);

        let error = Database::open(&path).unwrap_err();
        assert!(matches!(error, DatabaseError::TooNew(_)), "{error}");
    }

    #[test]
    fn refuses_a_file_that_is_not_a_database() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("state.db");
        fs::write(&path, "not a database, but long enough to look at").unwrap();
        Database::open(&path).unwrap_err();
        assert!(fs::read_to_string(&path).unwrap().starts_with("not a"));
    }

    fn source(folder: &str) -> Source {
        Source::from_folder(folder.into())
    }

    fn new_database() -> (TempDir, Database) {
        let (folder, path) = database_path();
        let database = Database::open(&path).unwrap();
        (folder, database)
    }

    #[test]
    fn remembers_what_each_server_has() {
        let (_folder, database) = new_database();
        let [home, work] = ["home", "work"].map(|id| id.parse::<ServerId>().unwrap());
        let folder = Path::new("/photos");
        let [a, b] = ["/photos/a.jpg", "/photos/b.jpg"].map(photo);
        let [sum_a, sum_b] = ["a", "b"].map(|text| hash_reader(text.as_bytes()).unwrap());
        database.save_checksum(folder, &a, &sum_a).unwrap();
        database.save_checksum(folder, &b, &sum_b).unwrap();
        let now = Timestamp::UNIX_EPOCH;
        database.record_upload(&home, &sum_a, "1", now).unwrap();

        let is_uploaded =
            |database: &Database, server, file| database.is_uploaded(server, folder, file).unwrap();
        assert!(is_uploaded(&database, &home, &a));
        assert!(!is_uploaded(&database, &work, &a));
        assert!(!is_uploaded(&database, &home, &b));

        // `a` was deleted from the server, and `b` arrived some other way.
        let existing = HashMap::from([(sum_b, "2".to_owned())]);
        database
            .record_existing(&home, &[sum_a, sum_b], &existing, now)
            .unwrap();
        assert!(!is_uploaded(&database, &home, &a));
        assert!(is_uploaded(&database, &home, &b));
        assert!(!database.is_uploaded_anywhere(folder, &a).unwrap());

        let withheld = |server| database.withheld(server, folder, &a, &sum_a).unwrap();
        assert_eq!(withheld(&home), Some(Withheld::Deleted));
        assert_eq!(withheld(&work), None);
        database.forget_uploads(&home).unwrap();
        assert_eq!(withheld(&home), None);
    }

    #[test]
    fn withholds_files_that_another_program_changed() {
        let (_folder, database) = new_database();
        let home: ServerId = "home".parse().unwrap();
        let folder = Path::new("/photos");
        let a = photo("/photos/a.jpg");
        let [old, new] = ["old", "new"].map(|text| hash_reader(text.as_bytes()).unwrap());
        let now = Timestamp::UNIX_EPOCH;
        let withheld = || database.withheld(&home, folder, &a, &new).unwrap();

        database.save_checksum(folder, &a, &old).unwrap();
        assert_eq!(withheld(), None);
        database.record_upload(&home, &old, "1", now).unwrap();
        assert_eq!(withheld(), Some(Withheld::Changed));

        // Another photo was imported to the same place.
        database
            .record_import(&new, Path::new("/card/a.jpg"), Path::new("a.jpg"), now)
            .unwrap();
        assert_eq!(withheld(), None);
    }

    #[test]
    fn saves_each_source_once() {
        let (_folder, database) = new_database();
        for folder in ["/photos/phone", "/run/media/me/EOS", "/photos/phone/"] {
            database.add_source(&source(folder)).unwrap();
        }
        let expected = ["/run/media/me/EOS", "/photos/phone"].map(source);
        assert_eq!(database.sources().unwrap(), expected);
    }

    #[test]
    fn names_a_source_after_its_folder() {
        assert_eq!(source("/run/media/me/EOS_DIGITAL/").name, "EOS_DIGITAL");
        assert_eq!(source("/").name, "/");
    }

    #[test]
    fn adding_a_source_again_keeps_its_new_name() {
        let (_folder, database) = new_database();
        let card = source("/run/media/me/EOS_DIGITAL");
        database.add_source(&card).unwrap();
        database.rename_source(&card.folder, "Canon card").unwrap();
        database.add_source(&card).unwrap();

        let sources = database.sources().unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].name, "Canon card");
    }

    #[test]
    fn removes_only_the_source_given() {
        let (_folder, database) = new_database();
        database.add_source(&source("/a")).unwrap();
        database.add_source(&source("/b")).unwrap();
        database.remove_source(Path::new("/a/")).unwrap();
        assert_eq!(database.sources().unwrap(), [source("/b")]);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_source_whose_name_is_not_text() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let (_folder, database) = new_database();
        let folder = Path::new(OsStr::from_bytes(b"/photos/\xff"));
        let error = database
            .add_source(&Source::from_folder(folder.to_owned()))
            .unwrap_err();
        assert!(matches!(error, DatabaseError::NotText(_)), "{error}");
    }

    #[test]
    fn recognises_the_same_photo_from_another_place() {
        let (_folder, database) = new_database();
        let photo = hash_reader(&b"photo"[..]).unwrap();
        let time = Timestamp::UNIX_EPOCH;
        assert!(!database.is_imported(&photo).unwrap());
        assert!(!database.has_imports().unwrap());

        let record = |source, imported| {
            database.record_import(&photo, Path::new(source), Path::new(imported), time)
        };
        record("/card/a.jpg", "2026-12-26/a.jpg").unwrap();
        record("/phone/b.jpg", "2026-12-27/b.jpg").unwrap();

        assert!(database.is_imported(&photo).unwrap());
        assert!(database.has_imports().unwrap());
        let another = hash_reader(&b"another photo"[..]).unwrap();
        assert!(!database.is_imported(&another).unwrap());
        let sources: String = database
            .connection
            .query_row("SELECT group_concat(source_path) FROM imports", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(sources, "/card/a.jpg");
    }

    fn photo(path: &str) -> MediaFile {
        MediaFile {
            path: path.into(),
            kind: MediaKind::Photo,
            size: 5,
            // With a fraction of a second, which must not be lost.
            modified: SystemTime::UNIX_EPOCH + Duration::from_millis(1_500),
        }
    }

    #[test]
    fn a_choice_of_the_user_outranks_a_guess() {
        let (_folder, database) = new_database();
        let checksum = hash_reader(&b"photo"[..]).unwrap();
        let server = "home".parse().unwrap();
        let withheld = || {
            let file = photo("/photos/a.jpg");
            let folder = Path::new("/photos");
            database
                .withheld(&server, folder, &file, &checksum)
                .unwrap()
        };
        database.record_passed_over(&checksum).unwrap();
        assert_eq!(withheld(), Some(Withheld::PassedOver));
        database.leave_out(&checksum).unwrap();
        assert_eq!(withheld(), Some(Withheld::ByUser));
        // A later comparison may take it as passed over again.
        database.record_passed_over(&checksum).unwrap();
        assert_eq!(withheld(), Some(Withheld::ByUser));
        database.include(&checksum).unwrap();
        assert_eq!(withheld(), None);
    }

    #[test]
    fn holds_back_what_it_made_until_the_user_includes_it() {
        let (_folder, database) = new_database();
        let [old, checksum, source] =
            ["old", "made", "source"].map(|text| hash_reader(text.as_bytes()).unwrap());
        let server = "home".parse().unwrap();
        let folder = Path::new("/photos");
        let file = photo("/photos/a_8x.mp4");
        let withheld = || {
            database
                .withheld(&server, folder, &file, &checksum)
                .unwrap()
        };
        // Another file with this name was uploaded before.
        database.save_checksum(folder, &file, &old).unwrap();
        let now = Timestamp::UNIX_EPOCH;
        database.record_upload(&server, &old, "1", now).unwrap();

        let recipe = Recipe::Video {
            speed: 8,
            telemetry: true,
        };
        let made = MadeFile {
            checksum,
            source,
            recipe,
        };
        database.record_made(folder, &file, &made).unwrap();
        assert_eq!(database.made_files().unwrap(), [made]);
        assert_eq!(withheld(), Some(Withheld::Made));
        database.include(&checksum).unwrap();
        assert_eq!(withheld(), None);
        database.leave_out(&checksum).unwrap();
        assert_eq!(withheld(), Some(Withheld::ByUser));
    }

    #[test]
    fn recipes_keep_their_names() {
        let names = |recipe: Recipe| serde_json::json!(recipe).to_string();
        assert_eq!(
            names(Recipe::Frame { number: 7 }),
            r#"{"frame":{"number":7}}"#
        );
        let video = Recipe::Video {
            speed: 8,
            telemetry: false,
        };
        assert_eq!(names(video), r#"{"video":{"speed":8,"telemetry":false}}"#);
    }

    #[test]
    fn allowing_another_kind_of_job_keeps_the_old_ones() {
        let (_folder, path) = database_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut connection = Connection::open(&path).unwrap();
        MIGRATIONS.to_version(&mut connection, 1).unwrap();
        connection
            .execute_batch(
                "INSERT INTO edit_batches (id, description, created_at) VALUES (4, 'Shift', '2026-12-28T10:00:00Z');
                 INSERT INTO jobs VALUES
                   (3, 'import', 'Card', '/card', '2026-12-28T10:00:00Z', NULL, 5, NULL, NULL, 6, 7, NULL),
                   (9, 'edit', 'Shift', '/photos', '2026-12-28T10:00:00Z', '2026-12-28T10:01:00Z', 0, 'failed',
                    'full', 0, 1, 4);
                 INSERT INTO job_files VALUES
                   (2, 3, 'a.jpg', zeroblob(20), 10, 'done', NULL),
                   (5, 9, NULL, NULL, NULL, 'failed', 'gone');",
            )
            .unwrap();
        let rows = |connection: &Connection, table: &str| {
            let mut statement = connection
                .prepare(&format!("SELECT * FROM {table} ORDER BY id"))
                .unwrap();
            let columns = statement.column_count();
            let rows = statement.query_map([], |row| {
                (0..columns).map(|column| row.get(column)).collect()
            });
            let rows: Vec<Vec<rusqlite::types::Value>> =
                rows.unwrap().collect::<Result<_, _>>().unwrap();
            rows
        };
        let before = ["jobs", "job_files"].map(|table| rows(&connection, table));
        assert_eq!(before.each_ref().map(Vec::len), [2, 2]);
        drop(connection);

        let connection = Database::open(&path).unwrap().connection;
        let after = ["jobs", "job_files"].map(|table| rows(&connection, table));
        assert_eq!(after, before);
        let add = |sql| connection.execute(sql, []);
        add("INSERT INTO jobs (kind, name, started_at) VALUES ('make', 'a', '2026-12-28T10:00:00Z')")
            .unwrap();
        add("INSERT INTO job_files (job, result) VALUES (10, 'done')").unwrap();
        add("INSERT INTO job_files (job, result) VALUES (11, 'done')").unwrap_err();
    }

    #[test]
    fn a_saved_checksum_is_only_for_files_that_look_the_same() {
        let (_folder, database) = new_database();
        let card = Path::new("/card");
        let file = photo("/card/DCIM/a.jpg");
        let checksum = hash_reader(&b"photo"[..]).unwrap();
        database.save_checksum(card, &file, &checksum).unwrap();

        let saved = |source: &str, file: &MediaFile| {
            database.saved_checksum(Path::new(source), file).unwrap()
        };
        assert_eq!(saved("/card", &file), Some(checksum));
        assert_eq!(saved("/disk1", &photo("/disk1/DCIM/a.jpg")), Some(checksum));

        assert_eq!(saved("/card", &photo("/card/DCIM/b.jpg")), None);
        let resized = MediaFile {
            size: 6,
            ..file.clone()
        };
        assert_eq!(saved("/card", &resized), None);
        let modified = MediaFile {
            modified: SystemTime::UNIX_EPOCH + Duration::from_secs(1),
            ..file
        };
        assert_eq!(saved("/card", &modified), None);
    }

    #[test]
    fn stores_moments_in_whole_seconds() {
        let time: Timestamp = "2026-12-26T13:15:30.987+03:00".parse().unwrap();
        assert_eq!(moment(time), "2026-12-26T10:15:30Z");
    }

    #[test]
    fn rejects_a_time_in_another_format() {
        let (_folder, database) = new_database();
        let insert = |time: &str| {
            database.connection.execute(
                "INSERT INTO imports VALUES (randomblob(20), '/a', 'a', ?1)",
                [time],
            )
        };
        insert("2026-12-26T10:15:30Z").unwrap();
        insert("2026-12-26 10:15:30").unwrap_err();
        insert("2026-12-26T10:15:30.5Z").unwrap_err();
    }
}
