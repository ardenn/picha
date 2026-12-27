//! The `picha` command.

mod gui;
mod import;
mod server;

use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Parser, Subcommand};
use picha_core::{
    ServerId,
    connection::find_connection,
    immich::Client,
    sync::{SkipReason, SyncEvent, sync},
};
use tokio::sync::mpsc::{self, Receiver};

/// A desktop companion for Immich. Without a command, opens the GUI.
#[derive(Parser)]
// Makes `picha --server test sync` an error. The option is only for the GUI there, and `sync` has its own.
#[command(name = "picha", version, args_conflicts_with_subcommands = true)]
struct Cli {
    /// ID of the server to open the GUI on, instead of the default one.
    #[arg(long, value_name = "ID")]
    server: Option<ServerId>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Copy the new photos and videos in a folder into the import folder, ready to sync.
    ///
    /// The folder can be a camera card or any other folder. Files that were imported before are skipped, even if they
    /// have since been deleted from the import folder. Files on the same disk are linked, which takes no extra space.
    Import {
        /// Folder to import from, including its subfolders.
        folder: PathBuf,
    },
    /// Upload the photos and videos in a folder that Immich doesn't have yet.
    ///
    /// The server's API key comes from the desktop's keyring, unless an environment variable for that server is
    /// set, such as `PICHA_IMMICH_API_KEY_HOME` for `home`.
    Sync {
        /// Folder to upload, including its subfolders.
        folder: PathBuf,
        /// ID of the server to use, instead of the default one.
        #[arg(long, value_name = "ID")]
        server: Option<ServerId>,
    },
    /// Set up the Immich servers to use.
    #[command(subcommand)]
    Server(ServerCommand),
}

#[derive(Subcommand)]
enum ServerCommand {
    /// Add a server, and save its API key in the desktop's keyring.
    ///
    /// Asks for a name, an ID to use in commands, the address and the key, and saves them once Immich has accepted them.
    /// The first server added becomes the default. If the server's own environment variable is set, such as `PICHA_IMMICH_API_KEY_HOME` for `home`, that
    /// key is used and is not saved.
    Add,
    /// List the servers.
    List,
    /// Change a server's name, address or API key. Its ID stays the same.
    ///
    /// Asks for each again, keeping what is left blank, and saves them once Immich has accepted them.
    Edit { id: ServerId },
    /// Choose the server to use when none is given.
    Default { id: ServerId },
    /// Remove a server, and delete its API key from the keyring.
    Remove { id: ServerId },
    /// Check the connection to a server, and show whose API key is used.
    Status {
        /// ID of the server, instead of the default one.
        id: Option<ServerId>,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Import { folder }) => Ok(exit_code(import::run(&folder)?.failed)),
        Some(Command::Sync { folder, server }) => run_sync(&folder, server.as_ref()).await,
        Some(Command::Server(command)) => {
            match command {
                ServerCommand::Add => server::add().await?,
                ServerCommand::List => server::list()?,
                ServerCommand::Edit { id } => server::edit(id).await?,
                ServerCommand::Default { id } => server::set_default(&id)?,
                ServerCommand::Remove { id } => server::remove(&id).await?,
                ServerCommand::Status { id } => server::show_status(id.as_ref()).await?,
            }
            Ok(ExitCode::SUCCESS)
        }
        None => {
            gui::open(cli.server.as_ref())?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

async fn run_sync(folder: &Path, server: Option<&ServerId>) -> anyhow::Result<ExitCode> {
    let connection = find_connection(server).await?;
    let client = Client::new(&connection.address, connection.api_key.as_str())?;

    let (sender, receiver) = mpsc::channel(100);
    let (result, ()) = tokio::join!(sync(&client, folder, sender), print_events(receiver));

    let summary = result?;
    println!(
        "{} uploaded, {} skipped, {} failed",
        summary.uploaded, summary.skipped, summary.failed
    );
    Ok(exit_code(summary.failed))
}

/// Lets a script tell whether every file worked.
fn exit_code(failed: usize) -> ExitCode {
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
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
