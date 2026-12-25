//! Talking to an Immich server.

mod error;

use std::{collections::HashMap, net::IpAddr, time::Duration};

use jiff::Timestamp;

pub use reqwest::Url;
use reqwest::{
    RequestBuilder, Response, StatusCode,
    header::{HeaderMap, HeaderName, HeaderValue},
    multipart::Form,
    redirect,
};
use serde::{Deserialize, Serialize};

pub use self::error::{AddressError, ImmichError};
use crate::{hash::Checksum, scan::MediaFile};

// `from_static` only accepts lowercase names. HTTP ignores their case.
const X_API_KEY: HeaderName = HeaderName::from_static("x-api-key");
const X_IMMICH_CHECKSUM: HeaderName = HeaderName::from_static("x-immich-checksum");
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// For requests that send and receive a small amount of JSON.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// A connection to one Immich server as one user. Cloning is cheap: clones share the same connections.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    /// Without a trailing slash.
    api_url: String,
}

/// The user an API key belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct User {
    pub id: String,
    /// `None` if the user has not set one, which Immich allows from version 4.
    pub name: Option<String>,
    pub email: String,
}

/// The outcome of a successful upload.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Upload {
    #[serde(rename = "id")]
    pub asset_id: String,
    pub status: UploadStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UploadStatus {
    Created,
    /// The server already had a file with the same contents and kept that one.
    Duplicate,
}

impl Client {
    /// Prepares a client without contacting the server.
    ///
    /// # Errors
    ///
    /// Returns an error if the key can't be sent as an HTTP header, or if the HTTP client can't be set up.
    pub fn new(server: &Url, api_key: &str) -> Result<Self, ImmichError> {
        let mut key = HeaderValue::from_str(api_key)?;
        // Keeps the key out of debug output.
        key.set_sensitive(true);
        let http = reqwest::Client::builder()
            .default_headers(HeaderMap::from_iter([(X_API_KEY, key)]))
            .connect_timeout(CONNECT_TIMEOUT)
            // The key would be sent on to wherever a redirect points.
            .redirect(redirect::Policy::none())
            .build()?;
        let api_url = format!("{}/api", server.as_str().trim_end_matches('/'));
        Ok(Self { http, api_url })
    }

    /// Returns the user the API key belongs to, which also shows that the key works.
    ///
    /// # Errors
    ///
    /// Returns an error if the server can't be reached or rejects the key.
    pub async fn current_user(&self) -> Result<User, ImmichError> {
        let request = self
            .http
            .get(format!("{}/users/me", self.api_url))
            .timeout(REQUEST_TIMEOUT);
        let user = send(request).await?.json().await?;
        Ok(user)
    }

    /// Finds which files Immich already has, including those in its bin. Returns their asset IDs by checksum.
    ///
    /// # Errors
    ///
    /// Returns an error if the server can't be reached or refuses the request.
    pub async fn find_existing(
        &self,
        checksums: &[Checksum],
    ) -> Result<HashMap<Checksum, String>, ImmichError> {
        // Immich 4.0.1 answers an empty list with an internal error.
        if checksums.is_empty() {
            return Ok(HashMap::new());
        }
        let assets = checksums
            .iter()
            .map(|checksum| CheckItem {
                id: checksum.to_string(),
                checksum: checksum.to_string(),
            })
            .collect();
        let request = self
            .http
            .post(format!("{}/assets/bulk-upload-check", self.api_url))
            .json(&CheckRequest { assets })
            .timeout(REQUEST_TIMEOUT);
        let response: CheckResponse = send(request).await?.json().await?;

        let mut asset_ids: HashMap<String, String> = response
            .results
            .into_iter()
            .filter_map(|result| Some((result.id, result.asset_id?)))
            .collect();
        Ok(checksums
            .iter()
            .filter_map(|checksum| Some((*checksum, asset_ids.remove(&checksum.to_string())?)))
            .collect())
    }

    /// Uploads a file, streaming it from disk. There is no time limit, as a large file can take hours.
    ///
    /// The server stores the modified time as the capture date only if the file's own metadata has none.
    ///
    /// # Errors
    ///
    /// Returns an error if the file can't be read, the server can't be reached or it refuses the file.
    pub async fn upload(
        &self,
        file: &MediaFile,
        checksum: Checksum,
    ) -> Result<Upload, ImmichError> {
        let modified = Timestamp::try_from(file.modified)?.to_string();
        let form = Form::new()
            .text("fileCreatedAt", modified.clone())
            .text("fileModifiedAt", modified)
            .file("assetData", &file.path)
            .await
            .map_err(ImmichError::OpenFile)?;
        let request = self
            .http
            .post(format!("{}/assets", self.api_url))
            // Lets the server recognise a duplicate before receiving the file.
            .header(X_IMMICH_CHECKSUM, checksum.to_string())
            .multipart(form);
        let upload = send(request).await?.json().await?;
        Ok(upload)
    }
}

