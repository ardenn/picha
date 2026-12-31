use std::{collections::HashMap, fs, os::unix::fs::MetadataExt, process::Command};

use image::RgbImage;
use jiff::{SignedDuration, ZonedDateTime, civil::date, tz::Offset};
use tempfile::TempDir;
use tokio::sync::mpsc;

use super::*;
use crate::{
    database::{EditBatch, EditState, JobOutcome, MadeFile, Source, Withheld},
    hash::hash_file,
    import, library,
    metadata::{self, Position},
    recipe::Recipe,
    source,
};

const FORWARD: Change = Change::ShiftTime(SignedDuration::from_secs(37));

struct Fixture {
    root: TempDir,
    exiftool: Exiftool,
}

impl Fixture {
    /// Imports these photos from a folder on the same disk, so that they are linked.
    fn new(names: &[&str]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let (exiftool, task) = Exiftool::new();
        tokio::spawn(task);
        let fixture = Self { root, exiftool };
        fs::create_dir(fixture.path("source")).unwrap();
        for (index, name) in names.iter().enumerate() {
            let photo = fixture.path("source").join(name);
            // Of different sizes, as an import skips photos that are the same.
            RgbImage::new(u32::try_from(index).unwrap() + 1, 4)
                .save(&photo)
                .unwrap();
            let written = Command::new("exiftool")
                .args(["-q", "-overwrite_original", "-Artist=Me"])
                .arg("-DateTimeOriginal=2026:10:11 09:42:17")
                .arg(&photo)
                .status()
                .unwrap();
            assert!(written.success());
        }
        let source = Source::from_folder(fixture.path("source"));
        fixture.database().add_source(&source).unwrap();
        import::import(
            &fixture.database(),
            &source.folder,
            &fixture.path("imported"),
            &ZonedDateTime::now(),
            &CancellationToken::new(),
            |_| {},
        )
        .unwrap();
        fixture
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn database(&self) -> Database {
        Database::open(&self.path("state.db")).unwrap()
    }

    /// The imported files, by name.
    fn files(&self) -> Vec<MediaFile> {
        let mut files = library::list(&self.path("imported"));
        files.sort_by(|a, b| a.path.cmp(&b.path));
        files
    }

    async fn plan(&self, change: Change) -> Vec<PlannedEdit> {
        let files = read(&self.exiftool, &self.files()).await.unwrap();
        files.iter().map(|file| file.plan(change)).collect()
    }

    async fn apply(&self, edits: Vec<PlannedEdit>) -> (Summary, Vec<EditEvent>) {
        let (sender, mut receiver) = mpsc::channel(100);
        let (import_folder, cancel) = (self.path("imported"), CancellationToken::new());
        let summary = can_be_spawned(apply(
            &self.exiftool,
            self.database(),
            &import_folder,
            "Shift Time",
            edits,
            &cancel,
            sender,
        ))
        .await
        .unwrap();
        let mut events = Vec::new();
        while let Some(event) = receiver.recv().await {
            if !matches!(event, EditEvent::Working(_) | EditEvent::Recorded { .. }) {
                events.push(event);
            }
        }
        (without_batch(summary), events)
    }

    async fn undo(&self, batch: &EditBatch) -> Result<Summary, EditError> {
        let summary = undo(
            &self.exiftool,
            self.database(),
            &self.path("imported"),
            batch.id,
            &CancellationToken::new(),
            mpsc::channel(100).0,
        )
        .await?;
        Ok(without_batch(summary))
    }

    fn history(&self) -> Vec<EditBatch> {
        self.database().edit_history().unwrap()
    }

    async fn taken(&self, file: &Path) -> String {
        let tags = read_tags(&self.exiftool, &["-DateTimeOriginal"], &[file]).await;
        tags.unwrap()[file.to_str().unwrap()]["ExifIFD:DateTimeOriginal"].clone()
    }

    /// Everything `exiftool` can tell about a file, apart from its name and other details of the disk.
    fn all_tags(file: &Path) -> String {
        let output = Command::new("exiftool")
            .args(["-a", "-G1", "-s", "-n", "--System:all"])
            .arg(file)
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    }
}

/// Only compiles for work that can move between threads, as the window needs.
fn can_be_spawned<T>(work: impl Future<Output = T> + Send) -> impl Future<Output = T> {
    work
}

/// Makes it easier to compare.
fn without_batch(summary: Summary) -> Summary {
    Summary {
        batch: None,
        ..summary
    }
}

fn changed(count: usize) -> Summary {
    Summary {
        changed: count,
        ..Summary::default()
    }
}

#[tokio::test]
async fn changes_a_photo_and_its_original_and_undoes_it() {
    let fixture = Fixture::new(&["100% a.jpg", "b.jpg"]);
    let before = fixture.files();
    let tags_before = Fixture::all_tags(&before[0].path);
    let planned = fixture.plan(FORWARD).await;
    assert_eq!(
        planned[0].before.time,
        Some(date(2026, 10, 11).at(9, 42, 17, 0))
    );
    assert_eq!(
        planned[0].after.time,
        Some(date(2026, 10, 11).at(9, 42, 54, 0))
    );

    let (summary, events) = fixture.apply(planned).await;
    assert_eq!(summary, changed(2), "{events:?}");
    let is_linked = |event: &EditEvent| matches!(event, EditEvent::Written { original, .. } if *original == Original::Changed);
    assert_eq!(events.iter().filter(|event| is_linked(event)).count(), 2);

    let after = fixture.files();
    assert_eq!(fixture.taken(&after[0].path).await, "2026:10:11 09:42:54");
    assert_eq!(
        after[0].modified,
        before[0].modified + Duration::from_secs(37)
    );
    let original = fs::metadata(fixture.path("source/100% a.jpg")).unwrap();
    assert_eq!(original.ino(), fs::metadata(&after[0].path).unwrap().ino());
    // Nothing is new, and nothing is left behind.
    let source = source::list(&fixture.database(), &fixture.path("source")).unwrap();
    assert!(source.iter().all(|file| file.is_imported));
    let folder = after[0].path.parent().unwrap();
    assert_eq!(fs::read_dir(folder).unwrap().count(), 2);
    assert_eq!(fs::read_dir(fixture.path("source")).unwrap().count(), 2);

    let history = fixture.history();
    assert_eq!(history.len(), 1);
    assert_eq!(
        (history[0].files, history[0].state),
        (2, EditState::InPlace)
    );

    assert_eq!(fixture.undo(&history[0]).await.unwrap(), changed(2));
    assert_eq!(Fixture::all_tags(&after[0].path), tags_before);
    assert_eq!(fixture.files()[0].modified, before[0].modified);
    let states: Vec<_> = fixture.history().iter().map(|batch| batch.state).collect();
    assert_eq!(states, [EditState::InPlace, EditState::Undone]);

    // An undo can be undone.
    let undo = &fixture.history()[0];
    assert_eq!(undo.description, "Undo Shift Time");
    assert_eq!(fixture.undo(undo).await.unwrap(), changed(2));
    assert_eq!(fixture.taken(&after[0].path).await, "2026:10:11 09:42:54");
    assert_eq!(fixture.history()[0].description, "Redo Shift Time");

    let database = fixture.database();
    let jobs = database.jobs(None, 3).unwrap();
    let names: Vec<_> = jobs.iter().map(|job| job.name.as_str()).collect();
    assert_eq!(names, ["Redo Shift Time", "Undo Shift Time", "Shift Time"]);
    let batches: Vec<_> = fixture
        .history()
        .iter()
        .map(|batch| Some(batch.id))
        .collect();
    let linked: Vec<_> = jobs.iter().map(|job| job.edit_batch).collect();
    assert_eq!(linked, batches);
    assert_eq!((jobs[0].done, jobs[0].failed), (2, 0));
    let files = database.job_files(jobs[0].id).unwrap();
    assert_eq!(files[0].checksum, hash_file(&after[0].path).ok());
}

#[tokio::test]
async fn setting_the_time_zone_is_noticed_as_a_change() {
    let fixture = Fixture::new(&["a.jpg"]);
    let before = &fixture.files()[0];
    let folder = fixture.path("imported");
    fixture
        .database()
        .save_location(&folder, before, true)
        .unwrap();
    let offset = Offset::from_seconds(3 * 3600).unwrap();
    let planned = fixture.plan(Change::SetTimeZone(offset)).await;
    assert_eq!(planned[0].after.offset, Some(offset));

    assert_eq!(fixture.apply(planned).await.0, changed(1));
    let after = &fixture.files()[0];
    assert_eq!(after.modified, before.modified + Duration::from_millis(1));
    let saved = fixture
        .database()
        .saved_checksum(&fixture.path("imported"), after)
        .unwrap();
    assert_eq!(saved, Some(hash_file(&after.path).unwrap()));
    assert!(fixture.database().is_imported(&saved.unwrap()).unwrap());
    let has_location = fixture.database().saved_location(&folder, after).unwrap();
    assert_eq!(has_location, Some(true));
}

#[tokio::test]
async fn adds_a_location_and_removes_it_again() {
    let fixture = Fixture::new(&["a.jpg"]);
    let folder = fixture.path("imported");
    let is_corrected = async || {
        let files = read(&fixture.exiftool, &fixture.files()).await.unwrap();
        files[0]
            .is_time_corrected(&fixture.database(), &folder)
            .unwrap()
    };
    let before = Fixture::all_tags(&fixture.files()[0].path);
    // Fractions that can't be stored exactly.
    let location = Location {
        position: Position {
            latitude: -1.292_112_345,
            longitude: 36.821_978_912,
        },
        elevation: Some(1912.345),
    };
    let planned = fixture
        .plan(Change::SetLocation {
            location,
            shift: SignedDuration::from_secs(37),
            zone: None,
        })
        .await;
    assert_eq!(planned[0].location_before, None);
    assert!(!is_corrected().await);

    let (summary, events) = fixture.apply(planned).await;
    assert_eq!(summary, changed(1), "{events:?}");
    let file = fixture.files().remove(0);
    let written = metadata::read(&fixture.exiftool, &file.path).await.unwrap();
    let position = written.position.unwrap();
    assert!((position.latitude - location.position.latitude).abs() < 1e-6);
    assert!((position.longitude - location.position.longitude).abs() < 1e-6);
    assert_eq!(fixture.taken(&file.path).await, "2026:10:11 09:42:54");
    assert!(is_corrected().await);
    // It has to be read again.
    let saved = fixture.database().saved_location(&folder, &file).unwrap();
    assert_eq!(saved, None);

    let batch = &fixture.history()[0];
    assert_eq!(fixture.undo(batch).await.unwrap(), changed(1));
    assert_eq!(Fixture::all_tags(&file.path), before);
    assert!(!is_corrected().await);
    // And back, which compares the values with what they were stored as.
    let undo = &fixture.history()[0];
    assert_eq!(fixture.undo(undo).await.unwrap(), changed(1));
}

#[tokio::test]
async fn leaves_the_original_alone_if_it_is_another_file() {
    let fixture = Fixture::new(&["a.jpg", "b.jpg"]);
    // Replaced by something else, and moved away.
    let [replaced, moved] = ["a.jpg", "b.jpg"].map(|name| fixture.path("source").join(name));
    fs::rename(&moved, fixture.path("elsewhere.jpg")).unwrap();
    fs::remove_file(&replaced).unwrap();
    fs::write(&replaced, "something else").unwrap();

    let planned = fixture.plan(FORWARD).await;
    let (_, events) = fixture.apply(planned).await;
    let originals: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            EditEvent::Written { original, .. } => Some(original),
            _ => None,
        })
        .collect();
    // Only the second still exists under another name.
    assert_eq!(originals, [&Original::Separate, &Original::Missed]);
    assert_eq!(fs::read(&replaced).unwrap(), b"something else");
}

