//! Changing which Immich servers are set up.

use std::path::Path;

use crate::{
    ServerName,
    config::{self, Config, ConfigError, ServerConfig},
    connection::{Connection, api_key_from_env},
    keyring::{KeyringError, save_api_key},
};

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("there is already a server called `{0}`")]
    AlreadyExists(ServerName),
    #[error("could not save the API key; {} can be set instead", name.api_key_variable())]
    SaveKey {
        name: ServerName,
        source: KeyringError,
    },
    #[error(transparent)]
    Config(#[from] ConfigError),
}

/// Sets up a new server. The first one becomes the default. The connection isn't tested first.
///
/// The key goes in the keyring, unless it is given by the server's environment variable.
///
/// # Errors
///
/// Returns an error if the name is taken, or the key or settings can't be saved.
pub async fn add_server(connection: &Connection) -> Result<(), ServerError> {
    let save_key = async |new: &Connection| {
        if api_key_from_env(&new.name).is_some() {
            return Ok(());
        }
        save_api_key(&new.name, &new.address, &new.api_key).await
    };
    add_to(&config::default_path()?, connection, save_key).await
}

async fn add_to(
    config_path: &Path,
    new: &Connection,
    save_key: impl AsyncFnOnce(&Connection) -> Result<(), KeyringError>,
) -> Result<(), ServerError> {
    let mut config = Config::load(config_path)?;
    let name = &new.name;
    if config.servers.contains_key(name) {
        return Err(ServerError::AlreadyExists(name.clone()));
    }
    if config.servers.is_empty() {
        config.default = Some(name.clone());
    }
    let url = new.address.to_string();
    config.servers.insert(name.clone(), ServerConfig { url });

    // The key goes first, so that a server is never set up without one.
    save_key(new).await.map_err(|source| ServerError::SaveKey {
        name: name.clone(),
        source,
    })?;
    config.save(config_path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyring::ApiKey;

    fn connection(name: &str) -> Connection {
        Connection {
            name: name.parse().unwrap(),
            address: format!("https://{name}.example.com").parse().unwrap(),
            api_key: ApiKey::new("key".to_owned()),
        }
    }

    async fn saved(_: &Connection) -> Result<(), KeyringError> {
        Ok(())
    }

    async fn locked(_: &Connection) -> Result<(), KeyringError> {
        Err(KeyringError::Locked)
    }

    #[tokio::test]
    async fn the_first_server_stays_the_default() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("config.toml");
        add_to(&path, &connection("home"), saved).await.unwrap();
        add_to(&path, &connection("a-test"), saved).await.unwrap();

        let config = Config::load(&path).unwrap();
        let home = "home".parse().unwrap();
        assert_eq!(config.default.as_ref(), Some(&home));
        assert_eq!(config.servers.len(), 2);
        assert_eq!(config.servers[&home].url, "https://home.example.com/");
    }

    #[tokio::test]
    async fn refuses_a_name_that_is_taken() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("config.toml");
        add_to(&path, &connection("home"), saved).await.unwrap();
        // `locked` would give another error, if the key were saved before checking the name.
        let result = add_to(&path, &connection("home"), locked).await;
        assert!(matches!(result, Err(ServerError::AlreadyExists(_))));
    }

    #[tokio::test]
    async fn saves_nothing_if_the_key_is_not_saved() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("config.toml");
        let result = add_to(&path, &connection("home"), locked).await;
        assert!(matches!(result, Err(ServerError::SaveKey { .. })));
        assert!(!path.exists());
    }
}
