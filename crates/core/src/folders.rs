//! What Picha is called on this computer, which decides where its settings, database, thumbnails, log and API keys are.

use directories::ProjectDirs;

/// Whether this is a debug build. Those keep everything apart from an installed Picha, so that test files don't get mixed
/// up with real photos.
pub const IS_DEV: bool = cfg!(debug_assertions);

/// The ID of the application on the desktop and in the keyring.
pub const APP_ID: &str = if IS_DEV {
    "dev.makalila.Picha.Devel"
} else {
    "dev.makalila.Picha"
};

/// The name of each folder that Picha keeps something in, such as `~/.config/picha`.
pub const NAME: &str = if IS_DEV { "picha-dev" } else { "picha" };

/// Where the import folder is within the user's pictures folder, unless another one is set.
pub(crate) const IMPORTS: &str = if IS_DEV { "Picha Dev/Picha" } else { "Picha" };

/// Finds the folders for settings, data and so on. `None` if the user has no home folder.
#[must_use]
pub fn project() -> Option<ProjectDirs> {
    ProjectDirs::from("dev", "makalila", NAME)
}
