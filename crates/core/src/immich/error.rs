use std::{error::Error, io, iter::successors};

use reqwest::{StatusCode, header::InvalidHeaderValue};
use tracing::warn;

/// Why a server address can't be used.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    #[error("the address must start with http:// or https://")]
    NotWeb,
    #[error("the address is not valid: {0}")]
    Malformed(String),
}

/// Why a request to Immich failed.
#[derive(Debug, thiserror::Error)]
pub enum ImmichError {
    #[error("the API key contains characters that can't be sent")]
    MalformedKey(#[from] InvalidHeaderValue),
    #[error("could not open the file to upload")]
    OpenFile(#[source] io::Error),
    #[error("the file's modified time is out of range")]
    ModifiedTime(#[from] jiff::Error),
    #[error("the server doesn't accept the API key")]
    Unauthorised,
    /// The API key lacks this permission, if Immich says which one.
    #[error("the API key isn't allowed to do this{}", needed(permission.as_deref()))]
    Forbidden { permission: Option<String> },
    /// The API key lacks these of the permissions Picha needs.
    #[error("the API key lacks {}. Edit the key in Immich, or create another", list(.0))]
    LacksPermissions(Vec<&'static str>),
    /// Something in front of Immich answers instead of it.
    #[error("Immich isn't ready. It may be starting")]
    NotReady,
    #[error("there is no server at this address. Are you on the right network?")]
    UnknownHost,
    #[error("the server doesn't answer. Is Immich running?")]
    Unreachable,
    #[error("the server refused the request ({status}): {message}")]
    Refused { status: StatusCode, message: String },
    #[error("the server sent a reply Picha doesn't understand. Is this the address of Immich?")]
    UnexpectedReply,
    #[error("the upload stopped moving")]
    Stalled,
    #[error("the server got the whole file, but didn't answer")]
    NoAnswer,
    /// The connection failed in another way, such as for a certificate that isn't trusted. Also covers a file that
    /// becomes unreadable during its upload.
    #[error("the connection to the server failed")]
    Network(#[source] reqwest::Error),
}

impl ImmichError {
    /// Whether the API key lacks a permission.
    #[must_use]
    pub fn is_forbidden(&self) -> bool {
        matches!(self, Self::Forbidden { .. } | Self::LacksPermissions(_))
    }

    /// Whether the same request could work a little later.
    #[must_use]
    pub fn is_temporary(&self) -> bool {
        match self {
            Self::Stalled
            | Self::NoAnswer
            | Self::NotReady
            | Self::UnknownHost
            | Self::Unreachable
            | Self::Network(_) => true,
            Self::Refused { status, .. } => {
                status.is_server_error() || *status == StatusCode::TOO_MANY_REQUESTS
            }
            Self::MalformedKey(_)
            | Self::OpenFile(_)
            | Self::ModifiedTime(_)
            | Self::Unauthorised
            | Self::Forbidden { .. }
            | Self::LacksPermissions(_)
            | Self::UnexpectedReply => false,
        }
    }
}

impl From<reqwest::Error> for ImmichError {
    fn from(error: reqwest::Error) -> Self {
        let known = if error.is_decode() {
            Self::UnexpectedReply
        } else if error.is_timeout() || has_cause(&error, is_silence) {
            Self::Unreachable
        } else if has_cause(&error, is_unknown_name) {
            Self::UnknownHost
        } else {
            return Self::Network(error);
        };
        // The new error doesn't say this any more.
        let texts: Vec<_> = causes(&error).map(ToString::to_string).collect();
        warn!("a request to Immich failed: {}", texts.join(": "));
        known
    }
}

/// The error, followed by what led to it.
fn causes(error: &reqwest::Error) -> impl Iterator<Item = &(dyn Error + 'static)> {
    // A reference to an error is an error too, so this has to say which of the two is meant.
    successors(Some(error as &(dyn Error + 'static)), |error| {
        (*error).source()
    })
}

/// Whether the error, or anything that led to it, is like this.
fn has_cause(error: &reqwest::Error, is_it: fn(&(dyn Error + 'static)) -> bool) -> bool {
    causes(error).any(is_it)
}

/// Whether nothing answered at an address.
fn is_silence(error: &(dyn Error + 'static)) -> bool {
    let error = error.downcast_ref::<io::Error>();
    error.is_some_and(|error| {
        matches!(
            error.kind(),
            io::ErrorKind::ConnectionRefused
                | io::ErrorKind::TimedOut
                | io::ErrorKind::HostUnreachable
                | io::ErrorKind::NetworkUnreachable
        )
    })
}

/// Whether the name of the server couldn't be looked up. The HTTP client has no type for that, only this text.
fn is_unknown_name(error: &(dyn Error + 'static)) -> bool {
    error.to_string().starts_with("dns error")
}

/// Writes "the permission a", or "the permissions a, b and c".
fn list(permissions: &[&str]) -> String {
    match permissions {
        [] => "no permission".to_owned(),
        [one] => format!("the permission {one}"),
        [first @ .., last] => format!("the permissions {} and {last}", first.join(", ")),
    }
}

/// Completes the message about a missing permission.
fn needed(permission: Option<&str>) -> String {
    permission.map_or_else(String::new, |name| {
        format!("; it needs the permission {name}")
    })
}
