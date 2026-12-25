use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

/// The name of a configured server, such as `home`.
///
/// Only lowercase letters, digits and hyphens are allowed, so that every name has an environment variable of its own.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServerName(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "`{0}` can't be a server name; use lowercase letters, digits and hyphens, starting with a letter or digit"
)]
pub struct ServerNameError(String);

impl ServerName {
    /// Environment variable that holds this server's API key, such as `PICHA_IMMICH_API_KEY_HOME`.
    #[must_use]
    pub fn api_key_variable(&self) -> String {
        let name = self.0.to_uppercase().replace('-', "_");
        format!("PICHA_IMMICH_API_KEY_{name}")
    }
}

impl TryFrom<String> for ServerName {
    type Error = ServerNameError;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        let is_allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if name.is_empty() || name.starts_with('-') || !name.chars().all(is_allowed) {
            return Err(ServerNameError(name));
        }
        Ok(Self(name))
    }
}

impl FromStr for ServerName {
    type Err = ServerNameError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        name.to_owned().try_into()
    }
}

impl From<ServerName> for String {
    fn from(name: ServerName) -> Self {
        name.0
    }
}

impl fmt::Display for ServerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Unlike `write_str`, this respects a width, as in `{name:10}`.
        f.pad(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_simple_names() {
        for name in ["home", "home-2", "2nd"] {
            assert_eq!(name.parse::<ServerName>().unwrap().to_string(), name);
        }
    }

    #[test]
    fn rejects_other_names() {
        for name in [
            "",
            "Home",
            "my_home",
            "my home",
            "-home",
            "café",
            "https://host",
        ] {
            assert!(name.parse::<ServerName>().is_err(), "{name:?} was accepted");
        }
    }

    #[test]
    fn has_a_variable_for_its_key() {
        let name: ServerName = "home-2".parse().unwrap();
        assert_eq!(name.api_key_variable(), "PICHA_IMMICH_API_KEY_HOME_2");
    }
}
