//! Keeping the API key in the desktop's keyring, which encrypts it.

use std::fmt;

use oo7::{Keyring, dbus};

use crate::immich::Url;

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

/// Saves the key for `server`, replacing any earlier one.
///
/// # Errors
///
/// Returns an error if there is no keyring, or it stays locked.
pub async fn save_api_key(server: &Url, key: &ApiKey) -> Result<(), KeyringError> {
    let label = format!("Picha: API key for {server}");
    let replace = true;
    open()
        .await?
        .create_item(&label, &attributes(server), key.as_str(), replace)
        .await?;
    Ok(())
}

/// Returns the key saved for `server`, or `None` if there isn't one.
///
/// # Errors
///
/// Returns an error if there is no keyring, or it stays locked.
pub async fn load_api_key(server: &Url) -> Result<Option<ApiKey>, KeyringError> {
    let items = open().await?.search_items(&attributes(server)).await?;
    let Some(item) = items.first() else {
        return Ok(None);
    };
    let secret = item.secret().await?;
    Ok(secret.as_str().map(|key| ApiKey::new(key.to_owned())))
}

/// Deletes the key saved for `server`, if there is one.
///
/// # Errors
///
/// Returns an error if there is no keyring, or it stays locked.
pub async fn delete_api_key(server: &Url) -> Result<(), KeyringError> {
    open().await?.delete(&attributes(server)).await?;
    Ok(())
}

/// Connects to the keyring. If it is locked, the desktop asks the user for its password.
async fn open() -> Result<Keyring, KeyringError> {
    let keyring = Keyring::new().await.map_err(KeyringError::Unavailable)?;
    keyring.unlock().await?;
    Ok(keyring)
}

/// What the keyring files a key under. These are not encrypted.
fn attributes(server: &Url) -> [(&'static str, String); 2] {
    let server = server.as_str().trim_end_matches('/').to_owned();
    [
        ("application", "dev.makalila.Picha".to_owned()),
        ("server", server),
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
        let with = attributes(&"https://host/immich/".parse().unwrap());
        let without = attributes(&"https://host/immich".parse().unwrap());
        assert_eq!(with, without);
    }
}
