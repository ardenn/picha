//! The `picha sync` command.

use std::path::PathBuf;

use picha_core::{
    CancellationToken, ServerId,
    config::{self, Config},
    connection::find_connection,
    immich::Client,
    sync::{SkipReason, Summary, SyncEvent, sync},
};
use tokio::sync::mpsc::{self, Receiver};

/// Uploads what is new in `folder`, or in the import folder if none is given, printing progress.
pub async fn run(folder: Option<PathBuf>, server: Option<&ServerId>) -> anyhow::Result<Summary> {
    let folder = if let Some(folder) = folder {
        folder
    } else {
        let folder = Config::load(&config::default_path()?)?.import_folder()?;
        // Any other problem with the folder is reported by the sync.
        if matches!(folder.try_exists(), Ok(false)) {
            println!("Nothing has been imported yet");
            return Ok(Summary::default());
        }
        println!("Syncing {}", folder.display());
        folder
    };
    let connection = find_connection(server).await?;
    let client = Client::new(&connection.address, connection.api_key.as_str())?;

    // Ctrl+C stops the whole program instead.
    let never_cancelled = CancellationToken::new();
    let (sender, receiver) = mpsc::channel(100);
    let (result, ()) = tokio::join!(
        sync(&client, &folder, &never_cancelled, sender),
        print_events(receiver)
    );

    let summary = result?;
    println!(
        "{} uploaded, {} skipped, {} failed",
        summary.uploaded, summary.skipped, summary.failed
    );
    Ok(summary)
}

/// Prints events until the sync closes the channel.
async fn print_events(mut events: Receiver<SyncEvent>) {
    while let Some(event) = events.recv().await {
        match event {
            SyncEvent::Found { files } => println!("Checking {files} files"),
            SyncEvent::Uploading { path } => println!("Uploading {}", path.display()),
            SyncEvent::Skipped {
                path,
                reason: SkipReason::Sidecar,
            } => println!("Skipping sidecar {}", path.display()),
            // `{:#}` includes the underlying causes.
            SyncEvent::Failed { error } => eprintln!("Failed: {:#}", anyhow::Error::from(error)),
            // Too many to list one by one; the summary counts them.
            SyncEvent::Skipped {
                reason: SkipReason::AlreadyInImmich,
                ..
            }
            | SyncEvent::Hashing { .. }
            | SyncEvent::Uploaded { .. } => {}
        }
    }
}
