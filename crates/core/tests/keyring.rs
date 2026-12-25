//! Tests against the real desktop keyring, using a server that can't exist. Ignored by default.
//!
//! To run them: `cargo nextest run -p picha-core --test keyring --run-ignored only`

use picha_core::{
    ServerName,
    immich::Url,
    keyring::{ApiKey, delete_api_key, load_api_key, save_api_key},
};

#[tokio::test]
#[ignore = "needs a desktop keyring"]
async fn saves_replaces_and_deletes_a_key() {
    let name: ServerName = "picha-test".parse().unwrap();
    let address: Url = "http://picha-test.invalid".parse().unwrap();
    let other: Url = "http://picha-other.invalid".parse().unwrap();
    let key = |text: &str| ApiKey::new(text.to_owned());

    save_api_key(&name, &address, &key("first")).await.unwrap();
    save_api_key(&name, &address, &key("second")).await.unwrap();
    let saved = load_api_key(&name, &address).await;
    let elsewhere = load_api_key(&name, &other).await;
    // Deleted before checking anything, so that a failure doesn't leave the key behind.
    delete_api_key(&name, &address).await.unwrap();
    let after_deleting = load_api_key(&name, &address).await;

    assert_eq!(saved.unwrap(), Some(key("second")));
    assert_eq!(elsewhere.unwrap(), None);
    assert_eq!(after_deleting.unwrap(), None);
}
