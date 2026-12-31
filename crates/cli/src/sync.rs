//! The `picha sync` command.

use std::{io::Write, path::PathBuf, time::Instant};

use picha_core::{
    ServerId,
    config::{self, Config},
    connection::find_connection,
    database::{Database, Withheld},
    immich::Client,
    sync::{Controls, Options, Records, SkipReason, Summary, SyncEvent, Unlocated, sync},
    transfer::Transfer,
};
use tokio::sync::mpsc::{self, Receiver};

use crate::output::{Output, note};

/// Uploads what is new in `folder`, or in the import folder if none is given.
pub async fn run(
    folder: Option<PathBuf>,
    server: Option<&ServerId>,
    is_verbose: bool,
) -> anyhow::Result<Summary> {
    let mut output = Output::new(is_verbose);
    let config = Config::load(&config::default_path()?)?;
    let folder = if let Some(folder) = folder {
        folder
    } else {
        let folder = config.import_folder()?;
        // Any other problem with the folder is reported by the sync.
        if matches!(folder.try_exists(), Ok(false)) {
            output.line(format_args!("Nothing has been imported yet"));
            output.finish()?;
            return Ok(Summary::default());
        }
        output.line(format_args!("Syncing {}", folder.display()));
        folder
    };
    let connection = find_connection(server).await?;
    let client = Client::new(&connection.address, connection.api_key.as_str())?;
    let records = Records {
        database: Database::open_default()?,
        server: connection.id,
    };

    let options = Options {
        unlocated: Unlocated::Upload,
        concurrency: config.upload.concurrency(),
        only: None,
    };
    let (sender, receiver) = mpsc::channel(100);
    let (result, ()) = tokio::join!(
        sync(
            &client,
            records,
            &folder,
            &options,
            // Ctrl+C stops the whole program instead.
            Controls::none(),
            sender
        ),
        show_events(&mut output, receiver)
    );

    let summary = result?;
    output.line(format_args!(
        "{} uploaded, {} skipped, {} failed",
        summary.uploaded, summary.skipped, summary.failed
    ));
    if summary.deleted > 0 {
        output.line(format_args!(
            "{} deleted from Immich, not uploaded again",
            summary.deleted
        ));
    }
    if summary.changed > 0 {
        output.line(format_args!(
            "{} changed after their upload, left out",
            summary.changed
        ));
    }
    output.finish()?;
    Ok(summary)
}

/// Shows events until the sync closes the channel.
async fn show_events(output: &mut Output<impl Write, impl Write>, mut events: Receiver<SyncEvent>) {
    // Every file is checked before the first one is uploaded, so these are counted separately.
    let mut checked = 0;
    let mut transfer = Transfer::default();
    while let Some(event) = events.recv().await {
        transfer.apply(&event, Instant::now());
        match event {
            SyncEvent::Found { files } => output.found(files),
            SyncEvent::Hashing { .. } => {
                checked += 1;
                output.progress_at("Checking", checked);
            }
            SyncEvent::Checked { to_upload, .. } => output.left(to_upload),
            SyncEvent::Uploading { .. } | SyncEvent::Sending { .. } => {
                let percent = transfer.done() * 100 / transfer.total().max(1);
                let time_left = transfer.time_left(Instant::now());
                output.progress_with("Uploading", &note(percent, None, time_left));
            }
            SyncEvent::Retrying { path, wait, reason } => {
                output.detail(format_args!(
                    "Trying {} again in {wait:?}: {:#}",
                    path.display(),
                    anyhow::Error::from(reason)
                ));
                output.progress("Retrying");
            }
            SyncEvent::ServerLost { reason } => {
                output.line(format_args!(
                    "Waiting for the server: {:#}",
                    anyhow::Error::from(reason)
                ));
            }
            SyncEvent::ServerBack => output.line(format_args!("The server is back")),
            SyncEvent::Interrupted { path } => {
                output.detail(format_args!("Interrupted {}", path.display()));
            }
            // The second only happens on request.
            SyncEvent::Recorded { .. } | SyncEvent::Requeued { .. } => {}
            SyncEvent::Uploaded { path } => {
                output.detail(format_args!("Uploaded {}", path.display()));
                output.file_finished();
            }
            SyncEvent::Skipped { path, reason } => {
                let reason = match reason {
                    SkipReason::AlreadyInImmich => "already in Immich",
                    SkipReason::Matched => "another version is in Immich",
                    SkipReason::Sidecar => "Immich doesn't accept sidecars",
                    SkipReason::NoLocation => "it has no location",
                    SkipReason::Withheld(Withheld::Deleted) => "it was deleted from Immich",
                    SkipReason::Withheld(Withheld::Changed) => "it was changed after its upload",
                    SkipReason::Withheld(Withheld::PassedOver) => "it was passed over before",
                    SkipReason::Withheld(Withheld::ByUser) => "you left it out",
                    SkipReason::Withheld(Withheld::Made) => {
                        "Picha made it, and you haven't included it"
                    }
                };
                output.detail(format_args!("Skipped {}: {reason}", path.display()));
                output.file_finished();
            }
            SyncEvent::Failed { error } => {
                output.failure(error);
                output.file_finished();
            }
        }
    }
}
