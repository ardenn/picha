//! Which files in the import folder belong together: a video with what was made from it, and the chapters of a long
//! recording.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use crate::{
    database::{Database, DatabaseError},
    media::MediaKind,
    recipe::Recipe,
    scan::MediaFile,
};

/// How another file is related to the one that this is about. In the order to show them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Relation {
    /// This one was made from it.
    Original,
    /// It is this chapter of the same recording.
    Chapter(u32),
    /// It was made from this one.
    Made(Recipe),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Related {
    pub path: PathBuf,
    pub relation: Relation,
}

/// What belongs to a file. There is at least one other.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Relatives {
    /// Which chapter of a recording the file itself is, if there are others.
    pub chapter: Option<u32>,
    pub others: Vec<Related>,
}

/// Finds what belongs to each of these files, which are in `import_folder`. Leaves out those that stand alone.
///
/// Files that were made from others go by what the database knows. Chapters go by the names that a GoPro gives them,
/// and have to be in the same folder, as the camera starts to count again at some point.
///
/// # Errors
///
/// Returns an error if the database can't be read.
pub fn find(
    database: &Database,
    import_folder: &Path,
    files: &[MediaFile],
) -> Result<HashMap<PathBuf, Relatives>, DatabaseError> {
    let mut relatives = HashMap::new();
    find_chapters(files, &mut relatives);
    find_made(database, import_folder, files, &mut relatives)?;
    for found in relatives.values_mut() {
        found
            .others
            .sort_by(|a, b| (a.relation, &a.path).cmp(&(b.relation, &b.path)));
    }
    Ok(relatives)
}

fn find_made(
    database: &Database,
    import_folder: &Path,
    files: &[MediaFile],
    relatives: &mut HashMap<PathBuf, Relatives>,
) -> Result<(), DatabaseError> {
    let made_files = database.made_files()?;
    if made_files.is_empty() {
        return Ok(());
    }
    // Two files can have the same contents.
    let mut by_checksum: HashMap<_, Vec<&Path>> = HashMap::new();
    for file in files {
        if let Some(checksum) = database.saved_checksum(import_folder, file)? {
            by_checksum.entry(checksum).or_default().push(&file.path);
        }
    }
    let with = |checksum| by_checksum.get(checksum).into_iter().flatten().copied();
    for made in &made_files {
        for original in with(&made.source) {
            for copy in with(&made.checksum) {
                add(relatives, copy, original, Relation::Original);
                add(relatives, original, copy, Relation::Made(made.recipe));
            }
        }
    }
    Ok(())
}

fn find_chapters(files: &[MediaFile], relatives: &mut HashMap<PathBuf, Relatives>) {
    let mut recordings: HashMap<_, Vec<(u32, &Path)>> = HashMap::new();
    for file in files.iter().filter(|file| file.kind == MediaKind::Video) {
        if let Some((recording, chapter)) = chapter(&file.path) {
            let key = (file.path.parent(), recording);
            let chapters = recordings.entry(key).or_default();
            chapters.push((chapter, &file.path));
        }
    }
    for chapters in recordings.values().filter(|chapters| chapters.len() > 1) {
        for &(number, path) in chapters {
            relatives.entry(path.to_owned()).or_default().chapter = Some(number);
            for &(other, other_path) in chapters.iter().filter(|(_, other)| *other != path) {
                add(relatives, path, other_path, Relation::Chapter(other));
            }
        }
    }
}

/// Adds `other` to what belongs to `path`.
fn add(relatives: &mut HashMap<PathBuf, Relatives>, path: &Path, other: &Path, relation: Relation) {
    let found = relatives.entry(path.to_owned()).or_default();
    found.others.push(Related {
        path: other.to_owned(),
        relation,
    });
}

