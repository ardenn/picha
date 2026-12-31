//! Talking to an Immich server.

mod error;
mod stall;

use std::{collections::HashMap, net::IpAddr, time::Duration};

use jiff::Timestamp;

pub use reqwest::Url;
use reqwest::{
    Body, RequestBuilder, Response, StatusCode,
    header::{HeaderMap, HeaderName, HeaderValue},
    multipart::{Form, Part},
    redirect,
};
use serde::{Deserialize, Serialize};
use tokio::{fs::File, sync::watch};
use tokio_util::io::ReaderStream;

pub use self::error::{AddressError, ImmichError};
use self::stall::{Patience, WatchedFile, stalled};
use crate::{hash::Checksum, scan::MediaFile};

// `from_static` only accepts lowercase names. HTTP ignores their case.
const X_API_KEY: HeaderName = HeaderName::from_static("x-api-key");
const X_IMMICH_CHECKSUM: HeaderName = HeaderName::from_static("x-immich-checksum");
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// For requests that send and receive a small amount of JSON.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const UPLOAD_PATIENCE: Patience = Patience {
    sending: Duration::from_mins(1),
    answer: Duration::from_mins(5),
};
/// The most assets that Immich lists at once.
const SEARCH_PAGE: u32 = 1000;
/// How much of a file is read at a time during an upload: 64 KiB.
const UPLOAD_CHUNK: usize = 64 * 1024;

/// The permissions an API key needs, and what each is for.
pub const PERMISSIONS: [(&str, &str); 3] = [
    ("user.read", "Checking the key, and showing whose it is"),
    (
        "asset.upload",
        "Asking which files Immich has, and uploading",
    ),
    (
        "asset.read",
        "Finding photos that were uploaded before you used Picha",
    ),
];
/// The permission that includes all others.
const EVERYTHING: &str = "all";
/// How Immich begins the message about an API key that may not do something. The permission comes after it.
const MISSING_PERMISSION: &str = "Missing required permission: ";

/// A connection to one Immich server as one user. Cloning is cheap: clones share the same connections.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    /// Without a trailing slash.
    api_url: String,
    upload_patience: Patience,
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

/// A photo or video on the server.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asset {
    pub id: String,
    #[serde(rename = "originalFileName")]
    pub name: String,
    /// The time in the place it was taken, which the server writes as if it were UTC.
    #[serde(rename = "localDateTime")]
    pub local: Timestamp,
    /// When it was taken, or when the file was made if that isn't known.
    #[serde(rename = "fileCreatedAt")]
    pub created: Timestamp,
    pub is_trashed: bool,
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
        Ok(Self {
            http,
            api_url,
            upload_patience: UPLOAD_PATIENCE,
        })
    }

    /// Makes sure that the API key works and has all of [`PERMISSIONS`], and returns the user it belongs to.
    ///
    /// # Errors
    ///
    /// Returns an error if the server can't be reached or rejects the key, or if the key lacks a permission.
    pub async fn check_key(&self) -> Result<User, ImmichError> {
        // Needs no permission itself.
        let request = self
            .http
            .get(format!("{}/api-keys/me", self.api_url))
            .timeout(REQUEST_TIMEOUT);
        let key: KeyReply = send(request).await?.json().await?;
        let has = |name: &str| key.permissions.iter().any(|known| known == name);
        let missing: Vec<_> = PERMISSIONS
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| !has(name) && !has(EVERYTHING))
            .collect();
        if !missing.is_empty() {
            return Err(ImmichError::LacksPermissions(missing));
        }
        self.current_user().await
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

    /// Lists what was taken between these moments, including what is in the bin. Needs the permission `asset.read`.
    ///
    /// # Errors
    ///
    /// Returns an error if the server can't be reached or refuses the request.
    pub async fn find_taken_between(
        &self,
        after: Timestamp,
        before: Timestamp,
    ) -> Result<Vec<Asset>, ImmichError> {
        let mut assets = Vec::new();
        let mut page = Some(1);
        while let Some(number) = page {
            let search = SearchRequest {
                taken_after: after,
                taken_before: before,
                with_deleted: true,
                size: SEARCH_PAGE,
                page: number,
            };
            let request = self
                .http
                .post(format!("{}/search/metadata", self.api_url))
                .json(&search)
                .timeout(REQUEST_TIMEOUT);
            let response: SearchResponse = send(request).await?.json().await?;
            assets.extend(response.assets.items);
            page = response
                .assets
                .next_page
                .and_then(|next| next.parse().ok())
                // Otherwise a server that repeats itself would never let this end.
                .filter(|next| *next > number);
        }
        Ok(assets)
    }

    /// Uploads a file, streaming it from disk. There is no overall time limit, as a large file can take
    /// hours, but it fails if nothing moves for a while.
    ///
    /// Dropping the future ends the upload. The server may still have received the whole file by then.
    ///
    /// `sent` is told how many bytes of the file have been sent, which runs slightly ahead of what the server has. It is
    /// dropped once the whole file is sent.
    ///
    /// The server stores the modified time as the capture date only if the file's own metadata has none.
    ///
    /// # Errors
    ///
    /// Returns an error if the file can't be read, the server can't be reached or stops responding, or it
    /// refuses the file.
    pub async fn upload(
        &self,
        file: &MediaFile,
        checksum: Checksum,
        sent: watch::Sender<u64>,
    ) -> Result<Upload, ImmichError> {
        let modified = Timestamp::try_from(file.modified)?.to_string();
        let opened = File::open(&file.path)
            .await
            .map_err(ImmichError::OpenFile)?;
        let metadata = opened.metadata().await.map_err(ImmichError::OpenFile)?;
        let name = file.path.file_name().unwrap_or_default().to_string_lossy();
        let sent_receiver = sent.subscribe();
        let watched = WatchedFile::new(opened, sent);
        let body = Body::wrap_stream(ReaderStream::with_capacity(watched, UPLOAD_CHUNK));
        let part = Part::stream_with_length(body, metadata.len()).file_name(name.into_owned());
        let form = Form::new()
            .text("fileCreatedAt", modified.clone())
            .text("fileModifiedAt", modified)
            .part("assetData", part);
        let request = self
            .http
            .post(format!("{}/assets", self.api_url))
            // Lets the server recognise a duplicate before receiving the file.
            .header(X_IMMICH_CHECKSUM, checksum.to_string())
            .multipart(form);
        tokio::select! {
            result = async { Ok(send(request).await?.json().await?) } => result,
            error = stalled(sent_receiver, self.upload_patience) => Err(error),
        }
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
    if matches!(
        status,
        StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT
    ) {
        return Err(ImmichError::NotReady);
    }
    let message = match response.json::<ErrorReply>().await {
        Ok(reply) => reply.message,
        Err(_) => "no reason given".to_owned(),
    };
    if status == StatusCode::FORBIDDEN {
        let permission = message.strip_prefix(MISSING_PERMISSION);
        let permission = permission.map(str::to_owned);
        return Err(ImmichError::Forbidden { permission });
    }
    Err(ImmichError::Refused { status, message })
}

