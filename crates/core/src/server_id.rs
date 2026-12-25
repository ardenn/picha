use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

/// Identifies a configured server, such as `home`. It never changes, unlike the server's name.
///
/// Only lowercase letters, digits and hyphens are allowed, so that every ID has an environment variable of its own.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServerId(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "`{0}` can't be a server ID; use lowercase letters, digits and hyphens, starting with a letter or digit"
)]
pub struct ServerIdError(String);

impl ServerId {
    /// Makes an ID from a server's name, such as `dads-photos` from "Dad's Photos".
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        let name = name.to_lowercase().replace(['\'', '’'], "");
        let words: Vec<_> = name
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect();
        if words.is_empty() {
            return Self("server".to_owned());
        }
        Self(words.join("-"))
    }

    /// Environment variable that holds this server's API key, such as `PICHA_IMMICH_API_KEY_HOME`.
    #[must_use]
    pub fn api_key_variable(&self) -> String {
        let id = self.0.to_uppercase().replace('-', "_");
        format!("PICHA_IMMICH_API_KEY_{id}")
    }
}

impl TryFrom<String> for ServerId {
    type Error = ServerIdError;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        let is_allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
        if id.is_empty() || id.starts_with('-') || !id.chars().all(is_allowed) {
            return Err(ServerIdError(id));
        }
        Ok(Self(id))
    }
}

impl FromStr for ServerId {
    type Err = ServerIdError;

    fn from_str(id: &str) -> Result<Self, Self::Err> {
        id.to_owned().try_into()
    }
}

impl From<ServerId> for String {
    fn from(id: ServerId) -> Self {
        id.0
    }
}

impl fmt::Display for ServerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Unlike `write_str`, this respects a width, as in `{id:10}`.
        f.pad(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_simple_ids() {
        for id in ["home", "home-2", "2nd"] {
            assert_eq!(id.parse::<ServerId>().unwrap().to_string(), id);
        }
    }

    #[test]
    fn rejects_other_ids() {
        for id in [
            "",
            "Home",
            "my_home",
            "my home",
            "-home",
            "café",
            "https://host",
        ] {
            assert!(id.parse::<ServerId>().is_err(), "{id:?} was accepted");
        }
    }

    #[test]
    fn makes_a_valid_id_from_any_name() {
        for (name, expected) in [
            ("Home", "home"),
            ("Dad's Photos", "dads-photos"),
            ("  Cabin -- (old)  ", "cabin-old"),
            ("家", "server"),
        ] {
            let id = ServerId::from_name(name);
            assert_eq!(id.to_string(), expected);
            assert_eq!(expected.parse(), Ok(id));
        }
    }

    #[test]
    fn has_a_variable_for_its_key() {
        let id: ServerId = "home-2".parse().unwrap();
        assert_eq!(id.api_key_variable(), "PICHA_IMMICH_API_KEY_HOME_2");
    }
}
