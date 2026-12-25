//! Settings kept in a file between runs. The API key is not one of them, as the file isn't encrypted.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::ServerName;

/// The contents of `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
// A misspelt setting is an error, rather than being ignored without a word.
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The server to use unless another is asked for. The first server added becomes the default.
    pub default: Option<ServerName>,
    pub servers: BTreeMap<ServerName, ServerConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// Address of the Immich server.
    pub url: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("there is no home folder to keep the settings in")]
    NoHomeFolder,
    #[error("could not read {}", path.display())]
    Read { path: PathBuf, source: io::Error },
    #[error("{} is not valid", path.display())]
    Invalid {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("could not save {}", path.display())]
    Save { path: PathBuf, source: io::Error },
}

#[derive(Debug, thiserror::Error)]
#[error("there is no server called `{name}`; the servers set up are: {}", if known.is_empty() { "none" } else { known })]
pub struct UnknownServer {
    name: ServerName,
    known: String,
}

/// Where the settings are kept, usually `~/.config/picha/config.toml`.
///
/// # Errors
///
/// Returns an error if the user has no home folder.
pub fn default_path() -> Result<PathBuf, ConfigError> {
    let folders = ProjectDirs::from("dev", "makalila", "picha").ok_or(ConfigError::NoHomeFolder)?;
    Ok(folders.config_dir().join("config.toml"))
}

impl Config {
    /// Reads the settings at `path`. If there is no such file, nothing has been set yet.
    ///
    /// # Errors
    ///
    /// Returns an error if the file can't be read or isn't valid.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(source) => {
                let path = path.to_owned();
                return Err(ConfigError::Read { path, source });
            }
        };
        toml::from_str(&text).map_err(|source| ConfigError::Invalid {
            path: path.to_owned(),
            source,
        })
    }

    /// Returns the server called `name`.
    ///
    /// # Errors
    ///
    /// Returns an error that lists the known servers if there is no such server.
    pub fn server(&self, name: &ServerName) -> Result<&ServerConfig, UnknownServer> {
        self.servers.get(name).ok_or_else(|| {
            let names: Vec<_> = self.servers.keys().map(ToString::to_string).collect();
            UnknownServer {
                name: name.clone(),
                known: names.join(", "),
            }
        })
    }

    /// Writes the settings to `path`, creating its folder if needed. Comments in an existing file are lost.
    ///
    /// # Errors
    ///
    /// Returns an error if the file can't be written. Any existing file is then left as it was.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        toml::to_string_pretty(self)
            .map_err(io::Error::other)
            .and_then(|text| replace_file(path, &text))
            .map_err(|source| ConfigError::Save {
                path: path.to_owned(),
                source,
            })
    }
}

/// Writes a complete new file, then swaps it into place, so that a crash can't leave a half-written one.
fn replace_file(path: &Path, text: &str) -> io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder)?;
    // In the same folder, because a file can't be swapped into place from another disk.
    let mut file = NamedTempFile::new_in(folder)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::error::Error;

    use tempfile::TempDir;

    use super::*;

    fn config_file(text: &str) -> (TempDir, PathBuf) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("config.toml");
        fs::write(&path, text).unwrap();
        (folder, path)
    }

    /// Settings with one server, `home`, which is the default.
    fn with_url(url: &str) -> Config {
        let home: ServerName = "home".parse().unwrap();
        let server = ServerConfig {
            url: url.to_owned(),
        };
        Config {
            default: Some(home.clone()),
            servers: BTreeMap::from([(home, server)]),
        }
    }

    #[test]
    fn a_missing_file_means_nothing_is_set() {
        let folder = tempfile::tempdir().unwrap();
        let config = Config::load(&folder.path().join("config.toml")).unwrap();
        assert_eq!(config, Config::default());
    }

    #[test]
    fn reads_a_file_written_by_hand() {
        let (_folder, path) = config_file(
            "# Mine\ndefault = 'home'\n[servers.home]\nurl = 'https://photos.example.com'\n",
        );
        let config = Config::load(&path).unwrap();
        assert_eq!(config, with_url("https://photos.example.com"));
    }

    #[test]
    fn missing_settings_are_left_unset() {
        for text in ["", "[servers]\n"] {
            let (_folder, path) = config_file(text);
            assert_eq!(Config::load(&path).unwrap(), Config::default());
        }
    }

    #[test]
    fn loads_what_it_saved() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("new/folder/config.toml");

        with_url("http://old").save(&path).unwrap();
        with_url("http://new").save(&path).unwrap();

        assert_eq!(Config::load(&path).unwrap(), with_url("http://new"));
        let files = fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(files, 1, "temporary files should not be left behind");
    }

    #[test]
    fn saves_when_nothing_is_set() {
        let (_folder, path) = config_file("");
        Config::default().save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), Config::default());
    }

    #[test]
    fn points_out_a_misspelt_setting() {
        let (_folder, path) = config_file("[servers.home]\nadress = 'http://host'\n");
        let error = Config::load(&path).unwrap_err();
        let cause = error.source().unwrap().to_string();
        assert!(cause.contains("adress"), "{cause}");
    }

    #[test]
    fn rejects_a_server_name_that_is_not_allowed() {
        let (_folder, path) = config_file("[servers.Home]\nurl = 'http://host'\n");
        let error = Config::load(&path).unwrap_err();
        let cause = error.source().unwrap().to_string();
        assert!(cause.contains("`Home` can't be a server name"), "{cause}");
    }
}
