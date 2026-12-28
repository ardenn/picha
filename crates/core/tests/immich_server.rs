//! Tests against the throwaway server from `dev/reset.sh`, using the settings in `dev/.env.test`.
//!
//! They are ignored by default. To run them:
//! `(set -a; . dev/.env.test; cargo nextest run -p picha-core --run-ignored only)`

use std::{env, fs, time::SystemTime};

use picha_core::{
    hash::hash_file,
    immich::{Client, UploadStatus},
    scan::scan,
};
use tokio::sync::watch;

fn client(api_key: &str) -> Client {
    let server = env::var("PICHA_IMMICH_URL").expect("PICHA_IMMICH_URL is set");
    Client::new(&server.parse().unwrap(), api_key).unwrap()
}

fn api_key() -> String {
    env::var("PICHA_IMMICH_API_KEY").expect("PICHA_IMMICH_API_KEY is set")
}

#[tokio::test]
#[ignore = "needs the test server"]
async fn identifies_the_test_user() {
    let user = client(&api_key()).current_user().await.unwrap();
    assert_eq!(user.email, "admin@picha.test");
}

#[tokio::test]
#[ignore = "needs the test server"]
async fn rejects_a_wrong_key() {
    let error = client("wrong").current_user().await.unwrap_err();
    assert_eq!(error.to_string(), "the server did not accept the API key");
}

#[tokio::test]
#[ignore = "needs the test server"]
async fn does_not_find_a_file_it_never_received() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("never-uploaded");
    fs::write(&file, "never uploaded to any server").unwrap();
    let checksum = hash_file(&file).unwrap();

    let existing = client(&api_key()).find_existing(&[checksum]).await.unwrap();

    assert!(existing.is_empty());
}

#[tokio::test]
#[ignore = "needs the test server"]
async fn uploads_a_file_only_once() {
    let folder = tempfile::tempdir().unwrap();
    // Different contents on every run, or the first upload would be a duplicate too.
    let contents = format!("not really a photo {:?}", SystemTime::now());
    fs::write(folder.path().join("test upload é.jpg"), contents).unwrap();
    let file = scan(folder.path()).next().unwrap().unwrap();
    let checksum = hash_file(&file.path).unwrap();
    let client = client(&api_key());

    let first = client
        .upload(&file, checksum, watch::Sender::new(0))
        .await
        .unwrap();
    let second = client
        .upload(&file, checksum, watch::Sender::new(0))
        .await
        .unwrap();
    let existing = client.find_existing(&[checksum]).await.unwrap();

    assert_eq!(first.status, UploadStatus::Created);
    assert_eq!(second.status, UploadStatus::Duplicate);
    assert_eq!(second.asset_id, first.asset_id);
    assert_eq!(existing.get(&checksum), Some(&first.asset_id));
}
