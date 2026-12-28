//! Settings kept in a file between runs. The API key is not one of them, as the file isn't encrypted.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, ErrorKind, Write},
    num::NonZeroUsize,
    path::{Path, PathBuf},
};

use directories::UserDirs;
use jiff::{SignedDuration, tz::TimeZone};
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::{ServerId, folders, geotag::MatchOptions};

/// The contents of `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
// A misspelt setting is an error, rather than being ignored without a word.
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// The server to use unless another is asked for. The first server added becomes the default.
    pub default: Option<ServerId>,
    pub servers: BTreeMap<ServerId, ServerConfig>,
    #[serde(skip_serializing_if = "UploadConfig::is_default")]
    pub upload: UploadConfig,
    #[serde(skip_serializing_if = "ImportConfig::is_default")]
    pub import: ImportConfig,
    #[serde(skip_serializing_if = "GeotagConfig::is_default")]
    pub geotag: GeotagConfig,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cameras: Vec<CameraConfig>,
}

/// What was learned about a camera.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraConfig {
    /// Its model, as it writes that in its photos.
    pub id: String,
    /// What to add to its time to get the right one, so negative if its clock is fast.
    pub clock_offset_secs: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ImportConfig {
    /// As written in the file, so it may start with `~`. [`Config::import_folder`] returns the real one.
    pub folder: Option<PathBuf>,
}

impl ImportConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// The most files that can be uploaded at once.
pub const MAX_CONCURRENCY: u8 = 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UploadConfig {
    /// How many files to upload at once, as written in the file. [`Self::concurrency`] keeps it within limits.
    pub concurrency: u8,
    /// Whether to keep the computer from going to sleep by itself during an upload.
    pub keep_awake: bool,
}

impl Default for UploadConfig {
    fn default() -> Self {
        Self {
            concurrency: 3,
            keep_awake: true,
        }
    }
}

impl UploadConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// How many files to upload at once, from 1 to [`MAX_CONCURRENCY`].
    #[must_use]
    pub fn concurrency(&self) -> NonZeroUsize {
        let concurrency = self.concurrency.min(MAX_CONCURRENCY);
        NonZeroUsize::new(concurrency.into()).unwrap_or(NonZeroUsize::MIN)
    }
}

/// How to find out where photos were taken.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct GeotagConfig {
    /// Folders with GPX files, as written in the file. [`Config::track_folders`] returns the real ones.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gpx_dirs: Vec<PathBuf>,
    /// See [`MatchOptions::exact_window`].
    pub exact_window_secs: u32,
    /// See [`MatchOptions::max_gap`].
    pub max_interpolation_secs: u32,
    /// Where cameras that don't record a time zone are, such as `Africa/Nairobi`. Unless it is set, that is the time
    /// zone of this computer.
    pub default_timezone: Option<String>,
}

impl Default for GeotagConfig {
    fn default() -> Self {
        Self {
            gpx_dirs: Vec::new(),
            exact_window_secs: 10,
            max_interpolation_secs: 120,
            default_timezone: None,
        }
    }
}

impl GeotagConfig {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }

    #[must_use]
    pub fn match_options(&self) -> MatchOptions {
        MatchOptions {
            exact_window: SignedDuration::from_secs(self.exact_window_secs.into()),
            max_gap: SignedDuration::from_secs(self.max_interpolation_secs.into()),
            ..MatchOptions::default()
        }
    }

    /// The time zone to use when a camera doesn't record one. One that doesn't exist counts as not set.
    #[must_use]
    pub fn time_zone(&self) -> TimeZone {
        self.default_timezone
            .as_ref()
            .and_then(|name| TimeZone::get(name).ok())
            .unwrap_or_else(TimeZone::system)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    /// What the server is called on screen. Can be anything, and can change.
    pub name: String,
    /// Address of the Immich server.
    pub url: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("you have no home folder, which is where Picha keeps its settings and photos")]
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
    #[error("the import folder `{}` must be a full path, or start with `~/`", .0.display())]
    ImportFolder(PathBuf),
}

#[derive(Debug, thiserror::Error)]
#[error("there is no server with the ID `{id}`; the IDs set up are: {}", if known.is_empty() { "none" } else { known })]
pub struct UnknownServer {
    id: ServerId,
    known: String,
}

