//! The Picha GUI.

mod add_source;
mod all_tags;
mod app;
mod details;
mod file_set;
mod folder_chooser;
mod geotag;
mod history;
mod job_row;
mod kinds;
mod library;
mod log;
mod preferences;
mod progress;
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

use adw::{
    gio::{self, ApplicationFlags},
    prelude::*,
};
use clap::Parser;
use picha_core::ServerId;
use relm4::{RelmApp, adw};

use crate::app::App;

const APP_ID: &str = "dev.makalila.Picha";

/// The Picha GUI.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// ID of the server to use, instead of the default one.
    #[arg(long, value_name = "ID")]
    server: Option<ServerId>,
    /// Log more about what Picha does.
    #[arg(long)]
    debug: bool,
}

fn main() {
    let args = Args::parse();
    // An open window may be using another server, so giving a server always opens a new one.
    let flags = if args.server.is_some() {
        ApplicationFlags::NON_UNIQUE
    } else if show_open_window() {
        return;
    } else {
        ApplicationFlags::default()
    };
    log::start(args.debug);
    // Starts GStreamer, which has to come before any video.
    clapper_player::init().expect("GStreamer should start");
    gio::resources_register_include!("picha.gresource").expect("the resources should be valid");
    let app = adw::Application::new(Some(APP_ID), flags);
    // Sent when Picha is opened again.
    app.connect_activate(|app| {
        if let Some(window) = app.active_window() {
            window.present();
        }
    });
    RelmApp::from_app(app)
        // The arguments are already handled, and GTK would reject `--server`.
        .with_args(Vec::new())
        .with_broker(&toast::WINDOW)
        .run::<App>(args.server);
}

/// Brings the window of a Picha that is already open to the front. Returns whether there was one.
///
/// GTK does this by itself, but Relm4 0.11 then never lets the second program exit.
fn show_open_window() -> bool {
    // With this flag, registering fails if the application isn't already running.
    let running = gio::Application::new(Some(APP_ID), ApplicationFlags::IS_LAUNCHER);
    let is_registered = running.register(gio::Cancellable::NONE).is_ok();
    // It also succeeds when there is no message bus to ask.
    if !is_registered || !running.is_remote() {
        return false;
    }
    running.activate();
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
