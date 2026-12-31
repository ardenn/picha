//! Uploading everything new in a folder.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    convert::Infallible,
    future::pending,
    io,
    num::NonZeroUsize,
    panic,
    path::{Path, PathBuf},
    pin::pin,
    sync::Arc,
    time::{Duration, Instant},
};

use futures_util::{FutureExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
use jiff::Timestamp;
use tokio::{
    fs,
    sync::{
        Notify,
        mpsc::{self, Sender, UnboundedReceiver},
        watch,
    },
    task,
    time::sleep,
};
use tokio_util::sync::CancellationToken;

use crate::{
    ServerId,
    database::{Database, DatabaseError, FileResult, JobKind, LeftOut, Withheld},
    hash::{Checksum, hash_file},
    immich::{Client, ImmichError, Upload, UploadStatus},
    location::{self, LocationError},
    media::MediaKind,
    recorder::Recorder,
    scan::{MediaFile, ScanError, scan},
};

pub(crate) const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(4),
    Duration::from_secs(15),
];
const PATIENCE: Patience = Patience {
    retry_delays: &RETRY_DELAYS,
    outage_delays: &RETRY_DELAYS,
    longest_outage: Duration::from_mins(10),
};

/// How often the server can go away during the upload of one file before that file counts as failed. It may be what makes
/// the server stop.
const MAX_INTERRUPTIONS: usize = 5;

/// How long to wait between two reports of how much of a file has been sent.
const SENDING_INTERVAL: Duration = Duration::from_millis(100);

/// Something that happened during a sync, for showing progress.
#[derive(Debug)]
pub enum SyncEvent {
    /// The job was added to the history with this ID.
    Recorded {
        job: i64,
    },
    /// The scan finished, having found this many files to consider.
    Found {
        files: usize,
    },
    /// A file is about to be read to work out its checksum.
    Hashing {
        path: PathBuf,
    },
    /// Every file has been checked. Those that need no upload have been skipped, and this many are left.
    Checked {
        to_upload: usize,
        /// Their total size.
        bytes: u64,
    },
    /// Sent again for each new attempt, which starts from the beginning of the file.
    Uploading {
        path: PathBuf,
        /// In bytes.
        size: u64,
    },
    /// How many bytes of a file have been sent. Comes a few times a second at most.
    Sending {
        path: PathBuf,
        sent: u64,
    },
    /// An upload failed, and will be tried again after a wait.
    Retrying {
        path: PathBuf,
        wait: Duration,
        reason: ImmichError,
    },
    /// The server went away during an upload, which starts again once it is back.
    Interrupted {
        path: PathBuf,
    },
    /// The server can't be reached, for this reason. Nothing new is sent until it answers.
    ServerLost {
        reason: ImmichError,
    },
    /// The server answers again.
    ServerBack,
    Uploaded {
        path: PathBuf,
    },
    /// A file that failed will be uploaded once more after all, so it no longer counts as failed.
    Requeued {
        path: PathBuf,
        /// In bytes.
        size: u64,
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
    /// It is a photo without a location, and those are held back.
    NoLocation,
    Withheld(Withheld),
    /// Immich has another version of it.
    Matched,
}

/// What to do with new photos that have no location. Immich can't show those on its map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unlocated {
    HoldBack,
    Upload,
}

/// How to go about a sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub unlocated: Unlocated,
    /// How many files to upload at once.
    pub concurrency: NonZeroUsize,
    /// Leaves out all files but these, if given. As the user picked them, they are uploaded even if they would otherwise
    /// be withheld.
    pub only: Option<Vec<PathBuf>>,
}

/// Something to do differently while files are being uploaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Start nothing new. Files that are being sent are finished, as the server can't continue half a file later.
    Pause,
    Resume,
    /// Upload this file now, if it waits for another attempt, or once more, if that failed.
    Retry(PathBuf),
    /// If the server can't be reached, ask it again now rather than after the wait.
    TryServer,
}

/// Steers a sync that is running.
#[derive(Debug)]
pub struct Controls {
    pub cancel: CancellationToken,
    /// Until the uploads start, only `TryServer` does anything. It is fine to close it early.
    pub commands: UnboundedReceiver<Command>,
}

impl Controls {
    /// Controls for a sync that is left to run to its end.
    #[must_use]
    pub fn none() -> Self {
        Self {
            cancel: CancellationToken::new(),
            // The sender is dropped here, which closes the channel.
            commands: mpsc::unbounded_channel().1,
        }
    }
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

impl FileError {
    /// The file or folder it is about, if known.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::Scan(error) => error.path(),
            Self::Read { path, .. } | Self::Changed { path } | Self::Upload { path, .. } => {
                Some(path)
            }
        }
    }

    /// Whether the same file could work a little later.
    fn is_temporary(&self) -> bool {
        matches!(self, Self::Upload { source, .. } if source.is_temporary())
    }
}