/// Reads which recording a video by a GoPro is from, and which chapter of it, from a name such as `GX020138.MP4`. The
/// letters are the codec, the first two digits the chapter, and the others the recording.
///
/// Older ones call the first chapter `GOPR0138.MP4`, and the next `GP010138.MP4`.
fn chapter(path: &Path) -> Option<((&str, &str), u32)> {
    let name = path.file_stem()?.to_str()?;
    if name.len() != 8 || !name.is_ascii() {
        return None;
    }
    let (letters, digits) = name.split_at(4);
    let is_number = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if !is_number(digits) {
        return None;
    }
    if letters == "GOPR" {
        return Some((("GP", digits), 1));
    }
    let (codec, chapter) = letters.split_at(2);
    if !is_number(chapter) {
        return None;
    }
    let chapter: u32 = chapter.parse().ok()?;
    match codec {
        "GX" | "GH" => Some(((codec, digits), chapter)),
        "GP" => Some(((codec, digits), chapter + 1)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;
    use crate::{database::MadeFile, hash::hash_reader};

    fn file(path: &str) -> MediaFile {
        let path = PathBuf::from(path);
        MediaFile {
            kind: MediaKind::from_path(&path).unwrap(),
            path,
            size: 1,
            modified: SystemTime::UNIX_EPOCH,
        }
    }

    fn related(path: &str, relation: Relation) -> Related {
        Related {
            path: path.into(),
            relation,
        }
    }

    #[test]
    fn reads_the_chapter_from_the_name() {
        let read = |name| {
            chapter(Path::new(name)).map(|((codec, number), chapter)| (codec, number, chapter))
        };
        assert_eq!(read("/a/GX010138.MP4"), Some(("GX", "0138", 1)));
        assert_eq!(read("/a/GH120138.MP4"), Some(("GH", "0138", 12)));
        assert_eq!(read("/a/GOPR0138.MP4"), Some(("GP", "0138", 1)));
        assert_eq!(read("/a/GP010138.MP4"), Some(("GP", "0138", 2)));
        for other in [
            "GX010138_8x.mp4",
            "GOPRO138.MP4",
            "GXAA0138.MP4",
            "GX01013é.MP4",
            "IMG_0138.MP4",
            "20261231.mp4",
        ] {
            assert_eq!(read(other), None, "{other}");
        }
    }

    #[test]
    fn chapters_are_of_one_recording_in_one_folder() {
        let files = [
            "/photos/a/GX030138.MP4",
            "/photos/a/GX010138.MP4",
            "/photos/a/GX020138.MP4",
            "/photos/a/GX010139.MP4",
            "/photos/a/GH020138.MP4",
            "/photos/b/GX020138.MP4",
        ]
        .map(file);
        let folder = tempfile::tempdir().unwrap();
        let database = Database::open(&folder.path().join("state.db")).unwrap();
        let found = find(&database, Path::new("/photos"), &files).unwrap();
        assert_eq!(found.len(), 3);
        let expected = Relatives {
            chapter: Some(2),
            others: vec![
                related("/photos/a/GX010138.MP4", Relation::Chapter(1)),
                related("/photos/a/GX030138.MP4", Relation::Chapter(3)),
            ],
        };
        assert_eq!(found[Path::new("/photos/a/GX020138.MP4")], expected);
    }

    #[test]
    fn links_a_video_and_what_was_made_from_it() {
        let folder = tempfile::tempdir().unwrap();
        let database = Database::open(&folder.path().join("state.db")).unwrap();
        let photos = Path::new("/photos");
        let [original, faster, frame, other] = [
            "/photos/a/GX010138.MP4",
            "/photos/a/GX010138_8x.mp4",
            "/photos/a/GX010138_frame7.png",
            "/photos/a/IMG_1.jpg",
        ]
        .map(file);
        let hash = |file: &MediaFile| {
            let path = file.path.to_str().unwrap();
            hash_reader(path.as_bytes()).unwrap()
        };
        for file in [&original, &other] {
            database.save_checksum(photos, file, &hash(file)).unwrap();
        }
        let still = Recipe::Frame { number: 7 };
        let video = Recipe::Video {
            speed: 8,
            telemetry: false,
        };
        for (file, recipe) in [(&frame, still), (&faster, video)] {
            let made = MadeFile {
                checksum: hash(file),
                source: hash(&original),
                recipe,
            };
            database.record_made(photos, file, &made).unwrap();
        }

        let files = [other, frame, faster, original];
        let found = find(&database, photos, &files).unwrap();
        assert_eq!(found.len(), 3);
        assert_eq!(
            found[&files[3].path].others,
            [
                related("/photos/a/GX010138_8x.mp4", Relation::Made(video)),
                related("/photos/a/GX010138_frame7.png", Relation::Made(still)),
            ]
        );
        for made in &files[1..3] {
            let original = related("/photos/a/GX010138.MP4", Relation::Original);
            assert_eq!(found[&made.path].others, [original]);
        }

        // With the original gone, nothing is left to show.
        let found = find(&database, photos, &files[..3]).unwrap();
        assert!(found.is_empty());
    }
}
