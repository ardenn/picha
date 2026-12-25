//! The `picha` command.

mod gui;

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Parser, Subcommand};
use picha_core::{
    connection::{SERVER_VARIABLE, find_connection},
    immich::{Client, Url, parse_address},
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
    /// Uses the saved server and API key. To use others, set the `PICHA_IMMICH_API_KEY` environment variable, and give
    /// the server with `--server` or `PICHA_IMMICH_URL`.
    Sync {
        /// Folder to upload, including its subfolders.
        folder: PathBuf,
        /// Address of the Immich server, such as `https://photos.example.com`.
        #[arg(long, env = SERVER_VARIABLE, value_parser = parse_address)]
        server: Option<Url>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    match Cli::parse().command {
        Some(Command::Sync { folder, server }) => run_sync(&folder, server).await,
        None => {
            gui::open()?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

async fn run_sync(folder: &Path, server: Option<Url>) -> anyhow::Result<ExitCode> {
    let connection = find_connection(server).await?;
    let client = Client::new(&connection.server, connection.api_key.as_str())?;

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
