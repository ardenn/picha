//! The `picha sync` command.

use std::{io::Write, path::PathBuf};

use picha_core::{
    CancellationToken, ServerId,
    config::{self, Config},
    connection::find_connection,
    database::Database,
    immich::Client,
    sync::{Records, SkipReason, Summary, SyncEvent, Unlocated, sync},
};
use tokio::sync::mpsc::{self, Receiver};

use crate::output::Output;

/// Uploads what is new in `folder`, or in the import folder if none is given.
pub async fn run(
    folder: Option<PathBuf>,
    server: Option<&ServerId>,
    is_verbose: bool,
) -> anyhow::Result<Summary> {
    let mut output = Output::new(is_verbose);
    let folder = if let Some(folder) = folder {
        folder
    } else {
        let folder = Config::load(&config::default_path()?)?.import_folder()?;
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

    // Ctrl+C stops the whole program instead.
    let never_cancelled = CancellationToken::new();
    let (sender, receiver) = mpsc::channel(100);
    let (result, ()) = tokio::join!(
        sync(
            &client,
            records,
            &folder,
            Unlocated::Upload,
            &never_cancelled,
            sender
        ),
        show_events(&mut output, receiver)
    );

    let summary = result?;
    output.line(format_args!(
        "{} uploaded, {} skipped, {} failed",
        summary.uploaded, summary.skipped, summary.failed
    ));
    output.finish()?;
    Ok(summary)
}

/// Shows events until the sync closes the channel.
async fn show_events(output: &mut Output<impl Write, impl Write>, mut events: Receiver<SyncEvent>) {
    // Every file is checked before the first one is uploaded, so these are counted separately.
    let mut checked = 0;
    while let Some(event) = events.recv().await {
        match event {
            SyncEvent::Found { files } => output.found(files),
            SyncEvent::Hashing { .. } => {
                checked += 1;
                output.progress_at("Checking", checked);
            }
            SyncEvent::Checked { to_upload } => output.left(to_upload),
            SyncEvent::Uploading { .. } => output.progress("Uploading"),
            SyncEvent::Retrying { path, wait, reason } => {
                output.detail(format_args!(
                    "Trying {} again in {wait:?}: {:#}",
                    path.display(),
                    anyhow::Error::from(reason)
                ));
                output.progress("Retrying");
            }
            SyncEvent::Uploaded { path } => {
                output.detail(format_args!("Uploaded {}", path.display()));
                output.file_finished();
            }
            SyncEvent::Skipped { path, reason } => {
                let reason = match reason {
                    SkipReason::AlreadyInImmich => "already in Immich",
                    SkipReason::Sidecar => "Immich doesn't accept sidecars",
                    SkipReason::NoLocation => "it has no location",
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