/// Why the whole sync stopped.
#[derive(Debug, thiserror::Error)]
pub enum SyncError {
    #[error("could not open the folder {}", path.display())]
    Folder { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Server(#[from] ImmichError),
    #[error(transparent)]
    Database(#[from] DatabaseError),
    #[error("could not check which photos have a location")]
    Location(#[source] LocationError),
    #[error("lost the server (uploaded {uploaded} so far)")]
    Lost {
        uploaded: usize,
        source: ImmichError,
    },
}

/// How many files ended each way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub uploaded: usize,
    /// Includes those in `held_back`, `deleted` and `changed`.
    pub skipped: usize,
    /// How many photos were left for later, as they have no location.
    pub held_back: usize,
    /// How many weren't uploaded again, as they were deleted from the server.
    pub deleted: usize,
    /// How many weren't uploaded, as another program changed them after their upload.
    pub changed: usize,
    pub failed: usize,
    /// Whether it was cancelled before every file was dealt with.
    pub is_cancelled: bool,
}

/// Where a sync remembers what it finds out.
#[derive(Debug)]
pub struct Records {
    pub database: Database,
    /// The server that is synced with.
    pub server: ServerId,
}

/// Uploads the files in `folder` that Immich doesn't have yet.
///
/// What the server has is saved in `records`, along with the checksum of each file, so that a file that still looks the
/// same isn't read again by the next sync.
///
/// New photos without a location are skipped if `options` say so. Files that were deleted from the server are skipped
/// too, and so are those that another program changed after their upload.
///
/// Cancelling stops it straight away, even during uploads. Those files are left for the next sync, which skips any that
/// the server got all of after all.
///
/// An upload that fails because of the network or a busy server is tried again a few times. If the server can't be
/// reached at all, the sync waits for it, and only stops after ten minutes.
///
/// Takes ownership of `events` so that the channel closes when the sync ends, which tells the receiver to stop waiting.
///
/// # Errors
///
/// Returns an error if `folder` isn't there, if the server can't be asked which files it has or is lost later on, if it
/// can't be found out which photos have a location, or if the database fails.
/// Problems with single files are sent as events.
pub async fn sync(
    client: &Client,
    records: Records,
    folder: &Path,
    options: &Options,
    controls: Controls,
    events: Sender<SyncEvent>,
) -> Result<Summary, SyncError> {
    sync_with_patience(
        client, records, folder, options, controls, events, &PATIENCE,
    )
    .await
}

/// How long to go on if something fails for a reason that may pass.
#[derive(Debug, Clone, Copy)]
struct Patience {
    /// How long to wait before each new attempt at an upload.
    retry_delays: &'static [Duration],
    /// How long to wait before asking a server again that can't be reached. The last one is repeated.
    outage_delays: &'static [Duration],
    /// When to stop asking.
    longest_outage: Duration,
}

async fn sync_with_patience(
    client: &Client,
    records: Records,
    folder: &Path,
    options: &Options,
    controls: Controls,
    events: Sender<SyncEvent>,
    patience: &Patience,
) -> Result<Summary, SyncError> {
    // The scan would report this as one file that failed.
    if let Err(source) = fs::metadata(folder).await {
        let path = folder.to_owned();
        return Err(SyncError::Folder { path, source });
    }
    let Controls { cancel, commands } = controls;
    let server = records.server.to_string();
    let recorder = Recorder::start(&records.database, JobKind::Upload, &server, folder, None)?;
    let mut progress = Progress {
        records,
        events,
        cancel: &cancel,
        summary: Summary::default(),
        recorder,
    };
    if let Some(job) = progress.recorder.job() {
        progress.report(SyncEvent::Recorded { job }).await;
    }
    let result = check_and_upload(client, folder, options, commands, patience, &mut progress).await;
    let result = result.map(|()| progress.summary);
    progress
        .recorder
        .end(&progress.records.database, result, |summary| {
            summary.is_cancelled
        })
}

async fn check_and_upload(
    client: &Client,
    folder: &Path,
    options: &Options,
    mut commands: UnboundedReceiver<Command>,
    patience: &Patience,
    progress: &mut Progress<'_>,
) -> Result<(), SyncError> {
    let files = find_files(folder, options.only.as_deref(), progress).await;
    let hashed = hash_files(folder, files, progress).await?;
    if progress.should_stop() {
        return Ok(());
    }

    let checksums: Vec<Checksum> = hashed.iter().map(|(_, checksum)| *checksum).collect();
    let found = find_existing(client, &checksums, &mut commands, patience, progress).await?;
    let Some(existing) = found else {
        return Ok(());
    };
    let Records { database, server } = &progress.records;
    database.record_existing(server, &checksums, &existing, Timestamp::now())?;

    let mut matched = HashSet::new();
    for (_, checksum) in &hashed {
        if !existing.contains_key(checksum) && database.is_matched(server, checksum)? {
            matched.insert(*checksum);
        }
    }
    let mut withheld = HashMap::new();
    if options.only.is_none() {
        for (file, checksum) in &hashed {
            if !existing.contains_key(checksum)
                && let Some(reason) = database.withheld(server, folder, file, checksum)?
            {
                withheld.insert(file.path.clone(), reason);
            }
        }
    }

    let held_back = match options.unlocated {
        Unlocated::HoldBack => {
            let new = hashed
                .iter()
                .filter(|(_, checksum)| !matched.contains(checksum))
                .filter(|(file, checksum)| {
                    !existing.contains_key(checksum) && !withheld.contains_key(&file.path)
                })
                .map(|(file, _)| file);
            find_unlocated(folder, new, progress)
                .await
                .map_err(SyncError::Location)?
        }
        Unlocated::Upload => HashSet::new(),
    };

    let mut to_upload = Vec::new();
    for (file, checksum) in hashed {
        let reason = if existing.contains_key(&checksum) {
            SkipReason::AlreadyInImmich
        } else if matched.contains(&checksum) {
            SkipReason::Matched
        } else if let Some(reason) = withheld.get(&file.path) {
            SkipReason::Withheld(*reason)
        } else if held_back.contains(&file.path) {
            SkipReason::NoLocation
        } else {
            to_upload.push((file, checksum));
            continue;
        };
        let path = file.path;
        progress.report(SyncEvent::Skipped { path, reason }).await;
    }
    let event = SyncEvent::Checked {
        to_upload: to_upload.len(),
        bytes: to_upload.iter().map(|(file, _)| file.size).sum(),
    };
    progress.report(event).await;

    upload_all(
        client,
        to_upload,
        options.concurrency,
        patience,
        commands,
        progress,
    )
    .await
}

/// Finds which files the server has. If it can't be reached, waits for it. Returns `None` if that is cancelled.
async fn find_existing(
    client: &Client,
    checksums: &[Checksum],
    commands: &mut UnboundedReceiver<Command>,
    patience: &Patience,
    progress: &mut Progress<'_>,
) -> Result<Option<HashMap<Checksum, String>>, SyncError> {
    let cancel = progress.cancel;
    let result = tokio::select! {
        result = client.find_existing(checksums) => result,
        () = cancel.cancelled() => {
            progress.summary.is_cancelled = true;
            return Ok(None);
        }
    };
    let reason = match result {
        Err(error) if error.is_temporary() => error,
        result => return Ok(Some(result?)),
    };
    progress.report(SyncEvent::ServerLost { reason }).await;
    let waker = Notify::new();
    let mut outage = pin!(wait_for_server(client, checksums, patience, &waker));
    loop {
        tokio::select! {
            result = &mut outage => {
                let existing = result?;
                progress.report(SyncEvent::ServerBack).await;
                return Ok(Some(existing));
            }
            () = cancel.cancelled() => {
                progress.summary.is_cancelled = true;
                return Ok(None);
            }
            Some(command) = commands.recv() => {
                if command == Command::TryServer {
                    waker.notify_one();
                }
            }
        }
    }
}

/// Asks a server that can't be reached which of these files it has, again and again until it answers. Each wait ends early
/// if `waker` is notified.
///
/// Returns the last error if that takes too long, or if the server is there but refuses the request.
async fn wait_for_server(
    client: &Client,
    checksums: &[Checksum],
    patience: &Patience,
    waker: &Notify,
) -> Result<HashMap<Checksum, String>, ImmichError> {
    let start = Instant::now();
    let mut delays = patience.outage_delays.iter();
    let mut delay = Duration::ZERO;
    loop {
        delay = delays.next().copied().unwrap_or(delay);
        tokio::select! {
            () = sleep(delay) => {}
            () = waker.notified() => {}
        }
        match client.find_existing(checksums).await {
            Err(error) if error.is_temporary() && start.elapsed() < patience.longest_outage => {}
            result => return result,
        }
    }
}

/// Uploads these files, a few at once.
///
/// The uploads only talk to the server. What comes of them is recorded and counted here, one after the other.
async fn upload_all(
    client: &Client,
    files: Vec<(MediaFile, Checksum)>,
    concurrency: NonZeroUsize,
    patience: &Patience,
    mut commands: UnboundedReceiver<Command>,
    progress: &mut Progress<'_>,
) -> Result<(), SyncError> {
    let cancel = progress.cancel;
    let events = progress.events.clone();
    let (paused_sender, paused) = watch::channel(false);
    let mut queue = Queue {
        waiting: files.into(),
        ..Queue::default()
    };
    // Wakes up each upload in progress, in case it waits for another attempt.
    let mut wakers: HashMap<PathBuf, Arc<Notify>> = HashMap::new();
    // Holds the uploads in progress, which only move on while this is awaited. Dropping it ends them.
    let mut uploads = FuturesUnordered::new();
    let mut outage = Outage {
        client,
        patience,
        waker: Arc::default(),
        wait: None,
    };
    loop {
        while uploads.len() < concurrency.get()
            && !outage.is_on()
            && !*paused.borrow()
            && !cancel.is_cancelled()
            && let Some((file, checksum)) = queue.waiting.pop_front()
        {
            let waker = Arc::new(Notify::new());
            wakers.insert(file.path.clone(), Arc::clone(&waker));
            let attempts = Attempts {
                retry_delays: patience.retry_delays,
                waker,
                paused: paused.clone(),
            };
            uploads.push(sync_file(client, file, checksum, attempts, &events));
        }
        if uploads.is_empty() && queue.waiting.is_empty() {
            return Ok(());
        }
        let (file, checksum, outcome) = tokio::select! {
            // Checked in this order, as an upload that has just finished should still be counted.
            biased;
            Some(finished) = uploads.next() => finished,
            () = cancel.cancelled() => {
                progress.summary.is_cancelled = true;
                return Ok(());
            }
            // Nobody waits for the server during a pause.
            result = outage.end(), if !*paused.borrow() => {
                if let Err(source) = result {
                    let uploaded = progress.summary.uploaded;
                    return Err(SyncError::Lost { uploaded, source });
                }
                progress.report(SyncEvent::ServerBack).await;
                continue;
            }
            Some(command) = commands.recv() => {
                match command {
                    Command::Pause => {
                        paused_sender.send_replace(true);
                        progress.recorder.pause();
                    }
                    Command::Resume => {
                        paused_sender.send_replace(false);
                        progress.recorder.resume();
                        // The pause may have lasted longer than an outage can.
                        if outage.is_on()
                            && let Some((_, checksum)) = queue.waiting.front()
                        {
                            outage.begin(*checksum);
                        }
                    }
                    Command::TryServer => outage.ask_now(),
                    Command::Retry(path) => {
                        if let Some(waker) = wakers.get(&path) {
                            waker.notify_waiters();
                        } else if let Some(size) = queue.requeue(&path) {
                            progress.report(SyncEvent::Requeued { path, size }).await;
                        }
                    }
                }
                continue;
            }
        };
        wakers.remove(&file.path);
        let event = match outcome {
            Outcome::Done(upload) => {
                record_upload(&progress.records, file.path, checksum, &upload)?
            }
            Outcome::Failed(error) => queue.fail(file, checksum, error),
            Outcome::Lost { source, .. } if !source.is_temporary() => {
                let uploaded = progress.summary.uploaded;
                return Err(SyncError::Lost { uploaded, source });
            }
            Outcome::Lost { error, source } => {
                if !outage.is_on() {
                    outage.begin(checksum);
                    let reason = source;
                    progress.report(SyncEvent::ServerLost { reason }).await;
                }
                queue.interrupt(file, checksum, error)
            }
        };
        progress.report(event).await;
        progress.recorder.save_if_due(&progress.records.database)?;
    }
}

/// Saves that the server has this file now.
fn record_upload(
    records: &Records,
    path: PathBuf,
    checksum: Checksum,
    upload: &Upload,
) -> Result<SyncEvent, DatabaseError> {
    let Records { database, server } = records;
    database.record_upload(server, &checksum, &upload.asset_id, Timestamp::now())?;
    Ok(match upload.status {
        UploadStatus::Created => SyncEvent::Uploaded { path },
        // Happens when the folder holds two copies of the same new file.
        UploadStatus::Duplicate => SyncEvent::Skipped {
            path,
            reason: SkipReason::AlreadyInImmich,
        },
    })
}

/// The files that aren't being uploaded at the moment.
#[derive(Default)]
struct Queue {
    waiting: VecDeque<(MediaFile, Checksum)>,
    failed: HashMap<PathBuf, (MediaFile, Checksum)>,
    /// How often the server went away during the upload of a file.
    interruptions: HashMap<PathBuf, usize>,
}

impl Queue {
    fn fail(&mut self, file: MediaFile, checksum: Checksum, error: FileError) -> SyncEvent {
        self.failed.insert(file.path.clone(), (file, checksum));
        SyncEvent::Failed { error }
    }

    /// Puts back a file whose upload ended because the server went away, unless that happened too often.
    fn interrupt(&mut self, file: MediaFile, checksum: Checksum, error: FileError) -> SyncEvent {
        let path = file.path.clone();
        let count = self.interruptions.entry(path.clone()).or_default();
        *count += 1;
        if *count >= MAX_INTERRUPTIONS {
            return self.fail(file, checksum, error);
        }
        self.waiting.push_front((file, checksum));
        SyncEvent::Interrupted { path }
    }

    /// Puts a file that failed first in line, and returns its size.
    fn requeue(&mut self, path: &Path) -> Option<u64> {
        let (file, checksum) = self.failed.remove(path)?;
        self.interruptions.remove(path);
        let size = file.size;
        self.waiting.push_front((file, checksum));
        Some(size)
    }
}

/// Keeps track of whether the server can be reached during the uploads.
struct Outage<'a> {
    client: &'a Client,
    patience: &'a Patience,
    /// Ends the current wait early.
    waker: Arc<Notify>,
    /// Waits for the server while it can't be reached.
    wait: Option<BoxFuture<'a, Result<(), ImmichError>>>,
}

impl Outage<'_> {
    fn is_on(&self) -> bool {
        self.wait.is_some()
    }

    /// Starts to wait for the server, or starts again. It will be asked about this file, but any other would do.
    fn begin(&mut self, checksum: Checksum) {
        let (client, patience) = (self.client, self.patience);
        let waker = Arc::clone(&self.waker);
        let wait = async move {
            wait_for_server(client, &[checksum], patience, &waker).await?;
            Ok(())
        };
        self.wait = Some(wait.boxed());
    }

    fn ask_now(&self) {
        // Otherwise the next outage would begin with it.
        if self.is_on() {
            self.waker.notify_one();
        }
    }

    /// Waits until the outage is over, or has lasted too long. Never ends if there is none.
    async fn end(&mut self) -> Result<(), ImmichError> {
        let Some(wait) = &mut self.wait else {
            return pending().await;
        };
        let result = wait.await;
        self.wait = None;
        result
    }
}

/// Sends events and keeps count of the outcomes.
struct Progress<'a> {
    records: Records,
    events: Sender<SyncEvent>,
    cancel: &'a CancellationToken,
    summary: Summary,
    recorder: Recorder,
}

