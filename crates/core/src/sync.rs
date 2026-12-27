//! Uploading everything new in a folder.

use std::{
    io, panic,
    path::{Path, PathBuf},
};

use tokio::{fs, sync::mpsc::Sender, task};
use tokio_util::sync::CancellationToken;

use crate::{
    hash::{Checksum, hash_file},
    immich::{Client, ImmichError, UploadStatus},
    media::MediaKind,
    scan::{MediaFile, ScanError, scan},
};

/// Something that happened during a sync, for showing progress.
#[derive(Debug)]
pub enum SyncEvent {
    /// The scan finished, having found this many files to consider.
    Found {
        files: usize,
    },
    /// A file is about to be read to work out its checksum.
    Hashing {
        path: PathBuf,
    },
    Uploading {
        path: PathBuf,
    },
    Uploaded {
        path: PathBuf,
    },
    Skipped {
        path: PathBuf,
        reason: SkipReason,
    },
    /// One file failed. The sync carries on with the rest.
    Failed {
        error: FileError,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    AlreadyInImmich,
    /// Immich doesn't accept sidecars as files of their own.
    Sidecar,
}

/// Why one file could not be synced.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    #[error(transparent)]
    Scan(#[from] ScanError),
    #[error("could not read {}", path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("{} changed during the sync", path.display())]
    Changed { path: PathBuf },
    #[error("could not upload {}", path.display())]
    Upload { path: PathBuf, source: ImmichError },
}

/// Why the whole sync stopped.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("could not open the folder {}", path.display())]
    Folder { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Server(#[from] ImmichError),
}

/// How many files ended each way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub uploaded: usize,
    pub skipped: usize,
    pub failed: usize,
    /// Whether it was cancelled before every file was dealt with.
    pub is_cancelled: bool,
}

/// Uploads the files in `folder` that Immich doesn't have yet, one at a time.
///
/// Cancelling stops it straight away, even during an upload. That file is left for the next sync, which skips it if the
/// server got all of it after all.
///
/// Takes ownership of `events` so that the channel closes when the sync ends, which tells the receiver to stop waiting.
///
/// # Errors
///
/// Returns an error if `folder` isn't there, or if the server can't be asked which files it has. Problems with single
/// files are sent as events.
pub async fn sync(
    client: &Client,
    folder: &Path,
    cancel: &CancellationToken,
    events: Sender<SyncEvent>,
) -> Result<Summary, SyncError> {
    // The scan would report this as one file that failed.
    if let Err(source) = fs::metadata(folder).await {
        let path = folder.to_owned();
        return Err(SyncError::Folder { path, source });
    }
    let mut progress = Progress {
        events,
        cancel,
        summary: Summary::default(),
    };

    let files = find_files(folder, &mut progress).await;
    let hashed = hash_files(files, &mut progress).await;
    if progress.should_stop() {
        return Ok(progress.summary);
    }

    let checksums: Vec<Checksum> = hashed.iter().map(|(_, checksum)| *checksum).collect();
    let existing = client.find_existing(&checksums).await?;

    for (file, checksum) in hashed {
        if progress.should_stop() {
            break;
        }
        let path = file.path.clone();
        if existing.contains_key(&checksum) {
            let reason = SkipReason::AlreadyInImmich;
            progress.report(SyncEvent::Skipped { path, reason }).await;
            continue;
        }
        progress
            .report(SyncEvent::Uploading { path: path.clone() })
            .await;
        let result = tokio::select! {
            // Checked first, as an upload that has just finished should still be counted.
            biased;
            result = upload(client, &file, checksum) => result,
            () = cancel.cancelled() => {
                progress.summary.is_cancelled = true;
                break;
            }
        };
        let event = match result {
            Ok(UploadStatus::Created) => SyncEvent::Uploaded { path },
            // Happens when the folder holds two copies of the same new file.
            Ok(UploadStatus::Duplicate) => SyncEvent::Skipped {
                path,
                reason: SkipReason::AlreadyInImmich,
            },
            Err(error) => SyncEvent::Failed { error },
        };
        progress.report(event).await;
    }
    Ok(progress.summary)
}

/// Sends events and keeps count of the outcomes.
struct Progress<'a> {
    events: Sender<SyncEvent>,
    cancel: &'a CancellationToken,
    summary: Summary,
}

impl Progress<'_> {
    async fn report(&mut self, event: SyncEvent) {
        match event {
            SyncEvent::Uploaded { .. } => self.summary.uploaded += 1,
            SyncEvent::Skipped { .. } => self.summary.skipped += 1,
            SyncEvent::Failed { .. } => self.summary.failed += 1,
            SyncEvent::Found { .. } | SyncEvent::Hashing { .. } | SyncEvent::Uploading { .. } => {}
        }
        // Fails only if nobody is listening any more, which is no reason to stop uploading.
        let _ = self.events.send(event).await;
    }

    /// Whether to stop now. This is also what marks the summary as cancelled.
    fn should_stop(&mut self) -> bool {
        self.summary.is_cancelled = self.cancel.is_cancelled();
        self.summary.is_cancelled
    }
}

