//! Deciding which Immich server to use, and with which API key.

use std::env;

use crate::{
    ServerId,
    config::{self, Config, ConfigError, UnknownServer},
    immich::{AddressError, Url, parse_address},
    keyring::{ApiKey, KeyringError, load_api_key},
};

/// A configured server, and the key that belongs to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub id: ServerId,
    pub name: String,
    pub address: Url,
    pub api_key: ApiKey,
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectionError {
    #[error("no Immich server is set up; add one with `picha server add`")]
    NotSetUp,
    #[error("no default server is set; choose one with `picha server default <id>`")]
    NoDefault,
    #[error(transparent)]
    Unknown(#[from] UnknownServer),
    #[error("the address of `{id}` can't be used")]
    Address { id: ServerId, source: AddressError },
    #[error("no API key is saved for `{id}`; add it with `picha server edit {id}`, or set {}", id.api_key_variable())]
    NoKey { id: ServerId },
    #[error("could not look up the API key for `{id}`; {} can be set instead", id.api_key_variable())]
    Keyring { id: ServerId, source: KeyringError },
    #[error("could not load the settings")]
    Config(#[from] ConfigError),
}

/// Finds the server with this ID, or the default one if no ID is given, and its API key.
///
/// # Errors
///
/// Returns an error if the server isn't set up, its key is missing, or the settings can't be read.
pub async fn find_connection(id: Option<&ServerId>) -> Result<Connection, ConnectionError> {
    let path = config::default_path()?;
    let config = Config::load(&path)?;
    choose(&config, id, api_key_from_env, load_api_key).await
}

/// Returns the API key in the server's own environment variable. An empty one counts as not set.
#[must_use]
pub fn api_key_from_env(id: &ServerId) -> Option<ApiKey> {
    let key = env::var(id.api_key_variable()).ok()?;
    (!key.is_empty()).then(|| ApiKey::new(key))
}

/// `given_key` returns the key given for this run, if any, and `load_key` looks up the one saved for a server.
async fn choose(
    config: &Config,
    id: Option<&ServerId>,
    given_key: impl FnOnce(&ServerId) -> Option<ApiKey>,
    load_key: impl AsyncFnOnce(&ServerId) -> Result<Option<ApiKey>, KeyringError>,
) -> Result<Connection, ConnectionError> {
    if config.servers.is_empty() {
        return Err(ConnectionError::NotSetUp);
    }
    let id = id
        .or(config.default.as_ref())
        .ok_or(ConnectionError::NoDefault)?
        .clone();
    let server = config.server(&id)?;
    let address = match parse_address(&server.url) {
        Ok(address) => address,
        Err(source) => return Err(ConnectionError::Address { id, source }),
    };

    let api_key = match given_key(&id) {
        Some(key) => key,
        None => match load_key(&id).await {
            Ok(Some(key)) => key,
            Ok(None) => return Err(ConnectionError::NoKey { id }),
            Err(source) => return Err(ConnectionError::Keyring { id, source }),
        },
    };
    Ok(Connection {
        id,
        name: server.name.clone(),
        address,
        api_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ServerConfig;

    fn id(text: &str) -> ServerId {
        text.parse().unwrap()
    }

    /// Settings with the servers `home`, which is the default, and `test`.
    fn config() -> Config {
        let server = |text: &str| {
            let name = text.to_uppercase();
            let url = format!("https://{text}.example.com");
            (id(text), ServerConfig { name, url })
        };
        Config {
            default: Some(id("home")),
            servers: [server("home"), server("test")].into(),
            ..Config::default()
        }
    }

    fn no_variables(_: &ServerId) -> Option<ApiKey> {
        None
    }

    /// Stands in for a keyring with a different key for every server.
    async fn saved_key(id: &ServerId) -> Result<Option<ApiKey>, KeyringError> {
        Ok(Some(ApiKey::new(format!("saved for {id}"))))
    }

    async fn no_key(_: &ServerId) -> Result<Option<ApiKey>, KeyringError> {
        Ok(None)
    }

    async fn locked(_: &ServerId) -> Result<Option<ApiKey>, KeyringError> {
        Err(KeyringError::Locked)
    }

    async fn not_looked_up(_: &ServerId) -> Result<Option<ApiKey>, KeyringError> {
        panic!("the keyring should not be used")
    }

    #[tokio::test]
    async fn uses_the_default_server_and_its_key() {
        let config = config();
        let found = choose(&config, None, no_variables, saved_key).await;
        let found = found.unwrap();
        assert_eq!(found.address.as_str(), "https://home.example.com/");
        assert_eq!(found.api_key.as_str(), "saved for home");
    }

    #[tokio::test]
    async fn uses_the_named_server_and_its_key() {
        let config = config();
        let found = choose(&config, Some(&id("test")), no_variables, saved_key).await;
        let found = found.unwrap();
        assert_eq!(found.name, "TEST");
        assert_eq!(found.address.as_str(), "https://test.example.com/");
        assert_eq!(found.api_key.as_str(), "saved for test");
    }

    #[tokio::test]
    async fn a_variable_replaces_the_saved_key_of_its_own_server_only() {
        let config = config();
        let variables = |server: &ServerId| {
            (*server == id("home")).then(|| ApiKey::new("from variable".to_owned()))
        };

        let home = choose(&config, None, variables, not_looked_up).await;
        assert_eq!(home.unwrap().api_key.as_str(), "from variable");

        let test = choose(&config, Some(&id("test")), variables, saved_key).await;
        let key = test.unwrap().api_key;
        assert_eq!(key.as_str(), "saved for test");
    }

    #[tokio::test]
    async fn an_unknown_name_lists_the_known_ones() {
        let config = config();
        let result = choose(&config, Some(&id("hme")), no_variables, not_looked_up).await;
        let message = result.unwrap_err().to_string();
        assert!(message.contains("`hme`") && message.ends_with("home, test"));
    }

    #[tokio::test]
    async fn reports_when_no_server_is_set_up() {
        let nothing = Config::default();
        for id in [None, Some(&id("home"))] {
            let result = choose(&nothing, id, no_variables, not_looked_up).await;
            assert!(matches!(result, Err(ConnectionError::NotSetUp)));
        }
    }

    #[tokio::test]
    async fn reports_when_there_is_no_default() {
        let mut config = config();
        config.default = None;
        let result = choose(&config, None, no_variables, not_looked_up).await;
        assert!(matches!(result, Err(ConnectionError::NoDefault)));
    }

    #[tokio::test]
    async fn reports_a_missing_key_and_a_locked_keyring() {
        let config = config();
        let missing = choose(&config, None, no_variables, no_key).await;
        assert!(matches!(missing, Err(ConnectionError::NoKey { .. })));
        let locked = choose(&config, None, no_variables, locked).await;
        assert!(matches!(locked, Err(ConnectionError::Keyring { .. })));
    }

    #[tokio::test]
    async fn rejects_an_address_that_is_not_a_web_address() {
        let mut config = config();
        config.servers.get_mut(&id("home")).unwrap().url = "localhost:2283".to_owned();
        let result = choose(&config, None, no_variables, not_looked_up).await;
        assert!(matches!(result, Err(ConnectionError::Address { .. })));
    }
}
