//! The Picha GUI.

mod add_source;
mod all_tags;
mod app;
mod compare;
mod details;
mod file_set;
mod filter_menu;
mod folder_chooser;
mod geotag;
mod history;
mod job_row;
mod kinds;
mod library;
mod log;
mod menu;
mod preferences;
mod progress;
mod relatives;
mod report;
mod review_changes;
mod server_form;
mod shift_time;
mod source_files;
mod source_page;
mod sources;
mod specials;
mod thumbnails;
mod time_zones;
mod toast;
mod viewer;
mod window_size;

use std::path::PathBuf;

use adw::{
    gio::{self, ApplicationFlags},
    prelude::*,
};
use clap::Parser;
use picha_core::{ServerId, folders::APP_ID};
use relm4::{RelmApp, adw};

use crate::app::{App, Start};

/// Where the icons in `picha.gresource.xml` are.
const RESOURCES: &str = "/dev/makalila/Picha";

/// The Picha GUI.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// ID of the server to use, instead of the default one.
    #[arg(long, value_name = "ID")]
    server: Option<ServerId>,
    /// GPX files to add locations to photos with.
    #[arg(value_name = "GPX")]
    tracks: Vec<PathBuf>,
    /// Log more about what Picha does.
    #[arg(long)]
    debug: bool,
}

fn main() {
    let args = Args::parse();
    // An open window may be using another server, so giving a server always opens a new one.
    let flags = if args.server.is_some() {
        ApplicationFlags::NON_UNIQUE
    } else if show_open_window(&args.tracks) {
        return;
    } else {
        ApplicationFlags::HANDLES_OPEN
    };
    log::start(args.debug);
    // Starts GStreamer, which has to come before any video.
    clapper_player::init().expect("GStreamer should start");
    gio::resources_register_include!("picha.gresource").expect("the resources should be valid");
    let app = adw::Application::new(Some(APP_ID), flags);
    // GTK would guess it from the ID, which is another one in debug builds.
    app.set_resource_base_path(Some(RESOURCES));
    // Sent when Picha is opened again.
    app.connect_activate(|app| {
        if let Some(window) = app.active_window() {
            window.present();
        }
    });
    // Sent by another Picha that was started with files.
    app.connect_open(|app, files, _hint| {
        let tracks = files.iter().filter_map(FileExt::path).collect();
        toast::WINDOW.send(app::Input::OpenTracks(tracks));
        app.activate();
    });
    RelmApp::from_app(app)
        // The arguments are already handled, and GTK would reject `--server`.
        .with_args(Vec::new())
        .with_broker(&toast::WINDOW)
        .run::<App>(Start {
            server: args.server,
            tracks: args.tracks,
        });
}

/// Brings the window of a Picha that is already open to the front, and has it open these files. Returns whether there was
/// one.
///
/// GTK does this by itself, but Relm4 0.11 then never lets the second program exit.
fn show_open_window(tracks: &[PathBuf]) -> bool {
    // With the first flag, registering fails if the application isn't already running.
    let flags = ApplicationFlags::IS_LAUNCHER | ApplicationFlags::HANDLES_OPEN;
    let running = gio::Application::new(Some(APP_ID), flags);
    let is_registered = running.register(gio::Cancellable::NONE).is_ok();
    // It also succeeds when there is no message bus to ask.
    if !is_registered || !running.is_remote() {
        return false;
    }
    if tracks.is_empty() {
        running.activate();
    } else {
        // Makes the paths absolute, as the other Picha may have been started from another folder.
        let files: Vec<_> = tracks.iter().map(gio::File::for_path).collect();
        running.open(&files, "");
    }
    // The request is sent in the background, so exiting straight away could lose it.
    if let Some(connection) = running.dbus_connection() {
        let _ = connection.flush_sync(gio::Cancellable::NONE);
    }
    true
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn command_line_is_well_formed() {
        Args::command().debug_assert();
    }
}
