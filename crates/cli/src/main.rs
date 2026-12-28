//! The `picha` command.

mod gui;
mod import;
mod output;
mod server;
mod sync;
mod telemetry;

use std::{path::PathBuf, process::ExitCode};

use clap::{Parser, Subcommand};
use picha_core::ServerId;

/// A desktop companion for Immich. Without a command, opens the GUI.
#[derive(Parser)]
// Makes `picha --server test sync` an error. The option is only for the GUI there, and `sync` has its own.
#[command(name = "picha", version, args_conflicts_with_subcommands = true)]
struct Cli {
    /// ID of the server to open the GUI on, instead of the default one.
    #[arg(long, value_name = "ID")]
    server: Option<ServerId>,
    /// Have the GUI log more about what it does.
    #[arg(long)]
    debug: bool,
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
        /// Work out what would be imported, without copying anything. Add `--verbose` to list the files.
        #[arg(long)]
        dry_run: bool,
        /// List every file, and what happened to it.
        #[arg(short, long)]
        verbose: bool,
    },
    /// Upload the photos and videos in the import folder that Immich doesn't have yet.
    ///
    /// The server's API key comes from the desktop's keyring, unless an environment variable for that server is
    /// set, such as `PICHA_IMMICH_API_KEY_HOME` for `home`.
    Sync {
        /// Folder to upload instead of the import folder, including its subfolders.
        folder: Option<PathBuf>,
        /// ID of the server to use, instead of the default one.
        #[arg(long, value_name = "ID")]
        server: Option<ServerId>,
        /// List every file, and what happened to it.
        #[arg(short, long)]
        verbose: bool,
    },
    /// Show what a GoPro's sensors recorded during a video, and save where it was.
    ///
    /// All chapters of a long recording are read together, whichever of them is given. Existing files are not replaced.
    Telemetry {
        /// The video, straight from the camera.
        video: PathBuf,
        /// Save the track as GPX, for maps and for adding locations to photos.
        #[arg(long, value_name = "FILE")]
        gpx: Option<PathBuf>,
        /// Save all GPS points as CSV, for spreadsheets, including those where the camera wasn't sure where it was.
        #[arg(long, value_name = "FILE")]
        csv: Option<PathBuf>,
        /// Save the track as GeoJSON, for maps.
        #[arg(long, value_name = "FILE")]
        geojson: Option<PathBuf>,
        /// Save a copy of the video with the speed, altitude, distance and way on top, as an MP4.
        ///
        /// Only of the given chapter. The copy has no telemetry of its own.
        #[arg(long, value_name = "FILE")]
        overlay: Option<PathBuf>,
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
        Some(Command::Import {
            folder,
            dry_run,
            verbose,
        }) => Ok(exit_code(import::run(&folder, dry_run, verbose)?.failed)),
        Some(Command::Sync {
            folder,
            server,
            verbose,
        }) => {
            let summary = sync::run(folder, server.as_ref(), verbose).await?;
            Ok(exit_code(summary.failed))
        }
        Some(Command::Telemetry {
            video,
            gpx,
            csv,
            geojson,
            overlay,
        }) => {
            telemetry::run(&video, gpx.as_deref(), csv.as_deref(), geojson.as_deref())?;
            if let Some(copy) = overlay {
                telemetry::save_overlay(video, copy).await?;
            }
            Ok(ExitCode::SUCCESS)
        }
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
            gui::open(cli.server.as_ref(), cli.debug)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}

/// Lets a script tell whether every file worked.
fn exit_code(failed: usize) -> ExitCode {
    if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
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
