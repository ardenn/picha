//! Making videos for the library, where they are held back from uploads and linked to their originals.

use std::{
    fs, io,
    iter::once,
    path::{Path, PathBuf},
};

use jiff::{ZonedDateTime, civil::Date};
use tempfile::TempPath;
use tokio_util::sync::CancellationToken;

use super::{Colours, MakeError, NewVideo, persist, render};
use crate::{
    database::{Database, DatabaseError, FileResult, JobKind, MadeFile},
    exiftool::Exiftool,
    hash::{Checksum, hash_file},
    media::MediaKind,
    recipe::{self, Recipe},
    recorder::Recorder,
    scan::MediaFile,
    sync::run_blocking,
};

/// A video to make for the library.
#[derive(Debug, Clone)]
pub struct Order {
    pub original: MediaFile,
    /// How many times as fast it plays, at least 1.
    pub speed: u32,
    /// The colours of its telemetry, or `None` to leave that out.
    pub telemetry: Option<Colours>,
    /// Whether it takes the place of the videos that [`earlier`] finds.
    pub replaces_earlier: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Made {
    pub video: PathBuf,
    /// Earlier videos that aren't wanted any more. They are still there.
    pub replaced: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MakeEvent {
    /// The job has this ID in the history.
    Recorded(i64),
    /// This much is done, from 0 to 1.
    Progress(f64),
}

/// Makes a video, puts it beside the original or in the folder for today, and records it as a job in the history.
///
/// # Errors
///
/// Returns an error if the original can't be read, if the video can't be made, saved or recorded, or if it was
/// cancelled. No unfinished video is left behind.
pub async fn make_for_library(
    exiftool: &Exiftool,
    mut database: Database,
    import_folder: &Path,
    order: Order,
    mut on_event: impl FnMut(MakeEvent) + Send + 'static,
    cancel: CancellationToken,
) -> Result<Made, MakeError> {
    let name = order.original.path.file_name().unwrap_or_default();
    let name = name.to_string_lossy();
    let mut recorder = Recorder::start(&database, JobKind::Make, &name, import_folder, None)?;
    if let Some(job) = recorder.job() {
        on_event(MakeEvent::Recorded(job));
    }
    let on_progress = move |done| on_event(MakeEvent::Progress(done));
    let result = follow(
        exiftool,
        &mut database,
        import_folder,
        order,
        &mut recorder,
        on_progress,
        cancel,
    )
    .await;
    // The history tells these apart from errors.
    let result = match result {
        Err(MakeError::Cancelled) => Ok(None),
        result => result.map(Some),
    };
    recorder
        .end(&database, result, Option::is_none)?
        .ok_or(MakeError::Cancelled)
}

/// Does the work of [`make_for_library`]. The database is `&mut` as another thread may carry on after each `await`, and
/// `&` can't be sent to one.
async fn follow(
    exiftool: &Exiftool,
    database: &mut Database,
    import_folder: &Path,
    order: Order,
    recorder: &mut Recorder,
    on_progress: impl FnMut(f64) + Send + 'static,
    cancel: CancellationToken,
) -> Result<Made, MakeError> {
    let source = checksum(database, import_folder, &order.original).await?;
    let recipe = Recipe::Video {
        speed: order.speed.max(1),
        telemetry: order.telemetry.is_some(),
    };
    let today = ZonedDateTime::now().date();
    let video = path_for(import_folder, &order, today);
    let new = NewVideo {
        video: order.original.path.clone(),
        copy: video.clone(),
        replace: false,
        speed: order.speed,
        telemetry: order.telemetry,
    };
    if let Some(folder) = video.parent() {
        fs::create_dir_all(folder).map_err(save_error(&video))?;
    }
    let finished = render(exiftool, &new, on_progress, &cancel).await?;
    let (finished, checksum) = run_blocking(move || {
        let checksum = hash_file(&finished)?;
        Ok((finished, checksum))
    })
    .await
    .map_err(save_error(&video))?;

    // Looked up only now, as the user may have included one of them meanwhile.
    let replaced = if order.replaces_earlier {
        earlier_from(database, import_folder, &source)?
    } else {
        Vec::new()
    };
    let made = MadeFile {
        checksum,
        source,
        recipe,
    };
    let size = keep(database, import_folder, finished, &video, &made)?;
    recorder.found(&video, size);
    recorder.hashed(&video, checksum);
    recorder.ended(Some(&video), FileResult::Done);
    Ok(Made { video, replaced })
}

/// Records a finished video and moves it to `path`, in this order, so that it never looks like one to upload. Returns its
/// size in bytes.
fn keep(
    database: &Database,
    import_folder: &Path,
    finished: TempPath,
    path: &Path,
    made: &MadeFile,
) -> Result<u64, MakeError> {
    // Moving it doesn't change how it looks.
    let look = look_at(&finished).map_err(save_error(path))?;
    let file = MediaFile {
        path: path.to_owned(),
        ..look
    };
    database.record_made(import_folder, &file, made)?;
    persist(finished, path, false)?;
    Ok(file.size)
}

/// Finds the videos in the library that were made from this one, and that the user hasn't included in uploads or left
/// out by hand.
///
/// # Errors
///
/// Returns an error if the database can't be read.
pub fn earlier(
    database: &Database,
    import_folder: &Path,
    original: &MediaFile,
) -> Result<Vec<PathBuf>, DatabaseError> {
    // One whose checksum isn't known was never made anything from.
    match saved_checksum(database, import_folder, original)? {
        Some(source) => earlier_from(database, import_folder, &source),
        None => Ok(Vec::new()),
    }
}

fn earlier_from(
    database: &Database,
    import_folder: &Path,
    source: &Checksum,
) -> Result<Vec<PathBuf>, DatabaseError> {
    let mut videos = Vec::new();
    for (path, checksum) in database.untouched_videos_from(source)? {
        let path = import_folder.join(path);
        // It may be gone, or another file may have taken its name.
        if let Ok(file) = look_at(&path)
            && database.saved_checksum(import_folder, &file)? == Some(checksum)
        {
            videos.push(path);
        }
    }
    Ok(videos)
}

/// The checksum of a file in the import folder or a source, from when it was last read.
fn saved_checksum(
    database: &Database,
    import_folder: &Path,
    file: &MediaFile,
) -> Result<Option<Checksum>, DatabaseError> {
    let sources = database.sources()?.into_iter().map(|source| source.folder);
    for folder in once(import_folder.to_owned()).chain(sources) {
        if let Some(checksum) = database.saved_checksum(&folder, file)? {
            return Ok(Some(checksum));
        }
    }
    Ok(None)
}

/// The checksum of a file, which is read if that wasn't done before.
async fn checksum(
    database: &mut Database,
    import_folder: &Path,
    file: &MediaFile,
) -> Result<Checksum, MakeError> {
    if let Some(checksum) = saved_checksum(database, import_folder, file)? {
        return Ok(checksum);
    }
    let path = file.path.clone();
    let checksum = run_blocking(move || hash_file(&path))
        .await
        .map_err(|source| MakeError::Hash {
            path: file.path.clone(),
            source,
        })?;
    let sources = database.sources()?.into_iter().map(|source| source.folder);
    let folder = once(import_folder.to_owned())
        .chain(sources)
        .find(|folder| file.path.starts_with(folder));
    if let Some(folder) = folder {
        database.save_checksum(&folder, file, &checksum)?;
    }
    Ok(checksum)
}

/// Where the video goes, such as `2026-12-31/GX010138_8x_telemetry.mp4`. If there is one already, a number is added.
fn path_for(import_folder: &Path, order: &Order, today: Date) -> PathBuf {
    let original = &order.original.path;
    let folder = recipe::folder_for(import_folder, original, today);
    let mut name = original.file_stem().unwrap_or_default().to_owned();
    if order.speed > 1 {
        name.push(format!("_{}x", order.speed));
    }
    if order.telemetry.is_some() {
        name.push("_telemetry");
    }
    if order.speed <= 1 && order.telemetry.is_none() {
        name.push("_copy");
    }
    let with_number = |number: u32| {
        let mut name = name.clone();
        if number > 1 {
            name.push(format!("-{number}"));
        }
        name.push(".mp4");
        folder.join(name)
    };
    let mut paths = (1..).map(with_number);
    // The numbers don't run out before the disk is full.
    paths
        .find(|path| !path.exists())
        .unwrap_or_else(|| with_number(1))
}

fn look_at(path: &Path) -> io::Result<MediaFile> {
    let metadata = fs::metadata(path)?;
    Ok(MediaFile {
        path: path.to_owned(),
        kind: MediaKind::Video,
        size: metadata.len(),
        modified: metadata.modified()?,
    })
}

fn save_error(path: &Path) -> impl FnOnce(io::Error) -> MakeError {
    let path = path.to_owned();
    |source| MakeError::Save { path, source }
}

#[cfg(test)]
mod tests {
    use std::slice;

    use tempfile::TempDir;

    use super::*;
    use crate::{ServerId, database::Withheld};

    struct Setup {
        root: TempDir,
        database: Database,
        original: MediaFile,
    }

    impl Setup {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let folder = root.path().join("photos/trip");
            fs::create_dir_all(&folder).unwrap();
            let path = folder.join("GX010138.MP4");
            fs::write(&path, "original").unwrap();
            Self {
                database: Database::open(&root.path().join("state.db")).unwrap(),
                original: look_at(&path).unwrap(),
                root,
            }
        }

        fn photos(&self) -> PathBuf {
            self.root.path().join("photos")
        }

        fn order(&self, speed: u32, telemetry: bool) -> Order {
            Order {
                original: self.original.clone(),
                speed,
                telemetry: telemetry.then(Colours::default),
                replaces_earlier: true,
            }
        }

        /// Pretends to make a video, and returns its path and checksum.
        fn make(&self, speed: u32) -> (PathBuf, Checksum) {
            let photos = self.photos();
            let source = hash_file(&self.original.path).unwrap();
            self.database
                .save_checksum(&photos, &self.original, &source)
                .unwrap();
            let path = path_for(&photos, &self.order(speed, false), Date::MIN);
            let finished = super::super::temporary(&path).unwrap();
            fs::write(&finished, format!("{speed}x")).unwrap();
            let checksum = hash_file(&finished).unwrap();
            let made = MadeFile {
                checksum,
                source,
                recipe: Recipe::Video {
                    speed,
                    telemetry: false,
                },
            };
            keep(&self.database, &photos, finished, &path, &made).unwrap();
            (path, checksum)
        }

        fn earlier(&self) -> Vec<PathBuf> {
            let mut videos = earlier(&self.database, &self.photos(), &self.original).unwrap();
            videos.sort();
            videos
        }
    }

    #[test]
    fn names_say_how_a_video_was_made() {
        let setup = Setup::new();
        let photos = setup.photos();
        let today = jiff::civil::date(2026, 12, 31);
        let path = |order: &Order| path_for(&photos, order, today);
        let trip = photos.join("trip");
        let both = setup.order(8, true);
        assert_eq!(path(&both), trip.join("GX010138_8x_telemetry.mp4"));
        let telemetry = setup.order(1, true);
        assert_eq!(path(&telemetry), trip.join("GX010138_telemetry.mp4"));

        let mut faster = setup.order(15, false);
        fs::write(trip.join("GX010138_15x.mp4"), "").unwrap();
        assert_eq!(path(&faster), trip.join("GX010138_15x-2.mp4"));
        faster.original.path = "/card/DCIM/GX010138.MP4".into();
        assert_eq!(path(&faster), photos.join("2026-12-31/GX010138_15x.mp4"));
    }

    #[test]
    fn a_new_video_is_held_back() {
        let setup = Setup::new();
        let (path, checksum) = setup.make(8);
        let file = look_at(&path).unwrap();
        let photos = setup.photos();
        let saved = setup.database.saved_checksum(&photos, &file).unwrap();
        assert_eq!(saved, Some(checksum));
        let server: ServerId = "home".parse().unwrap();
        let withheld = setup.database.withheld(&server, &photos, &file, &checksum);
        assert_eq!(withheld.unwrap(), Some(Withheld::Made));
    }

    #[test]
    fn only_videos_that_the_user_has_not_decided_on_are_replaced() {
        let setup = Setup::new();
        assert_eq!(setup.earlier(), [] as [PathBuf; 0]);
        let made = [2, 3, 4, 5, 6, 7].map(|speed| setup.make(speed));
        assert_eq!(setup.earlier().len(), 6);

        let [untouched, included, left_out, uploaded, deleted, reused] = &made;
        let database = &setup.database;
        database.include(&included.1).unwrap();
        database.leave_out(&left_out.1).unwrap();
        let server = "home".parse().unwrap();
        let now = jiff::Timestamp::UNIX_EPOCH;
        database
            .record_upload(&server, &uploaded.1, "1", now)
            .unwrap();
        fs::remove_file(&deleted.0).unwrap();
        // Something else has its name now.
        fs::write(&reused.0, "another video").unwrap();
        assert_eq!(setup.earlier(), slice::from_ref(&untouched.0));
    }

    #[tokio::test]
    async fn a_failed_attempt_is_in_the_history_and_leaves_nothing_behind() {
        let setup = Setup::new();
        let (exiftool, task) = Exiftool::new();
        tokio::spawn(task);
        let path = setup.root.path().join("state.db");
        let photos = setup.photos();
        // The original isn't a video.
        make_for_library(
            &exiftool,
            Database::open(&path).unwrap(),
            &photos,
            setup.order(8, false),
            |_| (),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        let job = setup
            .database
            .jobs(Some(JobKind::Make), 1)
            .unwrap()
            .remove(0);
        assert_eq!(job.name, "GX010138.MP4");
        assert_eq!(job.outcome, Some(crate::database::JobOutcome::Failed));
        assert!(job.error.is_some());
        assert_eq!(fs::read_dir(photos.join("trip")).unwrap().count(), 1);
    }

    #[tokio::test]
    #[ignore = "needs an encoder, and the path of a GoPro video with GPS in `PICHA_TEST_VIDEO`"]
    async fn replaces_a_real_video_with_one_at_another_speed() {
        let mut setup = Setup::new();
        let video = PathBuf::from(std::env::var_os("PICHA_TEST_VIDEO").unwrap());
        fs::copy(video, &setup.original.path).unwrap();
        setup.original = look_at(&setup.original.path).unwrap();
        let (exiftool, task) = Exiftool::new();
        tokio::spawn(task);
        let mut made = Vec::new();
        for (speed, has_telemetry) in [(15, false), (30, true)] {
            let database = Database::open(&setup.root.path().join("state.db")).unwrap();
            let (photos, order) = (setup.photos(), setup.order(speed, has_telemetry));
            let cancel = CancellationToken::new();
            let result = make_for_library(&exiftool, database, &photos, order, |_| (), cancel);
            made.push(result.await.unwrap());
        }
        assert_eq!(made[0].replaced, [] as [PathBuf; 0]);
        assert_eq!(made[1].replaced, [made[0].video.clone()]);
        let jobs = setup.database.jobs(Some(JobKind::Make), 5).unwrap();
        assert_eq!(jobs.iter().map(|job| job.done).collect::<Vec<_>>(), [1, 1]);
        assert!(jobs[0].bytes > 0);
    }
}