#[derive(Deserialize)]
struct KeyReply {
    permissions: Vec<String>,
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchRequest {
    taken_after: Timestamp,
    taken_before: Timestamp,
    with_deleted: bool,
    size: u32,
    page: u32,
}

#[derive(Deserialize)]
struct SearchResponse {
    assets: SearchPage,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchPage {
    items: Vec<Asset>,
    /// The number of the next page, as text.
    next_page: Option<String>,
}

#[derive(Deserialize)]
struct ErrorReply {
    message: String,
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        future::pending,
        time::{Instant, UNIX_EPOCH},
    };

    use serde_json::json;
    use tempfile::TempDir;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        time::sleep,
    };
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

    /// Checks a key with these permissions, on a server that knows its user.
    async fn check_key_with(permissions: &[&str]) -> Result<User, ImmichError> {
        let server = MockServer::start().await;
        let user = json!({ "id": "u1", "name": "Admin", "email": "admin@picha.test" });
        let key = json!({ "id": "k1", "name": "Picha", "permissions": permissions });
        for (address, reply) in [("/api/users/me", user), ("/api/api-keys/me", key)] {
            Mock::given(method("GET"))
                .and(path(address))
                .respond_with(ResponseTemplate::new(200).set_body_json(reply))
                .mount(&server)
                .await;
        }
        client(&server.uri()).check_key().await
    }

    #[tokio::test]
    async fn accepts_a_key_with_all_it_needs() {
        let enough = ["asset.read", "asset.upload", "user.read", "album.read"];
        assert!(check_key_with(&enough).await.is_ok());
        assert!(check_key_with(&["all"]).await.is_ok());
    }

