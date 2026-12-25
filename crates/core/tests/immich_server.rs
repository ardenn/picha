//! Tests against the throwaway server from `dev/reset.sh`, using the settings in `dev/.env.test`.
//!
//! They are ignored by default. To run them:
//! `(set -a; . dev/.env.test; cargo nextest run -p picha-core --run-ignored only)`

use std::{env, fs};

use picha_core::{hash::hash_file, immich::Client};

fn client(api_key: &str) -> Client {
    let server = env::var("IMMICH_URL").expect("IMMICH_URL is set");
    Client::new(&server.parse().unwrap(), api_key).unwrap()
}

fn api_key() -> String {
    env::var("IMMICH_API_KEY").expect("IMMICH_API_KEY is set")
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