#[tokio::test]
async fn leaves_a_file_alone_that_changed_after_the_review() {
    let fixture = Fixture::new(&["a.jpg", "b.jpg"]);
    let planned = fixture.plan(FORWARD).await;
    let changed_file = &fixture.files()[0].path;
    fs::write(changed_file, "edited").unwrap();

    let (summary, events) = fixture.apply(planned).await;
    assert_eq!((summary.changed, summary.failed), (1, 1));
    let is_refusal = |event: &EditEvent| matches!(event, EditEvent::Failed { error: FileError::Changed(path) } if path == changed_file);
    assert!(events.iter().any(is_refusal), "{events:?}");
    assert_eq!(fs::read(changed_file).unwrap(), b"edited");
}

#[tokio::test]
async fn refuses_files_that_are_uploaded() {
    let fixture = Fixture::new(&["a.jpg", "b.jpg"]);
    let planned = fixture.plan(FORWARD).await;
    fixture.apply(planned).await;
    let file = &fixture.files()[0].path;
    let checksum = hash_file(file).unwrap();
    let server = "work".parse().unwrap();
    fixture
        .database()
        .record_upload(&server, &checksum, "1", Timestamp::now())
        .unwrap();

    let batch = &fixture.history()[0];
    assert_eq!(batch.state, EditState::Uploaded);
    let error = fixture.undo(batch).await.unwrap_err();
    assert!(matches!(error, EditError::Uploaded), "{error}");

    let planned = fixture.plan(FORWARD).await;
    let (summary, _) = fixture.apply(planned).await;
    assert_eq!((summary.changed, summary.failed), (1, 1));
    assert_eq!(hash_file(file).unwrap(), checksum);
}