impl Progress<'_> {
    async fn report(&mut self, event: SyncEvent) {
        match event {
            SyncEvent::Uploaded { .. } => self.summary.uploaded += 1,
            SyncEvent::Skipped { reason, .. } => {
                self.summary.skipped += 1;
                match reason {
                    SkipReason::NoLocation => self.summary.held_back += 1,
                    SkipReason::Withheld(Withheld::Deleted) => self.summary.deleted += 1,
                    SkipReason::Withheld(Withheld::Changed) => self.summary.changed += 1,
                    SkipReason::Withheld(
                        Withheld::PassedOver | Withheld::ByUser | Withheld::Made,
                    )
                    | SkipReason::AlreadyInImmich
                    | SkipReason::Matched
                    | SkipReason::Sidecar => {}
                }
            }
            SyncEvent::Failed { .. } => self.summary.failed += 1,
            SyncEvent::Requeued { .. } => self.summary.failed -= 1,
            SyncEvent::Recorded { .. }
            | SyncEvent::Found { .. }
            | SyncEvent::Hashing { .. }
            | SyncEvent::Checked { .. }
            | SyncEvent::Uploading { .. }
            | SyncEvent::Sending { .. }
            | SyncEvent::Retrying { .. }
            | SyncEvent::Interrupted { .. }
            | SyncEvent::ServerLost { .. }
            | SyncEvent::ServerBack => {}
        }
        self.record(&event);
        // Fails only if nobody is listening any more, which is no reason to stop uploading.
        let _ = self.events.send(event).await;
    }

    /// Takes in what an event says about a file for the history.
    fn record(&mut self, event: &SyncEvent) {
        let (path, result) = match event {
            SyncEvent::Uploaded { path } => (path, FileResult::Done),
            SyncEvent::Skipped { path, reason } => {
                let reason = match reason {
                    SkipReason::AlreadyInImmich | SkipReason::Matched => {
                        return self.recorder.known(path);
                    }
                    SkipReason::Sidecar => LeftOut::Sidecar,
                    SkipReason::NoLocation => LeftOut::NoLocation,
                    SkipReason::Withheld(Withheld::Deleted) => LeftOut::Deleted,
                    SkipReason::Withheld(Withheld::Changed) => LeftOut::Changed,
                    SkipReason::Withheld(Withheld::PassedOver) => LeftOut::PassedOver,
                    SkipReason::Withheld(Withheld::ByUser) => LeftOut::ByUser,
                    SkipReason::Withheld(Withheld::Made) => LeftOut::Made,
                };
                (path, FileResult::LeftOut(reason))
            }
            SyncEvent::Failed { error } => return self.recorder.failed(error.path(), error),
            _ => return,
        };
        self.recorder.ended(Some(path), result);
    }

    /// Whether to stop now. This is also what marks the summary as cancelled.
    fn should_stop(&mut self) -> bool {
        self.summary.is_cancelled = self.cancel.is_cancelled();
        self.summary.is_cancelled
    }
}