/// Scans `folder` for files that can be uploaded.
async fn find_files(folder: &Path, progress: &mut Progress<'_>) -> Vec<MediaFile> {
    let folder = folder.to_owned();
    let results: Vec<_> = run_blocking(move || scan(&folder).collect()).await;

    let mut files = Vec::new();
    for result in results {
        match result {
            Ok(file) if file.kind == MediaKind::Sidecar => {
                let event = SyncEvent::Skipped {
                    path: file.path,
                    reason: SkipReason::Sidecar,
                };
                progress.report(event).await;
            }
            Ok(file) => files.push(file),
            Err(error) => {
                let error = error.into();
                progress.report(SyncEvent::Failed { error }).await;
            }
        }
    }
    let found = files.len();
    progress.report(SyncEvent::Found { files: found }).await;
    files
}

/// Pairs each file with its checksum, leaving out any that can't be read.
/// If this is cancelled, the rest are left out.
async fn hash_files(
    files: Vec<MediaFile>,
    progress: &mut Progress<'_>,
) -> Vec<(MediaFile, Checksum)> {
    let mut hashed = Vec::new();
    for file in files {
        if progress.should_stop() {
            break;
        }
        let path = file.path.clone();
        progress
            .report(SyncEvent::Hashing { path: path.clone() })
            .await;
        let (path, result) = run_blocking(move || {
            let result = hash_file(&path);
            (path, result)
        })
        .await;
        match result {
            Ok(checksum) => hashed.push((file, checksum)),
            Err(source) => {
                let error = FileError::Read { path, source };
                progress.report(SyncEvent::Failed { error }).await;
            }
        }
    }
    hashed
}

/// Uploads a file, unless it has changed since it was scanned and so no longer matches its checksum.
async fn upload(
    client: &Client,
    file: &MediaFile,
    checksum: Checksum,
) -> Result<UploadStatus, FileError> {
    let path = &file.path;
    let read_error = |source| FileError::Read {
        path: path.clone(),
        source,
    };
    let metadata = fs::metadata(path).await.map_err(read_error)?;
    let modified = metadata.modified().map_err(read_error)?;
    if metadata.len() != file.size || modified != file.modified {
        return Err(FileError::Changed { path: path.clone() });
    }

    match client.upload(file, checksum).await {
        Ok(upload) => Ok(upload.status),
        Err(source) => Err(FileError::Upload {
            path: path.clone(),
            source,
        }),
    }
}

