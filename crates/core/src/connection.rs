//! Deciding which Immich server to use, and with which API key.

use std::env;

use crate::{
    ServerName,
    config::{self, Config, ConfigError},
    immich::{AddressError, Url, parse_address},
    keyring::{ApiKey, KeyringError, load_api_key},
};

/// A configured server, and the key that belongs to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub name: ServerName,
    pub address: Url,
    pub api_key: ApiKey,
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectionError {
    #[error("no Immich server is set up")]
    NotSetUp,
    #[error("no default server is set; choose one with `picha server default <name>`")]
    NoDefault,
    #[error("there is no server called `{name}`; the servers set up are: {known}")]
    Unknown { name: ServerName, known: String },
    #[error("the address of `{name}` can't be used")]
    Address {
        name: ServerName,
        source: AddressError,
    },
    #[error("no API key is saved for `{name}`; {} can be set instead", name.api_key_variable())]
    NoKey { name: ServerName },
    #[error("could not look up the API key for `{name}`; {} can be set instead", name.api_key_variable())]
    Keyring {
        name: ServerName,
        source: KeyringError,
    },
    #[error("could not load the settings")]
    Config(#[from] ConfigError),
}

/// Finds the server called `name`, or the default one if no name is given, and its API key.
///
/// # Errors
///
/// Returns an error if the server isn't set up, its key is missing, or the settings can't be read.
pub async fn find_connection(name: Option<&ServerName>) -> Result<Connection, ConnectionError> {
    let path = config::default_path().ok_or(ConnectionError::NotSetUp)?;
    let config = Config::load(&path)?;
    let key_from_env = |variable: &str| env::var(variable).ok();
    choose(&config, name, key_from_env, load_api_key).await
}

/// `key_from_env` reads an environment variable, and `load_key` looks up the key saved for a server.
async fn choose(
    config: &Config,
    name: Option<&ServerName>,
    key_from_env: impl FnOnce(&str) -> Option<String>,
    load_key: impl AsyncFnOnce(&ServerName, &Url) -> Result<Option<ApiKey>, KeyringError>,
) -> Result<Connection, ConnectionError> {
    if config.servers.is_empty() {
        return Err(ConnectionError::NotSetUp);
    }
    let name = name
        .or(config.default.as_ref())
        .ok_or(ConnectionError::NoDefault)?
        .clone();
    let Some(server) = config.servers.get(&name) else {
        let names: Vec<_> = config.servers.keys().map(ToString::to_string).collect();
        let known = names.join(", ");
        return Err(ConnectionError::Unknown { name, known });
    };
    let address = match parse_address(&server.url) {
        Ok(address) => address,
        Err(source) => return Err(ConnectionError::Address { name, source }),
    };

    // An empty variable counts as not set.
    let given = key_from_env(&name.api_key_variable()).filter(|key| !key.is_empty());
    let api_key = match given {
        Some(key) => ApiKey::new(key),
        None => match load_key(&name, &address).await {
            Ok(Some(key)) => key,
            Ok(None) => return Err(ConnectionError::NoKey { name }),
            Err(source) => return Err(ConnectionError::Keyring { name, source }),
        },
    };
    Ok(Connection {
        name,
        address,
        api_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ServerConfig;

    fn name(text: &str) -> ServerName {
        text.parse().unwrap()
    }

    /// Settings with the servers `home`, which is the default, and `test`.
    fn config() -> Config {
        let server = |text: &str| {
            let url = format!("https://{text}.example.com");
            (name(text), ServerConfig { url })
        };
        Config {
            default: Some(name("home")),
            servers: [server("home"), server("test")].into(),
        }
    }

    fn no_variables(_: &str) -> Option<String> {
        None
    }

    /// Stands in for a keyring with a different key for every server.
    async fn saved_key(name: &ServerName, address: &Url) -> Result<Option<ApiKey>, KeyringError> {
        let host = address.host_str().unwrap();
        Ok(Some(ApiKey::new(format!("saved for {name} at {host}"))))
    }

    async fn no_key(_: &ServerName, _: &Url) -> Result<Option<ApiKey>, KeyringError> {
        Ok(None)
    }

    async fn locked(_: &ServerName, _: &Url) -> Result<Option<ApiKey>, KeyringError> {
        Err(KeyringError::Locked)
    }

    async fn not_looked_up(_: &ServerName, _: &Url) -> Result<Option<ApiKey>, KeyringError> {
        panic!("the keyring should not be used")
    }

    #[tokio::test]
    async fn uses_the_default_server_and_its_key() {
        let config = config();
        let found = choose(&config, None, no_variables, saved_key).await;
        let found = found.unwrap();
        assert_eq!(found.address.as_str(), "https://home.example.com/");
        assert_eq!(found.api_key.as_str(), "saved for home at home.example.com");
    }

    #[tokio::test]
    async fn uses_the_named_server_and_its_key() {
        let config = config();
        let found = choose(&config, Some(&name("test")), no_variables, saved_key).await;
        let found = found.unwrap();
        assert_eq!(found.address.as_str(), "https://test.example.com/");
        assert_eq!(found.api_key.as_str(), "saved for test at test.example.com");
    }

    #[tokio::test]
    async fn a_variable_replaces_the_saved_key_of_its_own_server_only() {
        let config = config();
        let variables = |variable: &str| {
            (variable == "PICHA_IMMICH_API_KEY_HOME").then(|| "from variable".to_owned())
        };

        let home = choose(&config, None, variables, not_looked_up).await;
        assert_eq!(home.unwrap().api_key.as_str(), "from variable");

        let test = choose(&config, Some(&name("test")), variables, saved_key).await;
        let key = test.unwrap().api_key;
        assert_eq!(key.as_str(), "saved for test at test.example.com");
    }

    #[tokio::test]
    async fn an_empty_variable_counts_as_not_set() {
        let config = config();
        let empty = |_: &str| Some(String::new());
        let found = choose(&config, None, empty, saved_key).await.unwrap();
        assert_eq!(found.api_key.as_str(), "saved for home at home.example.com");
    }

    #[tokio::test]
    async fn an_unknown_name_lists_the_known_ones() {
        let config = config();
        let result = choose(&config, Some(&name("hme")), no_variables, not_looked_up).await;
        let message = result.unwrap_err().to_string();
        assert!(message.contains("`hme`") && message.ends_with("home, test"));
    }

    #[tokio::test]
    async fn reports_when_no_server_is_set_up() {
        let nothing = Config::default();
        for name in [None, Some(&name("home"))] {
            let result = choose(&nothing, name, no_variables, not_looked_up).await;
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
        config.servers.get_mut(&name("home")).unwrap().url = "localhost:2283".to_owned();
        let result = choose(&config, None, no_variables, not_looked_up).await;
        assert!(matches!(result, Err(ConnectionError::Address { .. })));
    }
}
