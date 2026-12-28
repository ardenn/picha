//! Following how much of an upload has been sent, and noticing if it has stopped moving.

use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use tokio::{
    fs::File,
    io::{AsyncRead, ReadBuf},
    sync::watch,
    time::{sleep, timeout},
};

use super::ImmichError;

/// How long to wait before giving up on an upload.
#[derive(Debug, Clone, Copy)]
pub(super) struct Patience {
    /// While the file is being sent, since any of it last moved.
    pub sending: Duration,
    /// For the answer, once the whole file is sent. Longer, as the server or a proxy may still be saving it.
    pub answer: Duration,
}

/// A file that is being uploaded. It is only read as fast as the network takes it, so reads show that it is moving.
pub(super) struct WatchedFile {
    file: File,
    /// How many bytes were read so far. Receivers also see when this is dropped.
    sent_sender: watch::Sender<u64>,
}

impl WatchedFile {
    pub fn new(file: File, sent_sender: watch::Sender<u64>) -> Self {
        Self { file, sent_sender }
    }
}

impl AsyncRead for WatchedFile {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        let result = Pin::new(&mut self.file).poll_read(context, buffer);
        if result.is_ready() {
            let read = buffer.filled().len() - before;
            // Lossless, as a `usize` has at most 64 bits. This also notifies the receivers.
            self.sent_sender.send_modify(|sent| *sent += read as u64);
        }
        result
    }
}

/// Waits until an upload has stalled, and returns the error to report. `sent_receiver` belongs to its [`WatchedFile`], which
/// has to be dropped once it has been read.
pub(super) async fn stalled(
    mut sent_receiver: watch::Receiver<u64>,
    patience: Patience,
) -> ImmichError {
    loop {
        match timeout(patience.sending, sent_receiver.changed()).await {
            Ok(Ok(())) => {}
            // The file was dropped, so all of it has been sent.
            Ok(Err(_)) => {
                sleep(patience.answer).await;
                return ImmichError::NoAnswer;
            }
            Err(_) => return ImmichError::Stalled,
        }
    }
}