/// Runs slow disk or CPU work on a thread set aside for it, so that it doesn't hold up async tasks.
async fn run_blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match task::spawn_blocking(work).await {
        Ok(result) => result,
        // The work panicked, so carry the panic on here rather than hiding it.
        Err(error) => panic::resume_unwind(error.into_panic()),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use tempfile::TempDir;
    use tokio::sync::mpsc;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_string_contains, method, path},
    };

    use super::*;

    fn folder_with(files: &[(&str, &str)]) -> TempDir {
        let folder = tempfile::tempdir().unwrap();
        for (name, contents) in files {
            std::fs::write(folder.path().join(name), contents).unwrap();
        }
        folder
    }

    fn client(server: &str) -> Client {
        Client::new(&server.parse().unwrap(), "key").unwrap()
    }

    /// Starts a fake server that already has the files at `existing`.
    async fn server_with(existing: &[PathBuf]) -> MockServer {
        let results: Vec<_> = existing
            .iter()
            .map(|path| json!({ "id": hash_file(path).unwrap().to_string(), "assetId": "old" }))
            .collect();
        let server = MockServer::start().await;
        Mock::given(path("/api/assets/bulk-upload-check"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "results": results })))
            .mount(&server)
            .await;
        server
    }

    /// Makes the fake server answer uploads whose request contains `text`.
    async fn answer_upload(server: &MockServer, text: &str, response: ResponseTemplate) {
        Mock::given(method("POST"))
            .and(path("/api/assets"))
            .and(body_string_contains(text))
            .respond_with(response)
            .mount(server)
            .await;
    }

    fn uploaded_as(status: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({ "id": "a1", "status": status }))
    }

    /// Runs a sync and describes each event in a few words.
    async fn run(server: &MockServer, folder: &TempDir) -> (Summary, Vec<String>) {
        let (sender, mut receiver) = mpsc::channel(100);
        let summary = sync(
            &client(&server.uri()),
            folder.path(),
            &CancellationToken::new(),
            sender,
        )
        .await
        .unwrap();
        let mut events = Vec::new();
        while let Some(event) = receiver.recv().await {
            events.push(describe(&event));
        }
        (summary, events)
    }

    fn describe(event: &SyncEvent) -> String {
        let name = |path: &Path| path.file_name().unwrap().display().to_string();
        match event {
            SyncEvent::Found { files } => format!("found {files}"),
            SyncEvent::Hashing { path } => format!("hashing {}", name(path)),
            SyncEvent::Uploading { path } => format!("uploading {}", name(path)),
            SyncEvent::Uploaded { path } => format!("uploaded {}", name(path)),
            SyncEvent::Skipped { path, reason } => format!("skipped {}: {reason:?}", name(path)),
            SyncEvent::Failed {
                error: FileError::Upload { path, .. },
            } => format!("failed {}", name(path)),
            SyncEvent::Failed { error } => format!("failed: {error}"),
        }
    }

    #[tokio::test]
    async fn uploads_only_what_is_new() {
        let folder = folder_with(&[("new.jpg", "new"), ("old.jpg", "old"), ("old.xmp", "")]);
        let server = server_with(&[folder.path().join("old.jpg")]).await;
        answer_upload(&server, "new.jpg", uploaded_as("created")).await;

        let (summary, events) = run(&server, &folder).await;

        assert_eq!(
            events,
            [
                "skipped old.xmp: Sidecar",
                "found 2",
                "hashing new.jpg",
                "hashing old.jpg",
                "uploading new.jpg",
                "uploaded new.jpg",
                "skipped old.jpg: AlreadyInImmich",
            ]
        );
        let expected = Summary {
            uploaded: 1,
            skipped: 2,
            failed: 0,
            is_cancelled: false,
        };
        assert_eq!(summary, expected);
    }

    #[tokio::test]
    async fn carries_on_after_a_failed_upload() {
        let folder = folder_with(&[("a.jpg", "a"), ("b.jpg", "b")]);
        let server = server_with(&[]).await;
        answer_upload(&server, "a.jpg", ResponseTemplate::new(400)).await;
        answer_upload(&server, "b.jpg", uploaded_as("created")).await;

        let (summary, events) = run(&server, &folder).await;

        assert_eq!(
            events[3..],
            [
                "uploading a.jpg",
                "failed a.jpg",
                "uploading b.jpg",
                "uploaded b.jpg"
            ]
        );
        assert_eq!((summary.uploaded, summary.failed), (1, 1));
    }

    #[tokio::test]
    async fn counts_a_duplicate_found_during_upload_as_skipped() {
        let folder = folder_with(&[("copy.jpg", "same")]);
        let server = server_with(&[]).await;
        answer_upload(&server, "copy.jpg", uploaded_as("duplicate")).await;

        let (summary, _) = run(&server, &folder).await;

        assert_eq!((summary.uploaded, summary.skipped), (0, 1));
    }

    #[tokio::test]
    async fn does_not_upload_a_file_that_changed() {
        let folder = folder_with(&[("a.jpg", "before")]);
        let file = scan(folder.path()).next().unwrap().unwrap();
        let checksum = hash_file(&file.path).unwrap();
        std::fs::write(&file.path, "after, and longer").unwrap();

        let error = upload(&client("http://host"), &file, checksum)
            .await
            .unwrap_err();

        assert!(matches!(error, FileError::Changed { .. }));
    }

    #[tokio::test]
    async fn stops_if_the_server_is_unreachable() {
        let folder = folder_with(&[("a.jpg", "a")]);
        let (sender, _receiver) = mpsc::channel(100);
        let result = sync(
            &client("http://127.0.0.1:1"),
            folder.path(),
            &CancellationToken::new(),
            sender,
        )
        .await;
        assert!(matches!(
            result,
            Err(SyncError::Server(ImmichError::Network(_)))
        ));
    }

    #[tokio::test]
    async fn cancelling_ends_the_upload_in_progress() {
        let folder = folder_with(&[("a.jpg", "a"), ("b.jpg", "b")]);
        let server = server_with(&[]).await;
        let never = Duration::from_hours(1);
        answer_upload(&server, "a.jpg", uploaded_as("created")).await;
        answer_upload(&server, "b.jpg", uploaded_as("created").set_delay(never)).await;

        let cancel = CancellationToken::new();
        let (sender, mut receiver) = mpsc::channel(1);
        let cancel_on_upload = async {
            while let Some(event) = receiver.recv().await {
                if matches!(event, SyncEvent::Uploading { path } if path.ends_with("b.jpg")) {
                    cancel.cancel();
                }
            }
        };
        let client = client(&server.uri());
        let (result, ()) = tokio::join!(
            sync(&client, folder.path(), &cancel, sender),
            cancel_on_upload
        );
        let expected = Summary {
            uploaded: 1,
            is_cancelled: true,
            ..Summary::default()
        };
        assert_eq!(result.unwrap(), expected);
    }

    #[tokio::test]
    async fn cancelling_during_the_check_does_not_contact_the_server() {
        let folder = folder_with(&[("a.jpg", "a")]);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let (sender, _receiver) = mpsc::channel(100);
        let result = sync(
            &client("http://127.0.0.1:1"),
            folder.path(),
            &cancel,
            sender,
        )
        .await;
        assert!(result.unwrap().is_cancelled);
    }
}
