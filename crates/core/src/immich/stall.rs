//! Noticing uploads that have stopped moving.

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
    /// Holds no value: receivers only see that something was sent, or that this was dropped.
    moved_sender: watch::Sender<()>,
}

impl WatchedFile {
    pub fn new(file: File) -> (Self, watch::Receiver<()>) {
        let (moved_sender, moved_receiver) = watch::channel(());
        (Self { file, moved_sender }, moved_receiver)
    }
}

impl AsyncRead for WatchedFile {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let result = Pin::new(&mut self.file).poll_read(context, buffer);
        if result.is_ready() {
            self.moved_sender.send_replace(());
        }
        result
    }
}

/// Waits until an upload has stalled, and returns the error to report. `moved_receiver` comes from its [`WatchedFile`],
/// which has to be dropped once it has been read.
pub(super) async fn stalled(
    mut moved_receiver: watch::Receiver<()>,
    patience: Patience,
) -> ImmichError {
    loop {
        match timeout(patience.sending, moved_receiver.changed()).await {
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