/// Scans `folder` for files that can be uploaded, or only looks at the files in `only`.
async fn find_files(
    folder: &Path,
    only: Option<&[PathBuf]>,
    progress: &mut Progress<'_>,
) -> Vec<MediaFile> {
    // Scanning a file finds just that file.
    let roots = only.map_or_else(|| vec![folder.to_owned()], <[_]>::to_vec);
    let results: Vec<_> =
        run_blocking(move || roots.iter().flat_map(|root| scan(root)).collect()).await;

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
    progress.recorder.found_all(&files);
    let found = files.len();
    progress.report(SyncEvent::Found { files: found }).await;
    files
}

/// Pairs each file in `folder` with its checksum, leaving out any that can't be read.
/// If this is cancelled, the rest are left out.
async fn hash_files(
    folder: &Path,
    files: Vec<MediaFile>,
    progress: &mut Progress<'_>,
) -> Result<Vec<(MediaFile, Checksum)>, DatabaseError> {
    let mut hashed = Vec::new();
    for file in files {
        if progress.should_stop() {
            break;
        }
        let path = file.path.clone();
        progress
            .report(SyncEvent::Hashing { path: path.clone() })
            .await;
        if let Some(checksum) = progress.records.database.saved_checksum(folder, &file)? {
            progress.recorder.hashed(&file.path, checksum);
            hashed.push((file, checksum));
            continue;
        }
        let (path, result) = run_blocking(move || {
            let result = hash_file(&path);
            (path, result)
        })
        .await;
        match result {
            Ok(checksum) => {
                let database = &progress.records.database;
                database.save_checksum(folder, &file, &checksum)?;
                progress.recorder.hashed(&file.path, checksum);
                hashed.push((file, checksum));
            }
            Err(source) => {
                let error = FileError::Read { path, source };
                progress.report(SyncEvent::Failed { error }).await;
            }
        }
    }
    Ok(hashed)
}

/// Finds the photos among these files that have no location. If this is cancelled, the rest are left out.
async fn find_unlocated(
    folder: &Path,
    files: impl Iterator<Item = &MediaFile>,
    progress: &mut Progress<'_>,
) -> Result<HashSet<PathBuf>, LocationError> {
    let mut unlocated = HashSet::new();
    let mut unknown = Vec::new();
    for file in files.filter(|file| location::is_expected(file.kind)) {
        match progress.records.database.saved_location(folder, file)? {
            Some(true) => {}
            Some(false) => _ = unlocated.insert(file.path.clone()),
            None => unknown.push(file.clone()),
        }
    }
    for batch in unknown.chunks(location::BATCH) {
        if progress.should_stop() {
            break;
        }
        let batch = batch.to_vec();
        let found = run_blocking(move || location::read(&batch)).await?;
        location::save(&progress.records.database, folder, &found)?;
        unlocated.extend(location::missing(found));
    }
    Ok(unlocated)
}

/// How the upload of one file ended.
enum Outcome {
    Done(Upload),
    Failed(FileError),
    /// The server can't be reached any more, so there is no point in going on to the next file.
    Lost {
        /// What went wrong with this file.
        error: FileError,
        /// What the server's absence looks like.
        source: ImmichError,
    },
}

/// How to try again if an upload fails.
struct Attempts<'a> {
    /// How long to wait before each new attempt.
    retry_delays: &'a [Duration],
    /// Ends the current wait early.
    waker: Arc<Notify>,
    /// There are no new attempts while this is `true`.
    paused: watch::Receiver<bool>,
}

/// Uploads a file. Returns it as well, to tell which one this was.
async fn sync_file(
    client: &Client,
    file: MediaFile,
    checksum: Checksum,
    attempts: Attempts<'_>,
    events: &Sender<SyncEvent>,
) -> (MediaFile, Checksum, Outcome) {
    let outcome = upload_with_retries(client, &file, checksum, attempts, events).await;
    (file, checksum, outcome)
}

/// Uploads a file. If that fails for a reason that may pass, tries again a few times, unless the server is gone.
async fn upload_with_retries(
    client: &Client,
    file: &MediaFile,
    checksum: Checksum,
    mut attempts: Attempts<'_>,
    events: &Sender<SyncEvent>,
) -> Outcome {
    // Fails only if nobody is listening any more, which is no reason to stop uploading.
    let report = async |event| _ = events.send(event).await;
    let mut retry_delays = attempts.retry_delays.iter();
    loop {
        let (path, size) = (file.path.clone(), file.size);
        report(SyncEvent::Uploading { path, size }).await;
        let error = match upload(client, file, checksum, events).await {
            Ok(upload) => return Outcome::Done(upload),
            Err(error) if error.is_temporary() => error,
            Err(error) => return Outcome::Failed(error),
        };
        // Any request will do, to tell a problem with this file from one that every other file would have too.
        if let Err(source) = client.find_existing(&[checksum]).await {
            return Outcome::Lost { error, source };
        }
        match (error, retry_delays.next()) {
            (FileError::Upload { path, source }, Some(&wait)) => {
                let reason = source;
                report(SyncEvent::Retrying { path, wait, reason }).await;
                tokio::select! {
                    () = sleep(wait) => {}
                    () = attempts.waker.notified() => {}
                }
                // Only fails if the sync is gone, and this with it.
                let _ = attempts.paused.wait_for(|is_paused| !is_paused).await;
            }
            (error, _) => return Outcome::Failed(error),
        }
    }
}

