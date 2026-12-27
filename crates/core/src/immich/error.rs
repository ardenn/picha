use std::io;

use reqwest::{StatusCode, header::InvalidHeaderValue};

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
    #[error("the server did not accept the API key")]
    Unauthorised,
    #[error("the server refused the request ({status}): {message}")]
    Refused { status: StatusCode, message: String },
    #[error("the server sent a reply Picha doesn't understand")]
    UnexpectedReply(#[source] reqwest::Error),
    #[error("the upload stopped moving")]
    Stalled,
    #[error("the server got the whole file, but didn't answer")]
    NoAnswer,
    /// Also covers a file that becomes unreadable during its upload.
    #[error("could not reach the server")]
    Network(#[source] reqwest::Error),
}

impl From<reqwest::Error> for ImmichError {
    fn from(error: reqwest::Error) -> Self {
        if error.is_decode() {
            Self::UnexpectedReply(error)
        } else {
            Self::Network(error)
        }
    }
}
