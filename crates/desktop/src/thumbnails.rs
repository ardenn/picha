//! Makes thumbnails in the background, for the photos that are on screen.

use std::{
    collections::HashSet,
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
};

use adw::gdk;
use picha_core::{database::Database, scan::MediaFile, thumbnail};
use relm4::adw;
use tokio::sync::oneshot;
use tracing::warn;

/// How many thumbnails are made at once. Each can take 100 MB of memory while it is being made.
const MAX_WORKERS: usize = 4;

/// Asks for thumbnails. Clones share the same queue and workers.
#[derive(Clone)]
pub struct Thumbnails {
    shared: Arc<Shared>,
}

impl fmt::Debug for Thumbnails {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.debug_struct("Thumbnails").finish_non_exhaustive()
    }
}

struct Shared {
    queue: Mutex<Queue>,
    /// Wakes a worker when there is something to do.
    added: Condvar,
}

impl Shared {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        // Fails if another thread panicked while it held the lock. No change to the queue can be left half done.
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Thumbnails {
    /// Starts the workers, which run until the program ends.
    pub fn new() -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::default(),
            added: Condvar::new(),
        });
        let cores = thread::available_parallelism().map_or(1, usize::from);
        for _ in 0..cores.min(MAX_WORKERS) {
            let shared = Arc::clone(&shared);
            thread::spawn(move || work(&shared));
        }
        Self { shared }
    }

    /// Asks for the thumbnail of a file in `folder`, which is at `position` in the grid.
    ///
    /// Dropping the receiver withdraws the request. It gets an error if there is no thumbnail.
    pub fn request(
        &self,
        folder: &Path,
        file: &MediaFile,
        position: u32,
    ) -> oneshot::Receiver<gdk::Texture> {
        let (reply, receiver) = oneshot::channel();
        self.shared.queue().add(Request {
            folder: folder.to_owned(),
            file: file.clone(),
            position,
            reply,
        });
        self.shared.added.notify_one();
        receiver
    }

    /// Changes which position is in the middle of the screen. The thumbnails nearest to it are made first.
    pub fn set_middle(&self, position: u32) {
        self.shared.queue().middle = position;
    }
}

struct Request {
    folder: PathBuf,
    file: MediaFile,
    position: u32,
    reply: oneshot::Sender<gdk::Texture>,
}

#[derive(Default)]
struct Queue {
    waiting: Vec<Request>,
    middle: u32,
    /// Files that no thumbnail could be made of. One that has changed since is tried again.
    failed: HashSet<MediaFile>,
}

impl Queue {
    fn add(&mut self, request: Request) {
        // Dropping the request tells its receiver that there is no thumbnail.
        if !self.failed.contains(&request.file) {
            self.waiting.push(request);
        }
    }

    /// Takes out the request nearest to the middle of the screen, and forgets those that were withdrawn.
    fn next(&mut self) -> Option<Request> {
        self.waiting.retain(|request| !request.reply.is_closed());
        let (index, _) = self
            .waiting
            .iter()
            .enumerate()
            .min_by_key(|(_, request)| request.position.abs_diff(self.middle))?;
        Some(self.waiting.swap_remove(index))
    }
}

fn work(shared: &Shared) {
    let database = Database::open_default().ok();
    let thumbs = thumbnail::default_folder();
    loop {
        let request = wait_for_request(shared);
        let texture = match (&database, &thumbs) {
            (Some(database), Some(thumbs)) => load(database, &request, thumbs)
                // The path is part of the error.
                .inspect_err(|error| warn!("no thumbnail: {error:#}"))
                .ok(),
            _ => None,
        };
        match texture {
            // Only fails if the request was withdrawn. The thumbnail is saved by now, so it wasn't for nothing.
            Some(texture) => _ = request.reply.send(texture),
            None => _ = shared.queue().failed.insert(request.file),
        }
    }
}

fn wait_for_request(shared: &Shared) -> Request {
    let mut queue = shared.queue();
    loop {
        if let Some(request) = queue.next() {
            return request;
        }
        // Lets go of the lock while it waits.
        queue = shared
            .added
            .wait(queue)
            .unwrap_or_else(PoisonError::into_inner);
    }
}

fn load(database: &Database, request: &Request, thumbs: &Path) -> anyhow::Result<gdk::Texture> {
    let path = thumbnail::for_file(database, &request.folder, &request.file, thumbs)?;
    // Decodes the image here, rather than on the thread that draws the window.
    Ok(gdk::Texture::from_filename(path)?)
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use picha_core::media::MediaKind;

    use super::*;

    fn request(position: u32) -> (Request, oneshot::Receiver<gdk::Texture>) {
        let (reply, receiver) = oneshot::channel();
        let request = Request {
            folder: PathBuf::from("/photos"),
            file: MediaFile {
                path: format!("/photos/{position}.jpg").into(),
                kind: MediaKind::Photo,
                size: 1,
                modified: SystemTime::UNIX_EPOCH,
            },
            position,
            reply,
        };
        (request, receiver)
    }

    fn positions(queue: &mut Queue) -> Vec<u32> {
        std::iter::from_fn(|| queue.next().map(|request| request.position)).collect()
    }

    #[test]
    fn starts_with_the_nearest_to_the_middle() {
        let mut queue = Queue::default();
        let mut receivers = Vec::new();
        for position in [0, 40, 52, 90] {
            let (request, receiver) = request(position);
            queue.add(request);
            receivers.push(receiver);
        }
        queue.middle = 50;
        assert_eq!(positions(&mut queue), [52, 40, 90, 0]);
    }

    #[test]
    fn forgets_withdrawn_requests() {
        let mut queue = Queue::default();
        let (first, first_receiver) = request(1);
        let (second, _second_receiver) = request(2);
        queue.add(first);
        queue.add(second);
        drop(first_receiver);
        assert_eq!(positions(&mut queue), [2]);
    }

    #[test]
    fn does_not_retry_a_failure_until_the_file_changes() {
        let mut queue = Queue::default();
        let (failed, _) = request(1);
        queue.failed.insert(failed.file);

        let (again, mut receiver) = request(1);
        queue.add(again);
        assert!(receiver.try_recv().is_err());
        assert!(positions(&mut queue).is_empty());

        let (mut changed, _receiver) = request(1);
        changed.file.size = 2;
        queue.add(changed);
        assert_eq!(positions(&mut queue), [1]);
    }
}
