//! The system's folder chooser.

use std::path::{Path, PathBuf};

use adw::prelude::*;
use relm4::{
    adw,
    gtk::{self, gio, glib},
};

/// Where a chooser starts: in this folder if it exists, or else in the home folder.
///
/// Without one, GNOME starts in the folder that was chosen last, and shows an error if that is gone, such as when a card
/// was taken out.
pub fn start_folder(preferred: Option<&Path>) -> gio::File {
    let existing = preferred.filter(|folder| folder.is_dir());
    gio::File::for_path(existing.map_or_else(glib::home_dir, Path::to_owned))
}

/// The folder with the user's cards and disks, if there are any.
pub fn mounted_cards() -> Option<PathBuf> {
    let folder = Path::new("/run/media").join(glib::user_name());
    let has_any = folder
        .read_dir()
        .is_ok_and(|mut found| found.next().is_some());
    has_any.then_some(folder)
}

/// Asks for a folder, starting in `start` if that exists. `on_chosen` isn't called if the chooser is cancelled.
pub fn choose_folder(
    title: &str,
    window: Option<&gtk::Window>,
    start: Option<&Path>,
    on_chosen: impl FnOnce(PathBuf) + 'static,
) {
    let dialog = gtk::FileDialog::builder()
        .title(title)
        .initial_folder(&start_folder(start))
        .build();
    dialog.select_folder(window, gio::Cancellable::NONE, move |result| {
        if let Ok(folder) = result
            && let Some(path) = folder.path()
        {
            on_chosen(path);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_in_the_home_folder_if_the_other_is_gone() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().to_owned();
        assert_eq!(start_folder(Some(&path)).path().unwrap(), path);

        folder.close().unwrap();
        assert_eq!(start_folder(Some(&path)).path().unwrap(), glib::home_dir());
        assert_eq!(start_folder(None).path().unwrap(), glib::home_dir());
    }
}