/// Where the settings are kept, usually `~/.config/picha/config.toml`.
///
/// # Errors
///
/// Returns an error if the user has no home folder.
pub fn default_path() -> Result<PathBuf, ConfigError> {
    let folders = folders::project().ok_or(ConfigError::NoHomeFolder)?;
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

    /// Returns the server with this ID.
    ///
    /// # Errors
    ///
    /// Returns an error that lists the known servers if there is no such server.
    pub fn server(&self, id: &ServerId) -> Result<&ServerConfig, UnknownServer> {
        self.servers.get(id).ok_or_else(|| {
            let ids: Vec<_> = self.servers.keys().map(ToString::to_string).collect();
            UnknownServer {
                id: id.clone(),
                known: ids.join(", "),
            }
        })
    }

    /// What to add to the time of this camera to get the right one, if that was saved.
    #[must_use]
    pub fn clock_offset(&self, camera: &str) -> Option<i64> {
        let camera = self.cameras.iter().find(|known| known.id == camera)?;
        Some(camera.clock_offset_secs)
    }

    pub fn set_clock_offset(&mut self, camera: &str, seconds: i64) {
        self.cameras.retain(|known| known.id != camera);
        self.cameras.push(CameraConfig {
            id: camera.to_owned(),
            clock_offset_secs: seconds,
        });
    }

    /// Returns the folder that files are imported into, which may not exist yet. Unless it is set, this is `Picha` in
    /// the user's pictures folder, or `Picha Dev/Picha` in debug builds.
    ///
    /// # Errors
    ///
    /// Returns an error if the user has no home folder, or if the folder is set to a relative path.
    pub fn import_folder(&self) -> Result<PathBuf, ConfigError> {
        let folders = UserDirs::new().ok_or(ConfigError::NoHomeFolder)?;
        let home = folders.home_dir();
        let Some(folder) = &self.import.folder else {
            let pictures = folders
                .picture_dir()
                .map_or_else(|| home.join("Pictures"), Path::to_owned);
            return Ok(pictures.join(folders::IMPORTS));
        };
        let folder = expand_home(folder, home);
        if folder.is_relative() {
            return Err(ConfigError::ImportFolder(folder));
        }
        Ok(folder)
    }

    /// Returns the folders to look for GPX files in, some of which may not exist.
    ///
    /// # Errors
    ///
    /// Returns an error if the user has no home folder.
    pub fn track_folders(&self) -> Result<Vec<PathBuf>, ConfigError> {
        let folders = UserDirs::new().ok_or(ConfigError::NoHomeFolder)?;
        let expand = |folder: &PathBuf| expand_home(folder, folders.home_dir());
        Ok(self.geotag.gpx_dirs.iter().map(expand).collect())
    }

    /// Makes an ID from a new server's name, adding a number if it is taken.
    #[must_use]
    pub fn suggest_id(&self, name: &str) -> ServerId {
        let first = ServerId::from_name(name);
        let mut id = first.clone();
        let mut number = 2;
        while self.servers.contains_key(&id) {
            id = ServerId::from_name(&format!("{first}-{number}"));
            number += 1;
        }
        id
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

/// Replaces a leading `~`, which only a shell understands, with the home folder.
fn expand_home(folder: &Path, home: &Path) -> PathBuf {
    match folder.strip_prefix("~") {
        Ok(rest) => home.join(rest),
        Err(_) => folder.to_owned(),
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
        let home: ServerId = "home".parse().unwrap();
        let server = ServerConfig {
            name: "Home".to_owned(),
            url: url.to_owned(),
        };
        Config {
            default: Some(home.clone()),
            servers: BTreeMap::from([(home, server)]),
            upload: UploadConfig::default(),
            import: ImportConfig::default(),
            geotag: GeotagConfig::default(),
            cameras: Vec::new(),
        }
    }

    #[test]
    fn a_missing_file_means_nothing_is_set() {
        let folder = tempfile::tempdir().unwrap();
        let config = Config::load(&folder.path().join("config.toml")).unwrap();
        assert_eq!(config, Config::default());
    }

    #[test]
    fn settings_for_geotagging_can_be_left_out() {
        let (_folder, path) =
            config_file("[geotag]\ngpx_dirs = ['~/Tracks']\ndefault_timezone = 'Africa/Nairobi'\n");
        let config = Config::load(&path).unwrap();
        assert_eq!(config.geotag.match_options(), MatchOptions::default());
        assert_eq!(
            config.geotag.time_zone().iana_name(),
            Some("Africa/Nairobi")
        );
        let folders = config.track_folders().unwrap();
        assert!(folders[0].is_absolute() && folders[0].ends_with("Tracks"));
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);

        let wrong = GeotagConfig {
            default_timezone: Some("Nowhere".to_owned()),
            ..GeotagConfig::default()
        };
        assert_eq!(wrong.time_zone(), TimeZone::system());
    }

    #[test]
    fn reads_a_file_written_by_hand() {
        let (_folder, path) = config_file(
            "# Mine\ndefault = 'home'\n[servers.home]\nname = 'Home'\nurl = 'https://photos.example.com'\n",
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
    fn keeps_the_number_of_uploads_within_limits() {
        for (written, expected) in [(0, 1), (4, 4), (200, 10)] {
            let (_folder, path) = config_file(&format!("[upload]\nconcurrency = {written}\n"));
            let upload = Config::load(&path).unwrap().upload;
            assert_eq!(upload.concurrency().get(), expected);
        }
        assert_eq!(UploadConfig::default().concurrency().get(), 3);
    }

    #[test]
    fn keeps_the_import_folder_as_written() {
        let (_folder, path) = config_file("[import]\nfolder = '~/Photos'\n");
        Config::load(&path).unwrap().save(&path).unwrap();
        let folder = Config::load(&path).unwrap().import.folder;
        assert_eq!(folder, Some("~/Photos".into()));
    }

    #[test]
    fn finds_the_import_folder() {
        let import_folder = |folder: Option<&str>| {
            let folder = folder.map(PathBuf::from);
            let config = Config {
                import: ImportConfig { folder },
                ..Config::default()
            };
            config.import_folder()
        };
        assert!(import_folder(None).unwrap().ends_with(folders::IMPORTS));
        assert_eq!(
            import_folder(Some("/photos")).unwrap(),
            Path::new("/photos")
        );
        let in_home = import_folder(Some("~/Photos")).unwrap();
        assert!(in_home.is_absolute() && in_home.ends_with("Photos"));
        for unclear in ["Photos", "~someone/Photos"] {
            let error = import_folder(Some(unclear)).unwrap_err();
            assert!(matches!(error, ConfigError::ImportFolder(_)), "{error}");
        }
    }

    #[test]
    fn expands_only_a_leading_tilde() {
        let home = Path::new("/home/me");
        let expand = |folder| expand_home(Path::new(folder), home);
        assert_eq!(expand("~/Photos"), Path::new("/home/me/Photos"));
        assert_eq!(expand("/a/~/b"), Path::new("/a/~/b"));
    }

    #[test]
    fn points_out_a_misspelt_setting() {
        let (_folder, path) = config_file("[servers.home]\nadress = 'http://host'\n");
        let error = Config::load(&path).unwrap_err();
        let cause = error.source().unwrap().to_string();
        assert!(cause.contains("adress"), "{cause}");
    }

    #[test]
    fn rejects_a_server_id_that_is_not_allowed() {
        let (_folder, path) = config_file("[servers.Home]\nname = 'Home'\nurl = 'http://host'\n");
        let error = Config::load(&path).unwrap_err();
        let cause = error.source().unwrap().to_string();
        assert!(cause.contains("`Home` can't be a server ID"), "{cause}");
    }

    #[test]
    fn suggests_an_id_that_is_not_taken() {
        let mut config = with_url("http://host");
        assert_eq!(config.suggest_id("Cabin").to_string(), "cabin");
        assert_eq!(config.suggest_id("Home").to_string(), "home-2");

        let server = config.servers[&"home".parse().unwrap()].clone();
        config.servers.insert("home-2".parse().unwrap(), server);
        assert_eq!(config.suggest_id("HOME").to_string(), "home-3");
    }

    #[test]
    fn keeps_one_clock_offset_for_each_camera() {
        let (_folder, path) = config_file("");
        let mut config = with_url("http://photos.home");
        config.set_clock_offset("X-T50", 3600);
        config.set_clock_offset("HERO13 Black", 5);
        config.set_clock_offset("X-T50", -37);
        config.save(&path).unwrap();

        let config = Config::load(&path).unwrap();
        assert_eq!(config.cameras.len(), 2);
        assert_eq!(config.clock_offset("X-T50"), Some(-37));
        assert_eq!(config.clock_offset("Other"), None);
    }
}
