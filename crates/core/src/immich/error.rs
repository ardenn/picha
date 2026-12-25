use reqwest::{StatusCode, header::InvalidHeaderValue};

/// Why a request to Immich failed.
#[derive(Debug, thiserror::Error)]
pub enum ImmichError {
    #[error("the API key contains characters that can't be sent")]
    MalformedKey(#[from] InvalidHeaderValue),
    #[error("the server did not accept the API key")]
    Unauthorised,
    #[error("the server refused the request ({status}): {message}")]
    Refused { status: StatusCode, message: String },
    #[error("the server sent a reply Picha doesn't understand")]
    UnexpectedReply(#[source] reqwest::Error),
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
