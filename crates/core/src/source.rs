//! What is in a folder to import from.

use std::path::Path;

use directories::UserDirs;

use crate::{
    database::{Database, DatabaseError},
    import::plan::{PlanError, check_overlap},
    library,
    scan::MediaFile,
};

/// Why a folder may be a poor choice to import from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Concern {
    /// The import folder is inside it, or the other way round, so an import would be refused.
    Overlap,
    /// It holds all kinds of files, such as the home folder or Downloads, and all their photos and videos would be imported.
    Shared,
}

/// Looks for a reason not to import from `folder`. `import_folder` is `None` if it isn't known.
#[must_use]
pub fn find_concern(folder: &Path, import_folder: Option<&Path>) -> Option<Concern> {
    let users = UserDirs::new();
    let home = users.as_ref().map(UserDirs::home_dir);
    let shared: Vec<_> = users
        .iter()
        .flat_map(|users| {
            [
                users.desktop_dir(),
                users.document_dir(),
                users.download_dir(),
                users.audio_dir(),
                users.public_dir(),
                users.template_dir(),
            ]
        })
        .flatten()
        .collect();
    find_concern_with(folder, import_folder, home, &shared)
}

fn find_concern_with(
    folder: &Path,
    import_folder: Option<&Path>,
    home: Option<&Path>,
    shared: &[&Path],
) -> Option<Concern> {
    let overlaps = |import_folder| {
        let result = check_overlap(folder, import_folder);
        matches!(result, Err(PlanError::Overlap { .. }))
    };
    if import_folder.is_some_and(overlaps) {
        return Some(Concern::Overlap);
    }
    // The home folder, or one that it is in, such as the whole disk.
    let has_home = home.is_some_and(|home| home.starts_with(folder));
    (has_home || shared.contains(&folder)).then_some(Concern::Shared)
}

/// A photo or video in a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    pub file: MediaFile,
    /// Whether the file is known to have been imported, from this source or another.
    pub is_imported: bool,
    /// Whether it counts as imported although it wasn't copied, as Immich has another version of it.
    pub is_uncopied: bool,
    /// Whether the user chose not to import it. It is then neither new nor imported.
    pub is_declined: bool,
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
            let (is_imported, is_uncopied, is_declined) =
                match database.saved_checksum(source, &file)? {
                    Some(checksum) => (
                        database.is_imported(&checksum)?,
                        database.is_uncopied(&checksum)?,
                        database.is_declined(&checksum)?,
                    ),
                    None => (false, false, false),
                };
            Ok(SourceFile {
                file,
                is_imported,
                is_uncopied,
                is_declined,
            })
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

    #[test]
    fn warns_about_folders_that_are_for_more_than_photos() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home/me");
        let downloads = home.join("Downloads");
        let imports = root.path().join("disk/Picha");
        for folder in [&downloads.join("trip"), &imports] {
            fs::create_dir_all(folder).unwrap();
        }
        let find = |folder: &Path, imports: Option<&Path>| {
            find_concern_with(folder, imports, Some(&home), &[&downloads])
        };
        for folder in [Path::new("/"), &root.path().join("home"), &home, &downloads] {
            assert_eq!(find(folder, None), Some(Concern::Shared), "{folder:?}");
        }
        assert_eq!(find(&downloads.join("trip"), Some(&imports)), None);
        for folder in [root.path(), &imports, &imports.join("2026-12-28")] {
            assert_eq!(
                find(folder, Some(&imports)),
                Some(Concern::Overlap),
                "{folder:?}"
            );
        }
    }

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
