//! Deciding which Immich server to use, and with which API key.

use std::{env, path::Path};

use crate::{
    config::{self, Config, ConfigError},
    immich::{AddressError, Url, parse_address},
    keyring::{ApiKey, KeyringError, load_api_key},
};

/// Environment variable for the server's address.
pub const SERVER_VARIABLE: &str = "PICHA_IMMICH_URL";
/// Environment variable for the API key.
pub const API_KEY_VARIABLE: &str = "PICHA_IMMICH_API_KEY";

/// A server, and the key to use with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub server: Url,
    pub api_key: ApiKey,
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectionError {
    #[error("no Immich server is set up; set {SERVER_VARIABLE} and {API_KEY_VARIABLE}")]
    NotSetUp,
    #[error("{API_KEY_VARIABLE} is set, but not the server it is for; set {SERVER_VARIABLE} too")]
    KeyWithoutServer,
    #[error("no API key is saved for {server}; set {SERVER_VARIABLE} and {API_KEY_VARIABLE}")]
    NoKey { server: String },
    #[error(
        "could not look up the API key for {server}; set {SERVER_VARIABLE} and {API_KEY_VARIABLE} instead"
    )]
    Keyring {
        server: String,
        source: KeyringError,
    },
    #[error("the saved server address can't be used")]
    SavedAddress(#[from] AddressError),
    #[error("could not load the settings")]
    Config(#[from] ConfigError),
}

/// Finds the connection to use. `server` is an address given for this run, which replaces the saved one.
///
/// # Errors
///
/// Returns an error if the server or its key is missing, or the saved settings can't be read.
pub async fn find_connection(server: Option<Url>) -> Result<Connection, ConnectionError> {
    let api_key = env::var(API_KEY_VARIABLE)
        .ok()
        .filter(|key| !key.is_empty())
        .map(ApiKey::new);
    let config_path = config::default_path();
    choose(server, api_key, config_path.as_deref(), load_api_key).await
}

/// `load_key` looks up the key saved for a server.
async fn choose(
    server: Option<Url>,
    api_key: Option<ApiKey>,
    config_path: Option<&Path>,
    load_key: impl AsyncFnOnce(&Url) -> Result<Option<ApiKey>, KeyringError>,
) -> Result<Connection, ConnectionError> {
    let server = match (server, api_key) {
        (Some(server), Some(api_key)) => return Ok(Connection { server, api_key }),
        // Using the saved server here could send it a key that belongs to another one.
        (None, Some(_)) => return Err(ConnectionError::KeyWithoutServer),
        (Some(server), None) => server,
        (None, None) => saved_server(config_path)?,
    };
    // Keys are saved per server, so this one can't belong to another.
    match load_key(&server).await {
        Ok(Some(api_key)) => Ok(Connection { server, api_key }),
        Ok(None) => Err(ConnectionError::NoKey {
            server: server.into(),
        }),
        Err(source) => Err(ConnectionError::Keyring {
            server: server.into(),
            source,
        }),
    }
}

fn saved_server(config_path: Option<&Path>) -> Result<Url, ConnectionError> {
    let path = config_path.ok_or(ConnectionError::NotSetUp)?;
    let address = Config::load(path)?
        .server
        .url
        .ok_or(ConnectionError::NotSetUp)?;
    Ok(parse_address(&address)?)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::*;
    use crate::config::ServerConfig;

    const SAVED: &str = "https://saved.example.com";
    const GIVEN: &str = "https://given.example.com";

    fn url(address: &str) -> Url {
        address.parse().unwrap()
    }

    fn key(text: &str) -> ApiKey {
        ApiKey::new(text.to_owned())
    }

    fn settings(address: Option<&str>) -> (TempDir, PathBuf) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("config.toml");
        let server = ServerConfig {
            url: address.map(str::to_owned),
        };
        Config { server }.save(&path).unwrap();
        (folder, path)
    }

    /// Stands in for a keyring with a different key for every server.
    async fn key_for(server: &Url) -> Result<Option<ApiKey>, KeyringError> {
        Ok(Some(key(&format!(
            "key for {}",
            server.host_str().unwrap()
        ))))
    }

    async fn no_key(_: &Url) -> Result<Option<ApiKey>, KeyringError> {
        Ok(None)
    }

    async fn locked(_: &Url) -> Result<Option<ApiKey>, KeyringError> {
        Err(KeyringError::Locked)
    }

    async fn not_looked_up(_: &Url) -> Result<Option<ApiKey>, KeyringError> {
        panic!("the keyring should not be used")
    }

    #[tokio::test]
    async fn a_given_server_and_key_win() {
        let (_folder, path) = settings(Some(SAVED));
        let found = choose(
            Some(url(GIVEN)),
            Some(key("given")),
            Some(&path),
            not_looked_up,
        )
        .await
        .unwrap();
        assert_eq!((found.server, found.api_key), (url(GIVEN), key("given")));
    }

    #[tokio::test]
    async fn uses_the_saved_server_and_its_key() {
        let (_folder, path) = settings(Some(SAVED));
        let found = choose(None, None, Some(&path), key_for).await.unwrap();
        assert_eq!(found.server, url(SAVED));
        assert_eq!(found.api_key, key("key for saved.example.com"));
    }

    #[tokio::test]
    async fn a_given_server_never_gets_the_saved_servers_key() {
        let (_folder, path) = settings(Some(SAVED));
        let found = choose(Some(url(GIVEN)), None, Some(&path), key_for)
            .await
            .unwrap();
        assert_eq!(found.server, url(GIVEN));
        assert_eq!(found.api_key, key("key for given.example.com"));
    }

    #[tokio::test]
    async fn a_given_key_is_never_sent_to_the_saved_server() {
        let (_folder, path) = settings(Some(SAVED));
        let result = choose(None, Some(key("given")), Some(&path), not_looked_up).await;
        assert!(matches!(result, Err(ConnectionError::KeyWithoutServer)));
    }

    #[tokio::test]
    async fn reports_when_nothing_is_set_up() {
        let (_folder, path) = settings(None);
        for path in [Some(path.as_path()), None] {
            let result = choose(None, None, path, not_looked_up).await;
            assert!(matches!(result, Err(ConnectionError::NotSetUp)));
        }
    }

    #[tokio::test]
    async fn reports_a_missing_key_and_a_locked_keyring() {
        let missing = choose(Some(url(GIVEN)), None, None, no_key).await;
        assert!(matches!(missing, Err(ConnectionError::NoKey { .. })));
        let locked = choose(Some(url(GIVEN)), None, None, locked).await;
        assert!(matches!(locked, Err(ConnectionError::Keyring { .. })));
    }

    #[tokio::test]
    async fn rejects_a_saved_address_that_is_not_a_web_address() {
        let (_folder, path) = settings(Some("localhost:2283"));
        let result = choose(None, None, Some(&path), not_looked_up).await;
        assert!(matches!(result, Err(ConnectionError::SavedAddress(_))));
    }
}
