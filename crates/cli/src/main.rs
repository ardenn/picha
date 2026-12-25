//! The `picha` command.

mod gui;

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Parser, Subcommand};
use picha_core::{
    ServerName,
    connection::find_connection,
    immich::Client,
    sync::{SkipReason, SyncEvent, sync},
};
use tokio::sync::mpsc::{self, Receiver};

/// A desktop companion for Immich. Without a command, opens the GUI.
#[derive(Parser)]
#[command(name = "picha", version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Upload the photos and videos in a folder that Immich doesn't have yet.
    ///
    /// The server's API key comes from the desktop's keyring, unless an environment variable named after the server is
    /// set, such as `PICHA_IMMICH_API_KEY_HOME` for `home`.
    Sync {
        /// Folder to upload, including its subfolders.
        folder: PathBuf,
        /// Name of the server to use, instead of the default one.
        #[arg(long, value_name = "NAME")]
        server: Option<ServerName>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    match Cli::parse().command {
        Some(Command::Sync { folder, server }) => run_sync(&folder, server.as_ref()).await,
        None => {
            gui::open()?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

async fn run_sync(folder: &Path, server: Option<&ServerName>) -> anyhow::Result<ExitCode> {
    let connection = find_connection(server).await?;
    let client = Client::new(&connection.address, connection.api_key.as_str())?;

    let (sender, receiver) = mpsc::channel(100);
    let (result, ()) = tokio::join!(sync(&client, folder, sender), print_events(receiver));

    let summary = result?;
    println!(
        "{} uploaded, {} skipped, {} failed",
        summary.uploaded, summary.skipped, summary.failed
    );
    Ok(if summary.failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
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

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn command_line_is_well_formed() {
        Cli::command().debug_assert();
    }
}
