//! What the window remembers between runs. Unlike the settings, nobody is expected to edit this by hand.

use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use picha_core::config::{ConfigError, load_toml, save_toml};
use serde::{Deserialize, Serialize};

/// The contents of `state.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    /// The folder chosen last. It may be gone by now, for example if it was on a card.
    pub folder: Option<PathBuf>,
}

/// Where the state is kept, usually `~/.local/state/picha/state.toml`.
pub fn default_path() -> Result<PathBuf, ConfigError> {
    let folders = ProjectDirs::from("dev", "makalila", "picha").ok_or(ConfigError::NoHomeFolder)?;
    // Only Linux has a folder for state.
    let folder = folders
        .state_dir()
        .unwrap_or_else(|| folders.data_local_dir());
    Ok(folder.join("state.toml"))
}

impl State {
    /// Reads the state at `path`. If there is no such file, nothing is remembered yet.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        load_toml(path)
    }

    /// Writes the state to `path`, creating its folder if needed.
    ///
    /// Fails if the chosen folder's path isn't valid UTF-8, which TOML requires. Any existing file is then left as
    /// it was.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        save_toml(path, self)
    }

    /// Returns the folder chosen last, if it is there at the moment.
    pub fn available_folder(self) -> Option<PathBuf> {
        self.folder.filter(|folder| folder.is_dir())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn with_folder(folder: &Path) -> State {
        State {
            folder: Some(folder.to_owned()),
        }
    }

    #[test]
    fn loads_what_it_saved() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("new/state.toml");
        let state = with_folder(Path::new("/photos/Lamu & Watamu"));

        state.save(&path).unwrap();

        assert_eq!(State::load(&path).unwrap(), state);
    }

    #[test]
    fn a_missing_file_means_nothing_is_remembered() {
        let folder = tempfile::tempdir().unwrap();
        let state = State::load(&folder.path().join("state.toml")).unwrap();
        assert_eq!(state, State::default());
    }

    #[test]
    fn a_damaged_file_is_an_error() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("state.toml");
        fs::write(&path, "folder = ").unwrap();
        let error = State::load(&path).unwrap_err();
        assert!(matches!(error, ConfigError::Invalid { .. }));
    }

    #[test]
    fn a_folder_that_is_gone_is_not_available() {
        let folder = tempfile::tempdir().unwrap();
        let state = with_folder(folder.path());
        assert_eq!(
            state.clone().available_folder().as_deref(),
            Some(folder.path())
        );

        folder.close().unwrap();
        assert_eq!(state.available_folder(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_utf8_keeps_the_previous_folder() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("state.toml");
        let previous = with_folder(Path::new("/photos"));
        previous.save(&path).unwrap();

        let not_utf8 = Path::new(OsStr::from_bytes(b"/photos/\xff"));
        let error = with_folder(not_utf8).save(&path).unwrap_err();

        assert!(matches!(error, ConfigError::Save { .. }));
        assert_eq!(State::load(&path).unwrap(), previous);
    }
}
