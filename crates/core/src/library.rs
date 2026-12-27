//! What is in the import folder.

use std::{cmp::Reverse, path::Path};

use crate::{
    media::MediaKind,
    scan::{MediaFile, scan},
};

/// Lists the photos and videos in `import_folder`, newest first. It is empty if the folder isn't there.
///
/// Goes by the modified time, which cameras set when a photo is taken, and which importing keeps. Anything that can't
/// be read is left out, as an import or a sync reports it.
///
/// This looks at every file, so it must not run on a thread that has to stay responsive.
#[must_use]
pub fn list(import_folder: &Path) -> Vec<MediaFile> {
    let mut files: Vec<_> = scan(import_folder)
        .filter_map(Result::ok)
        .filter(|file| file.kind != MediaKind::Sidecar)
        .collect();
    // Photos taken within the same second go by name, which cameras number.
    files.sort_by(|a, b| {
        let newest_first = Reverse(a.modified).cmp(&Reverse(b.modified));
        newest_first.then_with(|| b.path.cmp(&a.path))
    });
    files
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{self, File},
        time::{Duration, SystemTime},
    };

    use super::*;

    #[test]
    fn lists_the_newest_first_without_sidecars() {
        let folder = tempfile::tempdir().unwrap();
        fs::create_dir(folder.path().join("2026-12-26")).unwrap();
        for (name, seconds) in [
            ("2026-12-26/IMG_1.jpg", 10),
            ("2026-12-26/IMG_3.mp4", 30),
            ("IMG_2.jpg", 10),
            ("IMG_4.xmp", 40),
        ] {
            let file = File::create(folder.path().join(name)).unwrap();
            let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
            file.set_modified(modified).unwrap();
        }
        let names: Vec<_> = list(folder.path())
            .iter()
            .map(|file| file.path.file_name().unwrap().to_owned())
            .collect();
        assert_eq!(names, ["IMG_3.mp4", "IMG_2.jpg", "IMG_1.jpg"]);
    }

    #[test]
    fn a_missing_folder_is_empty() {
        assert!(list(Path::new("/no/such/folder")).is_empty());
    }
}
