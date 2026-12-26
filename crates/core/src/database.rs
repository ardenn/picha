//! What Picha knows about this computer's files, kept in a small database.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use directories::ProjectDirs;
use rusqlite::Connection;
use rusqlite_migration::{M, MigrationDefinitionError, Migrations};

/// The steps that build the tables. Databases record how many they have had, so a step that has been released must
/// never change: add a new one instead.
const STEPS: &[M] = &[M::up(include_str!("migrations/1-import.sql"))];
const MIGRATIONS: Migrations = Migrations::from_slice(STEPS);

#[derive(Debug)]
pub struct Database {
    #[cfg_attr(not(test), expect(dead_code, reason = "nothing is stored yet"))]
    connection: Connection,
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
}

/// Where the database is kept, usually `~/.local/share/picha/state.db`.
///
/// # Errors
///
/// Returns an error if the user has no home folder.
pub fn default_path() -> Result<PathBuf, DatabaseError> {
    let folders =
        ProjectDirs::from("dev", "makalila", "picha").ok_or(DatabaseError::NoHomeFolder)?;
    Ok(folders.data_local_dir().join("state.db"))
}

impl Database {
    /// Opens the database at `path`, creating it if needed, and brings its tables up to date.
    ///
    /// # Errors
    ///
    /// Returns an error if the file can't be created or isn't a database, or if a newer version of Picha made it.
    pub fn open(path: &Path) -> Result<Self, DatabaseError> {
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
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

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
        database
            .connection
            .execute("INSERT INTO sources (path) VALUES ('/photos')", [])
            .unwrap();
        drop(database);

        let database = Database::open(&path).unwrap();
        let source: String = database
            .connection
            .query_row("SELECT path FROM sources", [], |row| row.get(0))
            .unwrap();
        assert_eq!(source, "/photos");
    }

    #[test]
    fn can_be_open_twice() {
        let (_folder, path) = database_path();
        let window = Database::open(&path).unwrap();
        let command = Database::open(&path).unwrap();
        window
            .connection
            .execute_batch("BEGIN IMMEDIATE; INSERT INTO sources (path) VALUES ('/photos');")
            .unwrap();
        // Sees the database as it was before the unfinished change.
        let count: i64 = command
            .connection
            .query_row("SELECT count(*) FROM sources", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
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
}
