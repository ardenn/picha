//! Keeping the API key in the desktop's keyring, which encrypts it.

use std::fmt;

use oo7::{Keyring, dbus};

use crate::{ServerName, immich::Url};

/// An Immich API key. It is left out of debug output, so that it can't end up in a log.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    #[must_use]
    pub fn new(key: String) -> Self {
        Self(key)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ApiKey(hidden)")
    }
}

#[derive(Debug, thiserror::Error)]
pub enum KeyringError {
    /// Usual on a server, where no desktop is running.
    #[error("no keyring is available")]
    Unavailable(#[source] oo7::Error),
    /// The user closed the prompt that asks for the keyring's password.
    #[error("the keyring is still locked")]
    Locked,
    #[error("the keyring could not be used")]
    Failed(#[source] oo7::Error),
}

impl From<oo7::Error> for KeyringError {
    fn from(error: oo7::Error) -> Self {
        match error {
            oo7::Error::DBus(dbus::Error::Dismissed) => Self::Locked,
            error => Self::Failed(error),
        }
    }
}

/// Checks that keys can be saved, unlocking the keyring if needed.
///
/// # Errors
///
/// Returns an error if there is no keyring, or it stays locked.
pub async fn check_keyring() -> Result<(), KeyringError> {
    open().await?;
    Ok(())
}

/// Saves the key for the server `name` at `address`, replacing any earlier one.
///
/// # Errors
///
/// Returns an error if there is no keyring, or it stays locked.
pub async fn save_api_key(
    name: &ServerName,
    address: &Url,
    key: &ApiKey,
) -> Result<(), KeyringError> {
    let label = format!("Picha: API key for {name} ({address})");
    let replace = true;
    open()
        .await?
        .create_item(&label, &attributes(name, address), key.as_str(), replace)
        .await?;
    Ok(())
}

/// Returns the key saved for the server `name` at `address`, or `None` if there isn't one.
///
/// # Errors
///
/// Returns an error if there is no keyring, or it stays locked.
pub async fn load_api_key(
    name: &ServerName,
    address: &Url,
) -> Result<Option<ApiKey>, KeyringError> {
    let items = open()
        .await?
        .search_items(&attributes(name, address))
        .await?;
    let Some(item) = items.first() else {
        return Ok(None);
    };
    let secret = item.secret().await?;
    Ok(secret.as_str().map(|key| ApiKey::new(key.to_owned())))
}

/// Deletes the key saved for the server `name` at `address`, if there is one.
///
/// # Errors
///
/// Returns an error if there is no keyring, or it stays locked.
pub async fn delete_api_key(name: &ServerName, address: &Url) -> Result<(), KeyringError> {
    open().await?.delete(&attributes(name, address)).await?;
    Ok(())
}

/// Connects to the keyring. If it is locked, the desktop asks the user for its password.
async fn open() -> Result<Keyring, KeyringError> {
    let keyring = Keyring::new().await.map_err(KeyringError::Unavailable)?;
    keyring.unlock().await?;
    Ok(keyring)
}

/// What the keyring files a key under. These are not encrypted.
///
/// Includes the address, so that a server whose address is changed doesn't get the key meant for the old one.
fn attributes(name: &ServerName, address: &Url) -> [(&'static str, String); 3] {
    let address = address.as_str().trim_end_matches('/').to_owned();
    [
        ("application", "dev.makalila.Picha".to_owned()),
        ("name", name.to_string()),
        ("address", address),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_hides_the_key() {
        let output = format!("{:?}", ApiKey::new("secret-key".to_owned()));
        assert_eq!(output, "ApiKey(hidden)");
    }

    #[test]
    fn a_trailing_slash_does_not_matter() {
        let name = "home".parse().unwrap();
        let with = attributes(&name, &"https://host/immich/".parse().unwrap());
        let without = attributes(&name, &"https://host/immich".parse().unwrap());
        assert_eq!(with, without);
    }
}
