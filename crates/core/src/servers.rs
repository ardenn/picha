//! Changing which Immich servers are set up.

use std::path::Path;

use crate::{
    ServerId,
    config::{self, Config, ConfigError, ServerConfig, UnknownServer},
    connection::{Connection, api_key_from_env},
    database::{Database, DatabaseError},
    keyring::{KeyringError, delete_api_key, save_api_key},
};

#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    #[error("there is already a server with the ID `{0}`; change it with `picha server edit {0}`")]
    AlreadyExists(ServerId),
    #[error(transparent)]
    Unknown(#[from] UnknownServer),
    #[error("`{0}` is the default server; choose another with `picha server default <id>` first")]
    IsDefault(ServerId),
    #[error("could not save the API key; {} can be set instead", id.api_key_variable())]
    SaveKey { id: ServerId, source: KeyringError },
    #[error("could not delete the API key from the keyring")]
    DeleteKey(#[source] KeyringError),
    #[error(
        "the server was added, but what was known about an older one with its ID couldn't be cleared"
    )]
    Forget(#[source] DatabaseError),
    #[error(transparent)]
    Config(#[from] ConfigError),
}

/// Sets up a new server. The first one becomes the default. The connection isn't tested first.
///
/// Forgets what an older server with the same ID had, or those files would seem to have been deleted from this one.
///
/// The key goes in the keyring, unless it is given by the server's environment variable.
///
/// # Errors
///
/// Returns an error if the ID is taken, or the key, settings or database can't be changed.
pub async fn add_server(connection: &Connection) -> Result<(), ServerError> {
    add_to(&config::default_path()?, connection, save_key).await?;
    Database::open_default()
        .and_then(|database| database.forget_uploads(&connection.id))
        .map_err(ServerError::Forget)
}

/// Replaces the name, address and key of the server with the ID `connection.id`. The connection isn't tested first.
///
/// The key goes in the keyring, unless it is given by the server's environment variable.
///
/// # Errors
///
/// Returns an error if there is no such server, or the key or settings can't be saved.
pub async fn edit_server(connection: &Connection) -> Result<(), ServerError> {
    edit_in(&config::default_path()?, connection, save_key).await
}

/// Changes what a server is called on screen.
///
/// # Errors
///
/// Returns an error if there is no such server, or the settings can't be saved.
pub fn rename_server(id: &ServerId, name: &str) -> Result<(), ServerError> {
    rename_in(&config::default_path()?, id, name)
}

/// Makes this server the default.
///
/// # Errors
///
/// Returns an error if there is no such server, or the settings can't be saved.
pub fn set_default_server(id: &ServerId) -> Result<(), ServerError> {
    set_default_in(&config::default_path()?, id)
}

/// Removes a server and its key. The default can only be removed if it is the only server.
///
/// # Errors
///
/// Returns an error if there is no such server, or its key or the settings can't be changed.
pub async fn remove_server(id: &ServerId) -> Result<(), ServerError> {
    let delete_key = async |id: &ServerId| ignore_no_keyring(delete_api_key(id).await);
    remove_from(&config::default_path()?, id, delete_key).await
}

async fn save_key(new: &Connection) -> Result<(), KeyringError> {
    if api_key_from_env(&new.id).is_some() {
        return Ok(());
    }
    save_api_key(&new.id, &new.api_key).await
}

/// Without a keyring there is no key to delete.
fn ignore_no_keyring(result: Result<(), KeyringError>) -> Result<(), ServerError> {
    match result {
        Ok(()) | Err(KeyringError::Unavailable(_)) => Ok(()),
        Err(error) => Err(ServerError::DeleteKey(error)),
    }
}

fn server_config(connection: &Connection) -> ServerConfig {
    ServerConfig {
        name: connection.name.clone(),
        url: connection.address.to_string(),
    }
}

async fn add_to(
    config_path: &Path,
    new: &Connection,
    save_key: impl AsyncFnOnce(&Connection) -> Result<(), KeyringError>,
) -> Result<(), ServerError> {
    let mut config = Config::load(config_path)?;
    let id = &new.id;
    if config.servers.contains_key(id) {
        return Err(ServerError::AlreadyExists(id.clone()));
    }
    if config.servers.is_empty() {
        config.default = Some(id.clone());
    }
    config.servers.insert(id.clone(), server_config(new));

    // The key goes first, so that a server is never set up without one.
    save_key(new).await.map_err(|source| ServerError::SaveKey {
        id: id.clone(),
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
    config.server(&new.id)?;
    config.servers.insert(new.id.clone(), server_config(new));

    save_key(new).await.map_err(|source| ServerError::SaveKey {
        id: new.id.clone(),
        source,
    })?;
    config.save(config_path)?;
    Ok(())
}

fn rename_in(config_path: &Path, id: &ServerId, name: &str) -> Result<(), ServerError> {
    let mut config = Config::load(config_path)?;
    let mut server = config.server(id)?.clone();
    name.clone_into(&mut server.name);
    config.servers.insert(id.clone(), server);
    config.save(config_path)?;
    Ok(())
}

fn set_default_in(config_path: &Path, id: &ServerId) -> Result<(), ServerError> {
    let mut config = Config::load(config_path)?;
    config.server(id)?;
    config.default = Some(id.clone());
    config.save(config_path)?;
    Ok(())
}

async fn remove_from(
    config_path: &Path,
    id: &ServerId,
    delete_key: impl AsyncFnOnce(&ServerId) -> Result<(), ServerError>,
) -> Result<(), ServerError> {
    let mut config = Config::load(config_path)?;
    config.server(id)?;
    if config.default.as_ref() == Some(id) {
        if config.servers.len() > 1 {
            return Err(ServerError::IsDefault(id.clone()));
        }
        config.default = None;
    }
    config.servers.remove(id);

    // The key goes first: if that fails, the server is still listed and can be removed again.
    delete_key(id).await?;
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

    fn id(text: &str) -> ServerId {
        text.parse().unwrap()
    }

    fn connection(id: &str) -> Connection {
        Connection {
            id: id.parse().unwrap(),
            name: id.to_uppercase(),
            address: format!("https://{id}.example.com").parse().unwrap(),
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
        // `locked` would give another error, if the key were saved before checking the id.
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
        new.name = "New name".to_owned();
        new.address = "https://new.example.com".parse().unwrap();
        edit_in(&path, &new, saved).await.unwrap();

        let config = Config::load(&path).unwrap();
        assert_eq!(config.servers[&id("test")].url, "https://new.example.com/");
        assert_eq!(config.servers[&id("home")].url, "https://home.example.com/");
        assert_eq!(config.servers[&id("test")].name, "New name");
        assert_eq!(config.default, Some(id("home")));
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
    async fn renaming_keeps_the_address_and_id() {
        let (_folder, path) = two_servers().await;
        rename_in(&path, &id("test"), "Holiday").unwrap();

        let config = Config::load(&path).unwrap();
        assert_eq!(config.servers[&id("test")].name, "Holiday");
        assert_eq!(config.servers[&id("test")].url, "https://test.example.com/");
        assert_eq!(config.servers[&id("home")].name, "HOME");
    }

    #[tokio::test]
    async fn changes_the_default() {
        let (_folder, path) = two_servers().await;
        set_default_in(&path, &id("test")).unwrap();
        assert_eq!(Config::load(&path).unwrap().default, Some(id("test")));
    }

    #[tokio::test]
    async fn the_default_is_removed_last() {
        let (_folder, path) = two_servers().await;
        let result = remove_from(&path, &id("home"), async |_| panic!("deleted a key")).await;
        assert!(matches!(result, Err(ServerError::IsDefault(_))));

        remove_from(&path, &id("test"), async |_| Ok(()))
            .await
            .unwrap();
        remove_from(&path, &id("home"), async |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(Config::load(&path).unwrap(), Config::default());
    }

    #[tokio::test]
    async fn a_server_stays_if_its_key_is_not_deleted() {
        let (_folder, path) = two_servers().await;
        let fail = async |_: &ServerId| Err(ServerError::DeleteKey(KeyringError::Locked));
        remove_from(&path, &id("test"), fail).await.unwrap_err();
        assert!(
            Config::load(&path)
                .unwrap()
                .servers
                .contains_key(&id("test"))
        );
    }

    #[tokio::test]
    async fn an_unknown_server_is_an_error() {
        let (_folder, path) = two_servers().await;
        let edited = edit_in(&path, &connection("tset"), saved).await;
        assert!(matches!(edited, Err(ServerError::Unknown(_))));
        let renamed = rename_in(&path, &id("tset"), "Test");
        assert!(matches!(renamed, Err(ServerError::Unknown(_))));
        let chosen = set_default_in(&path, &id("tset"));
        assert!(matches!(chosen, Err(ServerError::Unknown(_))));
        let removed = remove_from(&path, &id("tset"), async |_| Ok(())).await;
        assert!(matches!(removed, Err(ServerError::Unknown(_))));
    }
}
