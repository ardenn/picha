//! Changing which Immich servers are set up.

use std::path::Path;

use crate::{
    ServerName,
    config::{self, Config, ConfigError, ServerConfig, UnknownServer},
    connection::{Connection, api_key_from_env},
    keyring::{KeyringError, delete_api_key, save_api_key},
};

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("there is already a server called `{0}`; change it with `picha server edit {0}`")]
    AlreadyExists(ServerName),
    #[error(transparent)]
    Unknown(#[from] UnknownServer),
    #[error("`{0}` is the default server; choose another with `picha server default <name>` first")]
    IsDefault(ServerName),
    #[error("could not save the API key; {} can be set instead", name.api_key_variable())]
    SaveKey {
        name: ServerName,
        source: KeyringError,
    },
    #[error("could not delete the API key from the keyring")]
    DeleteKey(#[source] KeyringError),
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
    add_to(&config::default_path()?, connection, save_key).await
}

/// Replaces the address and key of the server called `connection.name`. The connection isn't tested first.
///
/// The key goes in the keyring, unless it is given by the server's environment variable.
///
/// # Errors
///
/// Returns an error if there is no such server, or the key or settings can't be saved.
pub async fn edit_server(connection: &Connection) -> Result<(), ServerError> {
    edit_in(&config::default_path()?, connection, save_key).await
}

/// Makes the server called `name` the default.
///
/// # Errors
///
/// Returns an error if there is no such server, or the settings can't be saved.
pub fn set_default_server(name: &ServerName) -> Result<(), ServerError> {
    set_default_in(&config::default_path()?, name)
}

/// Removes the server called `name`, and its key. The default can only be removed if it is the only server.
///
/// # Errors
///
/// Returns an error if there is no such server, or its key or the settings can't be changed.
pub async fn remove_server(name: &ServerName) -> Result<(), ServerError> {
    let delete_key = async |name: &ServerName| ignore_no_keyring(delete_api_key(name).await);
    remove_from(&config::default_path()?, name, delete_key).await
}

async fn save_key(new: &Connection) -> Result<(), KeyringError> {
    if api_key_from_env(&new.name).is_some() {
        return Ok(());
    }
    save_api_key(&new.name, &new.api_key).await
}

/// Without a keyring there is no key to delete.
fn ignore_no_keyring(result: Result<(), KeyringError>) -> Result<(), ServerError> {
    match result {
        Ok(()) | Err(KeyringError::Unavailable(_)) => Ok(()),
        Err(error) => Err(ServerError::DeleteKey(error)),
    }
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

async fn edit_in(
    config_path: &Path,
    new: &Connection,
    save_key: impl AsyncFnOnce(&Connection) -> Result<(), KeyringError>,
) -> Result<(), ServerError> {
    let mut config = Config::load(config_path)?;
    config.server(&new.name)?;
    let url = new.address.to_string();
    config
        .servers
        .insert(new.name.clone(), ServerConfig { url });

    save_key(new).await.map_err(|source| ServerError::SaveKey {
        name: new.name.clone(),
        source,
    })?;
    config.save(config_path)?;
    Ok(())
}

fn set_default_in(config_path: &Path, name: &ServerName) -> Result<(), ServerError> {
    let mut config = Config::load(config_path)?;
    config.server(name)?;
    config.default = Some(name.clone());
    config.save(config_path)?;
    Ok(())
}

async fn remove_from(
    config_path: &Path,
    name: &ServerName,
    delete_key: impl AsyncFnOnce(&ServerName) -> Result<(), ServerError>,
) -> Result<(), ServerError> {
    let mut config = Config::load(config_path)?;
    config.server(name)?;
    if config.default.as_ref() == Some(name) {
        if config.servers.len() > 1 {
            return Err(ServerError::IsDefault(name.clone()));
        }
        config.default = None;
    }
    config.servers.remove(name);

    // The key goes first: if that fails, the server is still listed and can be removed again.
    delete_key(name).await?;
    config.save(config_path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::*;
    use crate::keyring::ApiKey;

    /// Settings with the servers `home`, which is the default, and `test`.
    async fn two_servers() -> (TempDir, PathBuf) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("config.toml");
        add_to(&path, &connection("home"), saved).await.unwrap();
        add_to(&path, &connection("test"), saved).await.unwrap();
        (folder, path)
    }

    fn name(text: &str) -> ServerName {
        text.parse().unwrap()
    }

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

    #[tokio::test]
    async fn edits_only_the_named_server() {
        let (_folder, path) = two_servers().await;
        let mut new = connection("test");
        new.address = "https://new.example.com".parse().unwrap();
        edit_in(&path, &new, saved).await.unwrap();

        let config = Config::load(&path).unwrap();
        assert_eq!(
            config.servers[&name("test")].url,
            "https://new.example.com/"
        );
        assert_eq!(
            config.servers[&name("home")].url,
            "https://home.example.com/"
        );
        assert_eq!(config.default, Some(name("home")));
    }

    #[tokio::test]
    async fn an_edit_changes_nothing_if_the_key_is_not_saved() {
        let (_folder, path) = two_servers().await;
        let before = Config::load(&path).unwrap();
        let mut new = connection("test");
        new.address = "https://new.example.com".parse().unwrap();
        let result = edit_in(&path, &new, locked).await;
        assert!(matches!(result, Err(ServerError::SaveKey { .. })));
        assert_eq!(Config::load(&path).unwrap(), before);
    }

    #[tokio::test]
    async fn changes_the_default() {
        let (_folder, path) = two_servers().await;
        set_default_in(&path, &name("test")).unwrap();
        assert_eq!(Config::load(&path).unwrap().default, Some(name("test")));
    }

    #[tokio::test]
    async fn the_default_is_removed_last() {
        let (_folder, path) = two_servers().await;
        let result = remove_from(&path, &name("home"), async |_| panic!("deleted a key")).await;
        assert!(matches!(result, Err(ServerError::IsDefault(_))));

        remove_from(&path, &name("test"), async |_| Ok(()))
            .await
            .unwrap();
        remove_from(&path, &name("home"), async |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(Config::load(&path).unwrap(), Config::default());
    }

    #[tokio::test]
    async fn a_server_stays_if_its_key_is_not_deleted() {
        let (_folder, path) = two_servers().await;
        let fail = async |_: &ServerName| Err(ServerError::DeleteKey(KeyringError::Locked));
        remove_from(&path, &name("test"), fail).await.unwrap_err();
        assert!(
            Config::load(&path)
                .unwrap()
                .servers
                .contains_key(&name("test"))
        );
    }

    #[tokio::test]
    async fn an_unknown_server_is_an_error() {
        let (_folder, path) = two_servers().await;
        let edited = edit_in(&path, &connection("tset"), saved).await;
        assert!(matches!(edited, Err(ServerError::Unknown(_))));
        let chosen = set_default_in(&path, &name("tset"));
        assert!(matches!(chosen, Err(ServerError::Unknown(_))));
        let removed = remove_from(&path, &name("tset"), async |_| Ok(())).await;
        assert!(matches!(removed, Err(ServerError::Unknown(_))));
    }
}
