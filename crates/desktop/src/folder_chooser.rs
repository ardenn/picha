//! The system's folder chooser.

use std::path::PathBuf;

use adw::prelude::*;
use relm4::{adw, gtk};

/// Asks for a folder. `on_chosen` isn't called if the chooser is cancelled.
pub fn choose_folder(
    title: &str,
    window: Option<&gtk::Window>,
    on_chosen: impl FnOnce(PathBuf) + 'static,
) {
    let dialog = gtk::FileDialog::builder().title(title).build();
    dialog.select_folder(window, gtk::gio::Cancellable::NONE, move |result| {
        if let Ok(folder) = result
            && let Some(path) = folder.path()
        {
            on_chosen(path);
        }
    });
}