/// Whether requests to `address` cross a network without encryption.
#[must_use]
pub fn is_exposed(address: &Url) -> bool {
    let host = address.host_str().unwrap_or_default();
    // IPv6 addresses are in brackets.
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>();
    let is_this_computer = host == "localhost" || ip.is_ok_and(|ip| ip.is_loopback());
    address.scheme() == "http" && !is_this_computer
}

/// Reads a server address, accepting only web addresses.
///
/// # Errors
///
/// Returns an error if the address is malformed or doesn't start with `http://` or `https://`.
pub fn parse_address(address: &str) -> Result<Url, AddressError> {
    match address.parse::<Url>() {
        Ok(url) if matches!(url.scheme(), "http" | "https") => Ok(url),
        // `localhost:2283` ends up here, as it is read as an address of type `localhost`.
        Ok(_) => Err(AddressError::NotWeb),
        Err(error) => Err(AddressError::Malformed(error.to_string())),
    }
}

/// Sends a request and turns any status other than success into an error.
async fn send(request: RequestBuilder) -> Result<Response, ImmichError> {
    let response = request.send().await?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    if status == StatusCode::UNAUTHORIZED {
        return Err(ImmichError::Unauthorised);
    }
    let message = match response.json::<ErrorReply>().await {
        Ok(reply) => reply.message,
        Err(_) => "no reason given".to_owned(),
    };
    Err(ImmichError::Refused { status, message })
}

#[derive(Serialize)]
struct CheckRequest {
    assets: Vec<CheckItem>,
}

#[derive(Serialize)]
struct CheckItem {
    /// Our own label, which the server repeats in its reply.
    id: String,
    checksum: String,
}

#[derive(Deserialize)]
struct CheckResponse {
    results: Vec<CheckResult>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckResult {
    id: String,
    /// Present only if the server already has the file.
    asset_id: Option<String>,
}

#[derive(Deserialize)]
struct ErrorReply {
    message: String,
}

#[cfg(test)]
mod tests {
    use std::{fs, time::UNIX_EPOCH};