#[tokio::test]
async fn a_changed_file_stays_deleted_from_the_server() {
    let fixture = Fixture::new(&["a.jpg"]);
    let old = hash_file(&fixture.files()[0].path).unwrap();
    let server = "work".parse().unwrap();
    let (database, now) = (fixture.database(), Timestamp::now());
    database.record_upload(&server, &old, "1", now).unwrap();
    database
        .record_existing(&server, &[old], &HashMap::new(), now)
        .unwrap();

    let planned = fixture.plan(FORWARD).await;
    let (summary, _) = fixture.apply(planned).await;
    assert_eq!(summary.changed, 1);

    let file = &fixture.files()[0];
    let new = hash_file(&file.path).unwrap();
    assert_ne!(new, old);
    let folder = file.path.parent().unwrap();
    let withheld = database.withheld(&server, folder, file, &new).unwrap();
    assert_eq!(withheld, Some(Withheld::Deleted));
}

#[tokio::test]
async fn a_changed_file_stays_passed_over() {
    let fixture = Fixture::new(&["a.jpg", "b.jpg"]);
    let database = fixture.database();
    let before = fixture.files();
    let [a, b] = [0, 1].map(|index| hash_file(&before[index].path).unwrap());
    database.record_passed_over(&a).unwrap();
    database.leave_out(&b).unwrap();

    let planned = fixture.plan(FORWARD).await;
    let (summary, _) = fixture.apply(planned).await;
    assert_eq!(summary.changed, 2);

    let server = "work".parse().unwrap();
    let withheld = |index: usize| {
        let file = &fixture.files()[index];
        let new = hash_file(&file.path).unwrap();
        assert!(new != a && new != b);
        let folder = file.path.parent().unwrap();
        database.withheld(&server, folder, file, &new).unwrap()
    };
    assert_eq!(withheld(0), Some(Withheld::PassedOver));
    assert_eq!(withheld(1), Some(Withheld::ByUser));
}