/// Uploads a file, unless it has changed since it was scanned and so no longer matches its checksum.
async fn upload(
    client: &Client,
    file: &MediaFile,
    checksum: Checksum,
    events: &Sender<SyncEvent>,
) -> Result<Upload, FileError> {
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

    let (sent_sender, sent_receiver) = watch::channel(0);
    let result = tokio::select! {
        result = client.upload(file, checksum, sent_sender) => result,
        never = report_sent(path, sent_receiver, events) => match never {},
    };
    result.map_err(|source| FileError::Upload {
        path: path.clone(),
        source,
    })
}

/// Reports how much of a file has been sent, but not more often than is useful to show. Never ends by itself.
async fn report_sent(
    path: &Path,
    mut sent_receiver: watch::Receiver<u64>,
    events: &Sender<SyncEvent>,
) -> Infallible {
    // Only the latest value is kept, so those that arrive during the sleep are left out. The last one never is.
    while sent_receiver.changed().await.is_ok() {
        let sent = *sent_receiver.borrow_and_update();
        let path = path.to_owned();
        // Fails only if nobody is listening any more, which is no reason to stop uploading.
        let _ = events.send(SyncEvent::Sending { path, sent }).await;
        sleep(SENDING_INTERVAL).await;
    }
    pending().await
}

