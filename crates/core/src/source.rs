//! What is in a folder to import from.

use std::path::Path;

use crate::{
    database::{Database, DatabaseError},
    library,
    scan::MediaFile,
};

/// A photo or video in a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    pub file: MediaFile,
    /// Whether the file is known to have been imported, from this source or another.
    pub is_imported: bool,
}

/// Lists the photos and videos in `source`, newest first. It is empty if the folder isn't there.
///
/// No file is read, so one that was never read before counts as new. An import may still skip it, if it has the same
/// contents as something already imported.
///
/// This looks at every file, so it must not run on a thread that has to stay responsive.
///
/// # Errors
///
/// Returns an error if the database can't be read.
pub fn list(database: &Database, source: &Path) -> Result<Vec<SourceFile>, DatabaseError> {
    library::list(source)
        .into_iter()
        .map(|file| {
            let is_imported = match database.saved_checksum(source, &file)? {
                Some(checksum) => database.is_imported(&checksum)?,
                None => false,
            };
            Ok(SourceFile { file, is_imported })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use jiff::ZonedDateTime;
    use tempfile::TempDir;

    use super::*;
    use crate::{CancellationToken, import};

    struct Fixture {
        root: TempDir,
        database: Database,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            fs::create_dir(root.path().join("card")).unwrap();
            let database = Database::open(&root.path().join("state.db")).unwrap();
            Self { root, database }
        }

        fn write(&self, name: &str, contents: &str) {
            fs::write(self.root.path().join("card").join(name), contents).unwrap();
        }

        fn import(&self) {
            import::import(
                &self.database,
                &self.root.path().join("card"),
                &self.root.path().join("imported"),
                &ZonedDateTime::now(),
                &CancellationToken::new(),
                |_| {},
            )
            .unwrap();
        }

        /// The names of the files that are new, and of those that are imported.
        fn list(&self) -> (Vec<String>, Vec<String>) {
            let mut files = list(&self.database, &self.root.path().join("card")).unwrap();
            files.sort_by(|a, b| a.file.path.cmp(&b.file.path));
            let (imported, new): (Vec<_>, Vec<_>) =
                files.into_iter().partition(|file| file.is_imported);
            (names(&new), names(&imported))
        }
    }

    fn names(files: &[SourceFile]) -> Vec<String> {
        files
            .iter()
            .map(|file| file.file.path.file_name().unwrap().to_string_lossy().into())
            .collect()
    }

    #[test]
    fn files_are_new_until_they_are_imported() {
        let fixture = Fixture::new();
        fixture.write("a.jpg", "a");
        fixture.write("a.xmp", "sidecar");
        assert_eq!(fixture.list(), (vec!["a.jpg".into()], vec![]));

        fixture.import();
        fixture.write("b.jpg", "b");
        assert_eq!(fixture.list(), (vec!["b.jpg".into()], vec!["a.jpg".into()]));
    }

    #[test]
    fn a_file_that_changed_is_new_again() {
        let fixture = Fixture::new();
        fixture.write("a.jpg", "a");
        fixture.import();
        // Replaces the file, as the imported one is a hard link to it.
        fs::remove_file(fixture.root.path().join("card/a.jpg")).unwrap();
        fixture.write("a.jpg", "another photo");
        assert_eq!(fixture.list(), (vec!["a.jpg".into()], vec![]));
    }

    #[test]
    fn a_missing_folder_is_empty() {
        let fixture = Fixture::new();
        let files = list(&fixture.database, Path::new("/no/such/folder")).unwrap();
        assert!(files.is_empty());
    }
}
