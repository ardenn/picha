//! Remembering the size of the window from one start to the next. Its position can't be, as Wayland doesn't tell.

use std::path::{Path, PathBuf};

use anyhow::Context;
use picha_core::folders;
use relm4::{
    adw::{self, prelude::*},
    gtk::glib,
};
use tracing::warn;

const GROUP: &str = "Window";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WindowSize {
    /// Without being maximised, so that the window can go back to it.
    width: i32,
    height: i32,
    is_maximized: bool,
}

/// Gives the window the size that was saved last, if there is one.
pub fn restore(window: &adw::ApplicationWindow) {
    let Some(size) = path().ok().and_then(|path| WindowSize::load(&path)) else {
        return;
    };
    window.set_default_size(size.width, size.height);
    window.set_maximized(size.is_maximized);
}

/// Saves the size of the window. A failure is only logged, as nobody would keep a window open for it.
pub fn save(window: &adw::ApplicationWindow) {
    // GTK keeps the default size up to date, except while the window is maximised or fills the screen.
    let (width, height) = window.default_size();
    let size = WindowSize {
        width,
        height,
        is_maximized: window.is_maximized(),
    };
    if let Err(error) = path().and_then(|path| size.save(&path)) {
        warn!("could not save the size of the window: {error:#}");
    }
}

/// Usually `~/.local/state/picha/window.ini`.
fn path() -> anyhow::Result<PathBuf> {
    let folders = folders::project().context("there is no home folder")?;
    let folder = folders
        .state_dir()
        .context("there is no folder for it on this system")?;
    Ok(folder.join("window.ini"))
}

impl WindowSize {
    /// Returns `None` if there is no file, or if it makes no sense.
    fn load(path: &Path) -> Option<Self> {
        let file = glib::KeyFile::new();
        file.load_from_file(path, glib::KeyFileFlags::NONE).ok()?;
        let length = |key| file.integer(GROUP, key).ok().filter(|length| *length > 0);
        Some(Self {
            width: length("width")?,
            height: length("height")?,
            is_maximized: file.boolean(GROUP, "maximized").unwrap_or(false),
        })
    }

    fn save(self, path: &Path) -> anyhow::Result<()> {
        let file = glib::KeyFile::new();
        file.set_integer(GROUP, "width", self.width);
        file.set_integer(GROUP, "height", self.height);
        file.set_boolean(GROUP, "maximized", self.is_maximized);
        let folder = path.parent().context("the file should be in a folder")?;
        std::fs::create_dir_all(folder)?;
        Ok(file.save_to_file(path)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_what_it_saved() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("new/window.ini");
        assert_eq!(WindowSize::load(&path), None);
        let size = WindowSize {
            width: 1400,
            height: 900,
            is_maximized: true,
        };
        size.save(&path).unwrap();
        assert_eq!(WindowSize::load(&path), Some(size));
    }

    #[test]
    fn ignores_a_size_that_makes_no_sense() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("window.ini");
        for text in [
            "",
            "[Window]\nwidth=0\nheight=900\n",
            "[Window]\nwidth=900\n",
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(WindowSize::load(&path), None, "{text}");
        }
    }
}