    #[tokio::test]
    async fn names_every_permission_a_key_lacks() {
        let error = check_key_with(&["asset.upload"]).await.unwrap_err();
        assert!(error.is_forbidden());
        assert_eq!(
            error.to_string(),
            "the API key lacks the permissions user.read and asset.read. Edit the key in Immich, or create another"
        );
        let error = check_key_with(&["asset.upload", "user.read"]).await;
        let message = error.unwrap_err().to_string();
        assert!(message.starts_with("the API key lacks the permission asset.read."));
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
    async fn lists_every_page_of_what_was_taken() {
        let server = MockServer::start().await;
        for (page, name, next) in [(1, "a.jpg", Some("2")), (2, "b.jpg", None)] {
            Mock::given(method("POST"))
                .and(path("/api/search/metadata"))
                .and(body_json(json!({
                    "takenAfter": "2026-10-10T00:00:00Z", "takenBefore": "2026-10-12T00:00:00Z",
                    "withDeleted": true, "size": 1000, "page": page,
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "assets": {
                    "count": 1, "nextPage": next, "items": [{
                        "id": name, "originalFileName": name, "isTrashed": false,
                        "localDateTime": "2026-10-11T09:42:17.870Z", "fileCreatedAt": "2026-10-11T06:42:17.870Z",
                    }],
                }})))
                .mount(&server)
                .await;
        }
        let assets = client(&server.uri())
            .find_taken_between(
                "2026-10-10T00:00:00Z".parse().unwrap(),
                "2026-10-12T00:00:00Z".parse().unwrap(),
            )
            .await
            .unwrap();
        let names: Vec<_> = assets.iter().map(|asset| asset.name.as_str()).collect();
        assert_eq!(names, ["a.jpg", "b.jpg"]);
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

        let (sent, sent_receiver) = watch::channel(0);
        let upload = client(&server.uri())
            .upload(&file, checksum, sent)
            .await
            .unwrap();

        assert_eq!(*sent_receiver.borrow(), 10);
        let expected = Upload {
            asset_id: "a1".to_owned(),
            status: UploadStatus::Created,
        };
        assert_eq!(upload, expected);
    }

    /// Uploads 40 MB, which is more than the network holds while nobody reads it, to a server that behaves like
    /// `serve`.
    async fn upload_to(serve: impl AsyncFnOnce(&mut TcpStream)) -> Result<Upload, ImmichError> {
        let (_folder, mut file) = photo();
        file.size = 40_000_000;
        let contents = fs::File::create(&file.path).unwrap();
        contents.set_len(file.size).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = client(&format!("http://{}", listener.local_addr().unwrap()));
        client.upload_patience = Patience {
            sending: Duration::from_millis(500),
            answer: Duration::from_secs(1),
        };
        let server = async {
            let (mut connection, _) = listener.accept().await.unwrap();
            serve(&mut connection).await;
            // Keeps the connection open.
            pending::<()>().await;
        };
        let checksum = checksum_of("anything");
        tokio::select! {
            result = client.upload(&file, checksum, watch::Sender::new(0)) => result,
            () = server => unreachable!("it never ends"),
        }
    }

    /// Reads a request for as long as more of it arrives, in pieces with a pause after each.
    async fn read_request(connection: &mut TcpStream, pause: Duration) {
        let mut piece = vec![0; 1_000_000];
        let mut received = 0;
        while received < 40_000_000 {
            received += connection.read(&mut piece).await.unwrap();
            sleep(pause).await;
        }
    }

    #[tokio::test]
    async fn gives_up_on_an_upload_that_stops_moving() {
        let result = upload_to(async |connection| {
            connection.read_exact(&mut [0; 1000]).await.unwrap();
        });
        assert!(matches!(result.await, Err(ImmichError::Stalled)));
    }

    #[tokio::test]
    async fn waits_for_a_slow_upload_that_keeps_moving() {
        let start = Instant::now();
        let result = upload_to(async |connection| {
            read_request(connection, Duration::from_millis(20)).await;
            let body = r#"{"id":"a1","status":"created"}"#;
            let answer = format!(
                "HTTP/1.1 201 Created\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            );
            connection.write_all(answer.as_bytes()).await.unwrap();
        });
        assert_eq!(result.await.unwrap().status, UploadStatus::Created);
        assert!(start.elapsed() > Duration::from_millis(500));
    }

    #[tokio::test]
    async fn gives_up_on_a_server_that_never_answers() {
        let result = upload_to(async |connection| {
            read_request(connection, Duration::ZERO).await;
        });
        assert!(matches!(result.await, Err(ImmichError::NoAnswer)));
    }

    #[tokio::test]
    async fn reports_a_file_that_disappeared() {
        let (folder, file) = photo();
        let checksum = hash_file(&file.path).unwrap();
        folder.close().unwrap();

        let error = client("http://host")
            .upload(&file, checksum, watch::Sender::new(0))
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
    async fn names_the_permission_that_is_missing() {
        let reply = json!({ "message": "Missing required permission: user.read" });
        let server = server_answering(ResponseTemplate::new(403).set_body_json(reply)).await;
        let error = client(&server.uri()).current_user().await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "the API key isn't allowed to do this; it needs the permission user.read"
        );
        assert!(!error.is_temporary());
    }

    #[tokio::test]
    async fn passes_on_the_reason_for_a_refusal() {
        let reply = json!({ "message": "No space left" });
        let server = server_answering(ResponseTemplate::new(400).set_body_json(reply)).await;
        let error = client(&server.uri()).current_user().await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "the server refused the request (400 Bad Request): No space left"
        );
    }

    #[tokio::test]
    async fn tells_a_proxy_without_immich() {
        let server = server_answering(ResponseTemplate::new(502)).await;
        let error = client(&server.uri()).current_user().await.unwrap_err();
        assert!(matches!(error, ImmichError::NotReady));
    }

    #[tokio::test]
    async fn tells_a_name_that_does_not_exist() {
        // Reserved for names that never do.
        let client = client("http://immich.invalid");
        let error = client.current_user().await.unwrap_err();
        assert!(matches!(error, ImmichError::UnknownHost), "{error:?}");
    }

    #[tokio::test]
    async fn reports_a_reply_that_is_not_immich() {
        let page = ResponseTemplate::new(200).set_body_string("<html>Welcome</html>");
        let server = server_answering(page).await;
        let error = client(&server.uri()).current_user().await.unwrap_err();
        assert!(matches!(error, ImmichError::UnexpectedReply));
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
        assert!(matches!(error, ImmichError::Unreachable));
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