#[tokio::test]
async fn a_changed_file_stays_linked_to_what_was_made_from_it() {
    let fixture = Fixture::new(&["a.jpg", "b.jpg"]);
    let database = fixture.database();
    let before = fixture.files();
    let hashes = || [0, 1].map(|index| hash_file(&fixture.files()[index].path).unwrap());
    let [source, checksum] = hashes();
    let recipe = Recipe::Frame { number: 7 };
    let made = MadeFile {
        checksum,
        source,
        recipe,
    };
    let folder = before[1].path.parent().unwrap();
    database.record_made(folder, &before[1], &made).unwrap();

    let planned = fixture.plan(FORWARD).await;
    fixture.apply(planned).await;

    let [source, checksum] = hashes();
    assert!(source != made.source && checksum != made.checksum);
    let changed = MadeFile {
        checksum,
        source,
        recipe,
    };
    assert!(database.made_files().unwrap().contains(&changed));
    let withheld = database.withheld(
        &"work".parse().unwrap(),
        folder,
        &fixture.files()[1],
        &checksum,
    );
    assert_eq!(withheld.unwrap(), Some(Withheld::Made));
}

#[tokio::test]
async fn an_earlier_change_is_undone_only_after_the_later_one() {
    let fixture = Fixture::new(&["a.jpg"]);
    for _ in 0..2 {
        let planned = fixture.plan(FORWARD).await;
        fixture.apply(planned).await;
    }
    let history = fixture.history();
    let summary = fixture.undo(&history[1]).await.unwrap();
    assert_eq!((summary.changed, summary.failed), (0, 1));

    fixture.undo(&history[0]).await.unwrap();
    // The attempt that failed doesn't count.
    assert_eq!(fixture.history().len(), 3);
    let file = &fixture.files()[0].path;
    assert_eq!(fixture.taken(file).await, "2026:10:11 09:42:54");
}