    use serde_json::json;
    use tempfile::TempDir;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, body_string_contains, header, method, path},
    };

    use super::*;
    use crate::{hash::hash_file, media::MediaKind};

    fn client(server: &str) -> Client {
        Client::new(&server.parse().unwrap(), "secret-key").unwrap()
    }

    /// Starts a fake server that answers every request with `response`.
    async fn server_answering(response: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(response)
            .mount(&server)
            .await;
        server
    }

    /// Creates a file with a fixed modified time. It is deleted when the returned folder is dropped.
    fn photo() -> (TempDir, MediaFile) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("IMG_1.jpg");
        fs::write(&path, "photo data").unwrap();
        let file = MediaFile {
            path,
            kind: MediaKind::Photo,
            size: 10,
            modified: UNIX_EPOCH + Duration::from_secs(1),
        };
        (folder, file)
    }

    fn checksum_of(contents: &str) -> Checksum {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("file");
        fs::write(&file, contents).unwrap();
        hash_file(&file).unwrap()
    }

    #[tokio::test]
    async fn identifies_the_user_with_the_key() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/users/me"))
            .and(header("x-api-key", "secret-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id": "u1", "name": "Admin", "email": "admin@picha.test", "isAdmin": true
            })))
            .mount(&server)
            .await;

        let user = client(&server.uri()).current_user().await.unwrap();

        assert_eq!(user.email, "admin@picha.test");
    }

    #[tokio::test]
    async fn accepts_a_user_without_a_name() {
        let reply = json!({ "id": "u1", "name": null, "email": "admin@picha.test" });
        let server = server_answering(ResponseTemplate::new(200).set_body_json(reply)).await;
        let user = client(&server.uri()).current_user().await.unwrap();
        assert_eq!(user.name, None);
    }

    #[tokio::test]
    async fn finds_only_the_files_the_server_has() {
        let (known, new) = (checksum_of("known"), checksum_of("new"));
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/assets/bulk-upload-check"))
            .and(body_json(json!({ "assets": [
                { "id": known.to_string(), "checksum": known.to_string() },
                { "id": new.to_string(), "checksum": new.to_string() },
            ]})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "results": [
                { "id": new.to_string(), "action": "accept" },
                { "id": known.to_string(), "action": "reject", "reason": "duplicate", "assetId": "a1" },
            ]})))
            .mount(&server)
            .await;

        let existing = client(&server.uri())
            .find_existing(&[known, new])
            .await
            .unwrap();

        assert_eq!(existing, HashMap::from([(known, "a1".to_owned())]));
    }

    #[tokio::test]
    async fn does_not_ask_about_an_empty_list() {
        let existing = client("http://127.0.0.1:1")
            .find_existing(&[])
            .await
            .unwrap();
        assert!(existing.is_empty());
    }

    #[tokio::test]
    async fn uploads_a_file_with_its_details() {
        let (_folder, file) = photo();
        let checksum = hash_file(&file.path).unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/assets"))
            .and(header("x-immich-checksum", checksum.to_string()))
            .and(body_string_contains("filename=\"IMG_1.jpg\""))
            .and(body_string_contains("photo data"))
            .and(body_string_contains("1970-01-01T00:00:01Z"))
            .respond_with(
                ResponseTemplate::new(201)
                    .set_body_json(json!({ "id": "a1", "status": "created" })),
            )
            .mount(&server)
            .await;

        let upload = client(&server.uri()).upload(&file, checksum).await.unwrap();

        let expected = Upload {
            asset_id: "a1".to_owned(),
            status: UploadStatus::Created,
        };
        assert_eq!(upload, expected);
    }

    #[tokio::test]
    async fn reports_a_file_that_disappeared() {
        let (folder, file) = photo();
        let checksum = hash_file(&file.path).unwrap();
        folder.close().unwrap();

        let error = client("http://host")
            .upload(&file, checksum)
            .await
            .unwrap_err();

        assert!(matches!(error, ImmichError::OpenFile(_)));
    }

    #[tokio::test]
    async fn reports_a_rejected_key() {
        let server = server_answering(ResponseTemplate::new(401)).await;
        let error = client(&server.uri()).current_user().await.unwrap_err();
        assert!(matches!(error, ImmichError::Unauthorised));
    }

    #[tokio::test]
    async fn passes_on_the_reason_for_a_refusal() {
        let reply = json!({ "message": "Missing required permission: user.read" });
        let server = server_answering(ResponseTemplate::new(403).set_body_json(reply)).await;
        let error = client(&server.uri()).current_user().await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "the server refused the request (403 Forbidden): Missing required permission: user.read"
        );
    }

    #[tokio::test]
    async fn reports_a_reply_that_is_not_immich() {
        let page = ResponseTemplate::new(200).set_body_string("<html>Welcome</html>");
        let server = server_answering(page).await;
        let error = client(&server.uri()).current_user().await.unwrap_err();
        assert!(matches!(error, ImmichError::UnexpectedReply(_)));
    }

    #[tokio::test]
    async fn does_not_follow_redirects() {
        let target = server_answering(ResponseTemplate::new(200)).await;
        let redirect = ResponseTemplate::new(302).insert_header("location", target.uri());
        let server = server_answering(redirect).await;

        let error = client(&server.uri()).current_user().await.unwrap_err();

        assert!(matches!(error, ImmichError::Refused { .. }));
        assert!(target.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn reports_an_unreachable_server() {
        let error = client("http://127.0.0.1:1")
            .current_user()
            .await
            .unwrap_err();
        assert!(matches!(error, ImmichError::Network(_)));
    }

    #[test]
    fn accepts_only_web_addresses() {
        assert!(parse_address("http://localhost:2283").is_ok());
        assert!(parse_address("https://photos.example.com").is_ok());
        assert_eq!(parse_address("localhost:2283"), Err(AddressError::NotWeb));
        assert!(matches!(
            parse_address("photos.example.com"),
            Err(AddressError::Malformed(_))
        ));
    }

    #[test]
    fn accepts_an_address_with_or_without_a_trailing_slash() {
        for address in ["http://host/immich", "http://host/immich/"] {
            assert_eq!(client(address).api_url, "http://host/immich/api");
        }
    }

    #[test]
    fn debug_output_hides_the_key() {
        let output = format!("{:?}", client("http://host"));
        assert!(!output.contains("secret-key"), "{output}");
    }

    #[test]
    fn only_plain_http_to_another_computer_is_exposed() {
        for (address, expected) in [
            ("http://192.168.1.5:2283", true),
            ("http://photos.example.com", true),
            ("https://photos.example.com", false),
            ("http://localhost:2283", false),
            ("http://127.0.0.1:2283", false),
            ("http://[::1]:2283", false),
        ] {
            assert_eq!(is_exposed(&address.parse().unwrap()), expected, "{address}");
        }
    }
}
