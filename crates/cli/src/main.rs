//! The `picha` command.

use std::{
    env,
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::Context;
use clap::{Parser, Subcommand};
use picha_core::{
    immich::{Client, Url},
    sync::{SkipReason, SyncEvent, sync},
};
use tokio::sync::mpsc::{self, Receiver};

/// A desktop companion for Immich.
#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Upload the photos and videos in a folder that Immich doesn't have yet.
    ///
    /// The API key is read from the `IMMICH_API_KEY` environment variable.
    Sync {
        /// Folder to upload, including its subfolders.
        folder: PathBuf,
        /// Address of the Immich server, such as `https://photos.example.com`.
        #[arg(long, env = "IMMICH_URL", value_parser = parse_server)]
        server: Url,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    match Cli::parse().command {
        Command::Sync { folder, server } => run_sync(&folder, &server).await,
    }
}

async fn run_sync(folder: &Path, server: &Url) -> anyhow::Result<ExitCode> {
    // Not a command-line option, because other users of the computer can see those.
    let api_key = env::var("IMMICH_API_KEY").context("could not read IMMICH_API_KEY")?;
    let client = Client::new(server, &api_key)?;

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

/// Accepts only web addresses. `localhost:2283` would otherwise be read as an address of type `localhost`.
fn parse_server(address: &str) -> Result<Url, String> {
    match address.parse::<Url>() {
        Ok(url) if matches!(url.scheme(), "http" | "https") => Ok(url),
        Ok(_) => Err("the address must start with http:// or https://".to_owned()),
        Err(error) => Err(error.to_string()),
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

    #[test]
    fn accepts_only_web_addresses() {
        assert!(parse_server("http://localhost:2283").is_ok());
        assert!(parse_server("https://photos.example.com").is_ok());
        assert!(parse_server("localhost:2283").is_err());
        assert!(parse_server("photos.example.com").is_err());
    }
}