#[tokio::test]
async fn a_value_that_is_not_written_leaves_the_file_as_it_was() {
    let fixture = Fixture::new(&["a.jpg"]);
    let file = &fixture.files()[0].path;
    let checksum = hash_file(file).unwrap();
    let mut planned = fixture.plan(FORWARD).await;
    // It exists, but `exiftool` can't write it.
    "GoPro:CreationDate".clone_into(&mut planned[0].tags[0].tag);

    let (summary, events) = fixture.apply(planned).await;
    assert_eq!(summary.failed, 1, "{events:?}");
    assert_eq!(hash_file(file).unwrap(), checksum);
    assert!(fixture.history().is_empty());
    assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1);
}

#[tokio::test]
async fn a_photo_without_a_time_has_nothing_to_change() {
    let fixture = Fixture::new(&["a.jpg"]);
    let plain = fixture.path("imported/plain.jpg");
    RgbImage::new(6, 4).save(plain).unwrap();
    fs::write(fixture.path("imported/damaged.jpg"), "not a photo").unwrap();

    let planned = fixture.plan(FORWARD).await;
    assert_eq!(
        planned.iter().filter(|edit| edit.tags.is_empty()).count(),
        2
    );
    assert_eq!(fixture.apply(planned).await.0, changed(1));
}

#[tokio::test]
async fn cancelling_stops_before_the_next_file() {
    let fixture = Fixture::new(&["a.jpg"]);
    let planned = fixture.plan(FORWARD).await;
    let cancel = CancellationToken::new();
    cancel.cancel();
    let summary = apply(
        &fixture.exiftool,
        fixture.database(),
        &fixture.path("imported"),
        "Shift Time",
        planned,
        &cancel,
        mpsc::channel(100).0,
    )
    .await
    .unwrap();
    assert!(summary.is_cancelled);
    assert_eq!(summary.changed, 0);
    let job = fixture.database().jobs(None, 1).unwrap().remove(0);
    assert_eq!(job.outcome, Some(JobOutcome::Cancelled));
    assert_eq!((job.done, job.not_reached), (0, 1));
}

#[tokio::test]
async fn both_places_with_a_location_change_and_come_back() {
    let fixture = Fixture::new(&["a.jpg"]);
    let path = fixture.files()[0].path.clone();
    let written = Command::new("exiftool")
        .args(["-q", "-overwrite_original", "-n"])
        .args(["-GPS:GPSLatitude=51.5073981", "-GPS:GPSLatitudeRef=N"])
        .args(["-GPS:GPSLongitude=0.1278303", "-GPS:GPSLongitudeRef=E"])
        .args(["-XMP-exif:GPSLatitude=51.5073981078333"])
        .args(["-XMP-exif:GPSLongitude=0.127830330166667"])
        .args(["-XMP-exif:GPSAltitude=60.2", "-XMP-exif:GPSAltitudeRef=0"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(written.success());
    let before = Fixture::all_tags(&path);
    let change = Change::SetLocation {
        location: Location {
            position: Position {
                latitude: -1.292_112_345,
                longitude: -36.821_978_912,
            },
            elevation: None,
        },
        shift: SignedDuration::ZERO,
        zone: None,
    };
    let (summary, events) = fixture.apply(fixture.plan(change).await).await;
    assert_eq!(summary, changed(1), "{events:?}");
    let read = |group: &str| {
        let output = Command::new("exiftool")
            .args(["-n", "-T"])
            .arg(format!("-{group}:GPSLatitude"))
            .arg(format!("-{group}:GPSLongitude"))
            .arg(format!("-{group}:GPSAltitude"))
            .arg(&path)
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap()
    };
    let xmp = read("XMP-exif");
    assert!(
        xmp.starts_with("-1.29211") && xmp.contains("\t-36.82197"),
        "{xmp}"
    );
    assert!(xmp.trim_end().ends_with('-'), "{xmp}");
    assert!(read("GPS").starts_with("1.29211"));

    let batch = &fixture.history()[0];
    assert_eq!(fixture.undo(batch).await.unwrap(), changed(1));
    assert_eq!(Fixture::all_tags(&path), before);
}