/// Runs slow disk or CPU work on a thread set aside for it, so that it doesn't hold up async tasks.
pub(crate) async fn run_blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    match task::spawn_blocking(work).await {
        Ok(result) => result,
        // The work panicked, so carry the panic on here rather than hiding it.
        Err(error) => panic::resume_unwind(error.into_panic()),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tempfile::TempDir;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_string_contains, method, path},
    };

    use super::*;
    use crate::database::{JobFile, JobOutcome};

    fn folder_with(files: &[(&str, &str)]) -> TempDir {
        let folder = tempfile::tempdir().unwrap();
        for (name, contents) in files {
            std::fs::write(folder.path().join(name), contents).unwrap();
        }
        folder
    }

    /// Records that are only kept in memory.
    fn new_records() -> Records {
        records_at(Path::new(":memory:"))
    }

    fn records_at(database: &Path) -> Records {
        Records {
            database: Database::open(database).unwrap(),
            server: "home".parse().unwrap(),
        }
    }

    const SHORT: [Duration; 2] = [Duration::from_millis(1); 2];

    /// Waits this long before each new attempt at an upload, and doesn't wait long for a server that is gone.
    const fn patience(retry_delays: &'static [Duration]) -> Patience {
        Patience {
            retry_delays,
            outage_delays: &SHORT,
            longest_outage: Duration::from_millis(50),
        }
    }

    /// Only asks a server that is gone again if told to.
    const ON_REQUEST: Patience = Patience {
        retry_delays: &[Duration::from_hours(1)],
        outage_delays: &[Duration::from_hours(1)],
        longest_outage: Duration::from_hours(1),
    };

    /// Keeps the events in a fixed order.
    fn one_at_a_time(unlocated: Unlocated) -> Options {
        Options {
            unlocated,
            concurrency: NonZeroUsize::MIN,
            only: None,
        }
    }

    fn cancelled_by(cancel: &CancellationToken) -> Controls {
        Controls {
            cancel: cancel.clone(),
            ..Controls::none()
        }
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
        let (result, events) = try_run(server, folder).await;
        (result.unwrap(), events)
    }

    async fn try_run(
        server: &MockServer,
        folder: &TempDir,
    ) -> (Result<Summary, SyncError>, Vec<String>) {
        let (sender, mut receiver) = mpsc::channel(100);
        let result = sync_with_patience(
            &client(&server.uri()),
            new_records(),
            folder.path(),
            &one_at_a_time(Unlocated::Upload),
            Controls::none(),
            sender,
            &patience(&SHORT),
        )
        .await;
        let mut events = Vec::new();
        while let Some(event) = receiver.recv().await {
            // How many `Sending` there are depends on the speed of the computer.
            if !matches!(
                event,
                SyncEvent::Sending { .. } | SyncEvent::Recorded { .. }
            ) {
                events.push(describe(&event));
            }
        }
        (result, events)
    }

    fn describe(event: &SyncEvent) -> String {
        let name = |path: &Path| path.file_name().unwrap().display().to_string();
        match event {
            SyncEvent::Recorded { job } => format!("recorded as {job}"),
            SyncEvent::Found { files } => format!("found {files}"),
            SyncEvent::Checked { to_upload, bytes } => {
                format!("{to_upload} to upload, {bytes} bytes")
            }
            SyncEvent::Hashing { path } => format!("hashing {}", name(path)),
            SyncEvent::Uploading { path, .. } => format!("uploading {}", name(path)),
            SyncEvent::Retrying { path, reason, .. } => {
                format!("retrying {}: {reason}", name(path))
            }
            SyncEvent::Sending { path, sent } => format!("sent {sent} of {}", name(path)),
            SyncEvent::Requeued { path, .. } => format!("requeued {}", name(path)),
            SyncEvent::Interrupted { path } => format!("interrupted {}", name(path)),
            SyncEvent::ServerLost { .. } => "server lost".to_owned(),
            SyncEvent::ServerBack => "server back".to_owned(),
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
                "skipped old.jpg: AlreadyInImmich",
                "1 to upload, 3 bytes",
                "uploading new.jpg",
                "uploaded new.jpg",
            ]
        );
        let expected = Summary {
            uploaded: 1,
            skipped: 2,
            ..Summary::default()
        };
        assert_eq!(summary, expected);
    }

    #[tokio::test]
    async fn reports_how_much_was_sent() {
        let folder = folder_with(&[("a.jpg", "12345")]);
        let server = server_with(&[]).await;
        // Gives the last report time to arrive.
        let delay = Duration::from_millis(200);
        answer_upload(&server, "a.jpg", uploaded_as("created").set_delay(delay)).await;
        let file = scan(folder.path()).next().unwrap().unwrap();
        let checksum = hash_file(&file.path).unwrap();

        let (sender, mut receiver) = mpsc::channel(100);
        upload(&client(&server.uri()), &file, checksum, &sender)
            .await
            .unwrap();
        drop(sender);

        let mut last = None;
        while let Some(event) = receiver.recv().await {
            last = Some(describe(&event));
        }
        assert_eq!(last.as_deref(), Some("sent 5 of a.jpg"));
    }

    #[tokio::test]
    async fn remembers_what_the_server_has() {
        let folder = folder_with(&[("new.jpg", "new"), ("old.jpg", "old"), ("bad.jpg", "bad")]);
        let server = server_with(&[folder.path().join("old.jpg")]).await;
        answer_upload(&server, "new.jpg", uploaded_as("created")).await;
        answer_upload(&server, "bad.jpg", ResponseTemplate::new(400)).await;

        let state_folder = tempfile::tempdir().unwrap();
        let state = state_folder.path().join("state.db");
        let (sender, _receiver) = mpsc::channel(100);
        sync(
            &client(&server.uri()),
            records_at(&state),
            folder.path(),
            &one_at_a_time(Unlocated::Upload),
            Controls::none(),
            sender,
        )
        .await
        .unwrap();

        let Records { database, server } = records_at(&state);
        let mut uploaded: Vec<_> = scan(folder.path())
            .map(Result::unwrap)
            .filter(|file| database.is_uploaded(&server, folder.path(), file).unwrap())
            .map(|file| file.path.file_name().unwrap().to_owned())
            .collect();
        uploaded.sort();
        assert_eq!(uploaded, ["new.jpg", "old.jpg"]);
    }

    #[tokio::test]
    async fn carries_on_after_a_failed_upload() {
        let folder = folder_with(&[("a.jpg", "a"), ("b.jpg", "b")]);
        let server = server_with(&[]).await;
        answer_upload(&server, "a.jpg", ResponseTemplate::new(400)).await;
        answer_upload(&server, "b.jpg", uploaded_as("created")).await;

        let (summary, events) = run(&server, &folder).await;

        assert_eq!(
            events[4..],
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
    async fn tries_again_after_a_temporary_problem() {
        let folder = folder_with(&[("a.jpg", "a")]);
        let server = server_with(&[]).await;
        Mock::given(path("/api/assets"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(2)
            .mount(&server)
            .await;
        answer_upload(&server, "a.jpg", uploaded_as("created")).await;

        let (summary, events) = run(&server, &folder).await;

        let retrying = "retrying a.jpg: Immich isn't ready. It may be starting";
        assert_eq!(
            events[3..],
            [
                "uploading a.jpg",
                retrying,
                "uploading a.jpg",
                retrying,
                "uploading a.jpg",
                "uploaded a.jpg",
            ]
        );
        assert_eq!((summary.uploaded, summary.failed), (1, 0));
    }

    #[tokio::test]
    async fn carries_on_if_only_one_file_keeps_failing() {
        let folder = folder_with(&[("a.jpg", "a"), ("b.jpg", "b")]);
        let server = server_with(&[]).await;
        answer_upload(&server, "a.jpg", ResponseTemplate::new(500)).await;
        answer_upload(&server, "b.jpg", uploaded_as("created")).await;

        let (summary, events) = run(&server, &folder).await;

        assert_eq!((summary.uploaded, summary.failed), (1, 1));
        let attempts = events.iter().filter(|event| *event == "uploading a.jpg");
        assert_eq!(attempts.count(), 3);
    }

    #[tokio::test]
    async fn stops_if_the_server_is_lost() {
        let folder = folder_with(&[("a.jpg", "a"), ("b.jpg", "b"), ("c.jpg", "c")]);
        let server = MockServer::start().await;
        // Only the first check is answered.
        Mock::given(path("/api/assets/bulk-upload-check"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "results": [] })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        answer_upload(&server, "a.jpg", uploaded_as("created")).await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(502))
            .mount(&server)
            .await;

        let (result, events) = try_run(&server, &folder).await;

        assert!(matches!(result, Err(SyncError::Lost { uploaded: 1, .. })));
        assert!(!events.contains(&"uploading c.jpg".to_owned()));
    }

    /// Makes the fake server refuse this many requests to a path, as a proxy does while Immich isn't there.
    async fn go_away(server: &MockServer, from: &str, requests: u64) {
        Mock::given(path(from))
            .respond_with(ResponseTemplate::new(502))
            .up_to_n_times(requests)
            .with_priority(1)
            .mount(server)
            .await;
    }

    const CHECK: &str = "/api/assets/bulk-upload-check";
    const UPLOAD: &str = "/api/assets";

    #[tokio::test]
    async fn waits_for_the_server_before_the_uploads() {
        let folder = folder_with(&[("a.jpg", "a")]);
        let server = server_with(&[]).await;
        answer_upload(&server, "a.jpg", uploaded_as("created")).await;
        go_away(&server, CHECK, 3).await;

        let (summary, events) = run(&server, &folder).await;

        assert_eq!(
            events[2..],
            [
                "server lost",
                "server back",
                "1 to upload, 1 bytes",
                "uploading a.jpg",
                "uploaded a.jpg"
            ]
        );
        assert_eq!(summary.uploaded, 1);
    }

    #[tokio::test]
    async fn carries_on_with_the_uploads_once_the_server_is_back() {
        let folder = folder_with(&[("a.jpg", "a"), ("b.jpg", "b")]);
        let server = server_with(&[]).await;
        answer_upload(&server, ".jpg", uploaded_as("created")).await;

        let (sender, mut receiver) = mpsc::channel(1);
        let mut events = Vec::new();
        let interrupt = async {
            while let Some(event) = receiver.recv().await {
                if matches!(event, SyncEvent::Checked { .. }) {
                    go_away(&server, UPLOAD, 1).await;
                    go_away(&server, CHECK, 3).await;
                } else if matches!(event, SyncEvent::Sending { .. }) {
                    continue;
                }
                events.push(describe(&event));
            }
        };
        let client = client(&server.uri());
        let options = one_at_a_time(Unlocated::Upload);
        // Without new attempts, a failure that counted would be final.
        let patience = patience(&[]);
        let (result, ()) = tokio::join!(
            sync_with_patience(
                &client,
                new_records(),
                folder.path(),
                &options,
                Controls::none(),
                sender,
                &patience
            ),
            interrupt
        );

        let summary = result.unwrap();
        assert_eq!((summary.uploaded, summary.failed), (2, 0));
        assert_eq!(
            events[5..],
            [
                "uploading a.jpg",
                "server lost",
                "interrupted a.jpg",
                "server back",
                "uploading a.jpg",
                "uploaded a.jpg",
                "uploading b.jpg",
                "uploaded b.jpg"
            ]
        );
    }

    #[tokio::test]
    async fn gives_up_on_a_file_that_keeps_taking_the_server_down() {
        let folder = folder_with(&[("a.jpg", "a"), ("b.jpg", "b")]);
        let server = MockServer::start().await;
        answer_upload(&server, "a.jpg", ResponseTemplate::new(502)).await;
        answer_upload(&server, "b.jpg", uploaded_as("created")).await;
        // Gone after each upload of the first file, and back when asked again.
        let requests = std::sync::atomic::AtomicUsize::new(0);
        Mock::given(path(CHECK))
            .respond_with(move |_: &wiremock::Request| {
                let number = requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if number % 2 == 1 {
                    ResponseTemplate::new(502)
                } else {
                    ResponseTemplate::new(200).set_body_json(json!({ "results": [] }))
                }
            })
            .mount(&server)
            .await;

        let (summary, events) = run(&server, &folder).await;

        assert_eq!((summary.uploaded, summary.failed), (1, 1));
        let attempts = events.iter().filter(|event| *event == "uploading a.jpg");
        assert_eq!(attempts.count(), MAX_INTERRUPTIONS);
    }

    #[tokio::test]
    async fn does_not_wait_if_the_server_refuses_the_key() {
        let folder = folder_with(&[("a.jpg", "a")]);
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;

        let (result, events) = try_run(&server, &folder).await;

        assert!(matches!(
            result,
            Err(SyncError::Server(ImmichError::Unauthorised))
        ));
        assert!(!events.contains(&"server lost".to_owned()));
    }

    #[tokio::test]
    async fn asks_the_server_again_on_request() {
        let folder = folder_with(&[("a.jpg", "a")]);
        let server = server_with(&[]).await;
        answer_upload(&server, "a.jpg", uploaded_as("created")).await;
        go_away(&server, CHECK, 1).await;

        let (summary, _) = run_steered(&server, &folder, 1, |event| {
            (event == "server lost").then_some(Command::TryServer)
        })
        .await;

        assert_eq!(summary.uploaded, 1);
    }

    #[tokio::test]
    async fn cancelling_ends_the_wait_for_the_server() {
        let folder = folder_with(&[("a.jpg", "a")]);
        let cancel = CancellationToken::new();
        let (sender, mut receiver) = mpsc::channel(1);
        let cancel_on_loss = async {
            while let Some(event) = receiver.recv().await {
                if matches!(event, SyncEvent::ServerLost { .. }) {
                    cancel.cancel();
                }
            }
        };
        let client = client("http://127.0.0.1:1");
        let options = one_at_a_time(Unlocated::Upload);
        let (result, ()) = tokio::join!(
            sync_with_patience(
                &client,
                new_records(),
                folder.path(),
                &options,
                cancelled_by(&cancel),
                sender,
                &ON_REQUEST
            ),
            cancel_on_loss
        );
        assert!(result.unwrap().is_cancelled);
    }

    #[tokio::test]
    async fn records_what_happened_to_each_file() {
        let files = [
            ("a.jpg", "a"),
            ("b.jpg", "b"),
            ("c.xmp", ""),
            ("old.jpg", "old"),
        ];
        let folder = folder_with(&files);
        let server = server_with(&[folder.path().join("old.jpg")]).await;
        answer_upload(&server, "a.jpg", uploaded_as("created")).await;
        answer_upload(&server, "b.jpg", ResponseTemplate::new(400)).await;
        let state = tempfile::tempdir().unwrap();
        let database = state.path().join("state.db");
        let sync_once = async |server: &str| {
            sync_with_patience(
                &client(server),
                records_at(&database),
                folder.path(),
                &one_at_a_time(Unlocated::Upload),
                Controls::none(),
                mpsc::channel(100).0,
                &patience(&[]),
            )
            .await
        };
        sync_once(&server.uri()).await.unwrap();
        // Nothing listens there.
        sync_once("http://127.0.0.1:1").await.unwrap_err();

        let database = Database::open(&database).unwrap();
        let jobs = database.jobs(None, 10).unwrap();
        let [lost, first] = &jobs[..] else {
            panic!("there should be two jobs: {jobs:?}");
        };
        assert_eq!((first.kind, first.name.as_str()), (JobKind::Upload, "home"));
        assert_eq!(first.outcome, Some(JobOutcome::Completed));
        assert_eq!((first.done, first.bytes, first.known), (1, 1, 1));
        assert_eq!((first.left_out, first.failed), (1, 1));
        let files = database.job_files(first.id).unwrap();
        let failed = |file: &&JobFile| matches!(file.result, FileResult::Failed(_));
        let failed = files.iter().find(failed).unwrap();
        assert_eq!(failed.path.as_deref(), Some(Path::new("b.jpg")));
        assert!(failed.checksum.is_some());

        assert_eq!(lost.outcome, Some(JobOutcome::Failed));
        assert!(lost.error.is_some());
        assert_eq!(lost.not_reached, 3);
    }

    #[tokio::test]
    async fn cancelling_ends_the_wait_for_another_attempt() {
        let folder = folder_with(&[("a.jpg", "a")]);
        let server = server_with(&[]).await;
        answer_upload(&server, "a.jpg", ResponseTemplate::new(503)).await;

        let cancel = CancellationToken::new();
        let (sender, mut receiver) = mpsc::channel(1);
        let cancel_on_retry = async {
            while let Some(event) = receiver.recv().await {
                if matches!(event, SyncEvent::Retrying { .. }) {
                    cancel.cancel();
                }
            }
        };
        let client = client(&server.uri());
        let options = one_at_a_time(Unlocated::Upload);
        let (result, ()) = tokio::join!(
            sync_with_patience(
                &client,
                new_records(),
                folder.path(),
                &options,
                cancelled_by(&cancel),
                sender,
                &ON_REQUEST
            ),
            cancel_on_retry
        );
        let expected = Summary {
            is_cancelled: true,
            ..Summary::default()
        };
        assert_eq!(result.unwrap(), expected);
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

        let error = upload(&client("http://host"), &file, checksum, &mpsc::channel(1).0)
            .await
            .unwrap_err();

        assert!(matches!(error, FileError::Changed { .. }));
    }

    #[tokio::test]
    async fn holds_back_new_photos_without_a_location() {
        let folder = folder_with(&[("a.jpg", "a"), ("b.mp4", "b"), ("old.jpg", "old")]);
        let server = server_with(&[folder.path().join("old.jpg")]).await;
        answer_upload(&server, "b.mp4", uploaded_as("created")).await;

        let (sender, _receiver) = mpsc::channel(100);
        let summary = sync(
            &client(&server.uri()),
            new_records(),
            folder.path(),
            &one_at_a_time(Unlocated::HoldBack),
            Controls::none(),
            sender,
        )
        .await
        .unwrap();

        let expected = Summary {
            uploaded: 1,
            skipped: 2,
            held_back: 1,
            ..Summary::default()
        };
        assert_eq!(summary, expected);
    }

    #[tokio::test]
    async fn uploads_withheld_files_only_when_picked() {
        let folder = folder_with(&[("changed.jpg", "before"), ("deleted.jpg", "deleted")]);
        let state = tempfile::tempdir().unwrap();
        let state = state.path().join("state.db");
        let run = async |only: Option<Vec<PathBuf>>| {
            let server = server_with(&[]).await;
            answer_upload(&server, "", uploaded_as("created")).await;
            let (sender, _receiver) = mpsc::channel(100);
            let options = Options {
                only,
                ..one_at_a_time(Unlocated::Upload)
            };
            sync(
                &client(&server.uri()),
                records_at(&state),
                folder.path(),
                &options,
                Controls::none(),
                sender,
            )
            .await
            .unwrap()
        };
        assert_eq!(run(None).await.uploaded, 2);

        // This server has neither of them any more.
        let changed = folder.path().join("changed.jpg");
        std::fs::write(&changed, "after, and longer").unwrap();
        let expected = Summary {
            skipped: 2,
            deleted: 1,
            changed: 1,
            ..Summary::default()
        };
        assert_eq!(run(None).await, expected);
        assert_eq!(run(None).await, expected);

        let picked = vec![changed, folder.path().join("deleted.jpg")];
        assert_eq!(run(Some(picked)).await.uploaded, 2);
    }

    #[tokio::test]
    async fn leaves_out_what_a_comparison_found() {
        let folder = folder_with(&[("matched.jpg", "1"), ("new.jpg", "2"), ("passed.jpg", "3")]);
        let state = tempfile::tempdir().unwrap();
        let state = state.path().join("state.db");
        let checksum = |name| hash_file(&folder.path().join(name)).unwrap();
        let (matched, passed) = (checksum("matched.jpg"), checksum("passed.jpg"));
        let run = async || {
            let Records { database, server } = records_at(&state);
            let mock = server_with(&[]).await;
            answer_upload(&mock, "", uploaded_as("created")).await;
            let (sender, _receiver) = mpsc::channel(100);
            let options = one_at_a_time(Unlocated::Upload);
            let records = Records { database, server };
            let controls = Controls::none();
            let client = client(&mock.uri());
            sync(&client, records, folder.path(), &options, controls, sender)
                .await
                .unwrap()
                .uploaded
        };
        let Records { database, server } = records_at(&state);
        database.record_match(&server, &matched, "1").unwrap();
        database.record_passed_over(&passed).unwrap();
        assert_eq!(run().await, 1);
        database.include(&passed).unwrap();
        database.leave_out(&passed).unwrap();
        assert_eq!(run().await, 0);

        database.reject_match(&matched).unwrap();
        database.include(&passed).unwrap();
        // This server has nothing, so the new photo counts as deleted there.
        assert_eq!(run().await, 2);
    }

    #[tokio::test]
    async fn stops_if_the_server_is_unreachable() {
        let folder = folder_with(&[("a.jpg", "a")]);
        let (sender, _receiver) = mpsc::channel(100);
        let result = sync_with_patience(
            &client("http://127.0.0.1:1"),
            new_records(),
            folder.path(),
            &one_at_a_time(Unlocated::Upload),
            Controls::none(),
            sender,
            &patience(&[]),
        )
        .await;
        assert!(matches!(
            result,
            Err(SyncError::Server(ImmichError::Unreachable))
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
                if matches!(event, SyncEvent::Uploading { path, .. } if path.ends_with("b.jpg")) {
                    cancel.cancel();
                }
            }
        };
        let client = client(&server.uri());
        let options = one_at_a_time(Unlocated::Upload);
        let (result, ()) = tokio::join!(
            sync(
                &client,
                new_records(),
                folder.path(),
                &options,
                cancelled_by(&cancel),
                sender
            ),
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
            new_records(),
            folder.path(),
            &one_at_a_time(Unlocated::Upload),
            cancelled_by(&cancel),
            sender,
        )
        .await;
        assert!(result.unwrap().is_cancelled);
    }

    #[tokio::test]
    async fn uploads_several_files_at_once() {
        let folder = folder_with(&[("a.jpg", "a"), ("b.jpg", "b"), ("c.jpg", "c")]);
        let server = server_with(&[]).await;
        let slow = uploaded_as("created").set_delay(Duration::from_millis(100));
        answer_upload(&server, ".jpg", slow).await;

        let (sender, mut receiver) = mpsc::channel(100);
        let options = Options {
            concurrency: NonZeroUsize::new(2).unwrap(),
            ..one_at_a_time(Unlocated::Upload)
        };
        let client = client(&server.uri());
        let summary = sync(
            &client,
            new_records(),
            folder.path(),
            &options,
            Controls::none(),
            sender,
        )
        .await
        .unwrap();

        let (mut active, mut most) = (0_usize, 0);
        while let Some(event) = receiver.recv().await {
            match event {
                SyncEvent::Uploading { .. } => active += 1,
                SyncEvent::Uploaded { .. } => active -= 1,
                _ => {}
            }
            most = most.max(active);
        }
        assert_eq!((summary.uploaded, most), (3, 2));
    }

    #[tokio::test]
    async fn can_leave_out_all_but_some_files() {
        let folder = folder_with(&[("a.jpg", "a"), ("b.jpg", "b")]);
        let server = server_with(&[]).await;
        answer_upload(&server, "b.jpg", uploaded_as("created")).await;

        let (sender, mut receiver) = mpsc::channel(100);
        let options = Options {
            only: Some(vec![
                folder.path().join("b.jpg"),
                folder.path().join("gone.jpg"),
            ]),
            ..one_at_a_time(Unlocated::Upload)
        };
        let client = client(&server.uri());
        let summary = sync(
            &client,
            new_records(),
            folder.path(),
            &options,
            Controls::none(),
            sender,
        )
        .await
        .unwrap();

        assert_eq!((summary.uploaded, summary.failed), (1, 1));
        while let Some(event) = receiver.recv().await {
            assert!(!describe(&event).contains("a.jpg"));
        }
    }

    /// Runs a sync while `react` answers each event with a command, or with none. Retries come after an hour. Returns
    /// the events as well.
    async fn run_steered(
        server: &MockServer,
        folder: &TempDir,
        concurrency: usize,
        mut react: impl FnMut(&str) -> Option<Command>,
    ) -> (Summary, Vec<String>) {
        let (command_sender, commands) = mpsc::unbounded_channel();
        let controls = Controls {
            commands,
            ..Controls::none()
        };
        let options = Options {
            concurrency: NonZeroUsize::new(concurrency).unwrap(),
            ..one_at_a_time(Unlocated::Upload)
        };
        let (sender, mut receiver) = mpsc::channel(1);
        let mut events = Vec::new();
        let steer = async {
            while let Some(event) = receiver.recv().await {
                if matches!(event, SyncEvent::Sending { .. }) {
                    continue;
                }
                let event = describe(&event);
                if let Some(command) = react(&event) {
                    // Gives the uploads time to get going.
                    sleep(Duration::from_millis(50)).await;
                    command_sender.send(command).unwrap();
                }
                events.push(event);
            }
        };
        let client = client(&server.uri());
        let (result, ()) = tokio::join!(
            sync_with_patience(
                &client,
                new_records(),
                folder.path(),
                &options,
                controls,
                sender,
                &ON_REQUEST,
            ),
            steer
        );
        (result.unwrap(), events)
    }

    #[tokio::test]
    async fn a_wait_for_another_attempt_can_be_skipped() {
        let folder = folder_with(&[("a.jpg", "a")]);
        let server = server_with(&[]).await;
        Mock::given(path("/api/assets"))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        answer_upload(&server, "a.jpg", uploaded_as("created")).await;

        let file = folder.path().join("a.jpg");
        let (summary, _) = run_steered(&server, &folder, 1, |event| {
            event
                .starts_with("retrying")
                .then(|| Command::Retry(file.clone()))
        })
        .await;
        assert_eq!((summary.uploaded, summary.failed), (1, 0));
    }

    #[tokio::test]
    async fn a_file_that_failed_can_be_uploaded_after_all() {
        let folder = folder_with(&[("a.jpg", "a"), ("b.jpg", "b")]);
        let server = server_with(&[]).await;
        Mock::given(path("/api/assets"))
            .and(body_string_contains("a.jpg"))
            .respond_with(ResponseTemplate::new(400))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        answer_upload(&server, "a.jpg", uploaded_as("created")).await;
        // Still busy when the command arrives.
        let slow = uploaded_as("created").set_delay(Duration::from_millis(500));
        answer_upload(&server, "b.jpg", slow).await;

        let file = folder.path().join("a.jpg");
        let (summary, events) = run_steered(&server, &folder, 1, |event| {
            (event == "failed a.jpg").then(|| Command::Retry(file.clone()))
        })
        .await;
        assert_eq!((summary.uploaded, summary.failed), (2, 0));
        assert!(events.contains(&"requeued a.jpg".to_owned()));
    }

    #[tokio::test]
    async fn pausing_finishes_the_uploads_in_progress() {
        let folder = folder_with(&[("a.jpg", "a"), ("b.jpg", "b"), ("c.jpg", "c")]);
        let server = server_with(&[]).await;
        let slow = uploaded_as("created").set_delay(Duration::from_millis(300));
        answer_upload(&server, ".jpg", slow).await;

        let mut uploaded = 0;
        let (summary, events) = run_steered(&server, &folder, 2, |event| {
            uploaded += usize::from(event.starts_with("uploaded"));
            match event {
                "uploading b.jpg" => Some(Command::Pause),
                _ if uploaded == 2 && event.starts_with("uploaded") => Some(Command::Resume),
                _ => None,
            }
        })
        .await;
        assert_eq!(summary.uploaded, 3);
        // It would have started as soon as one of the others was done.
        let started = events.iter().position(|event| event == "uploading c.jpg");
        let done = |name| {
            events
                .iter()
                .position(|event| *event == format!("uploaded {name}"))
        };
        assert!(started > done("a.jpg") && started > done("b.jpg"));
    }
}
