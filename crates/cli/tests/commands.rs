//! Runs the real `picha import` and `picha sync`, with its settings and database in a temporary folder.

use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use tempfile::TempDir;

/// Nothing listens at this address, so anything that reaches for the server fails.
const SETTINGS: &str = r#"
default = "test"

[servers.test]
name = "Test"
url = "http://127.0.0.1:9"

[import]
folder = "~/Imported"
"#;

/// A home folder, with a card in it that holds a photo, its sidecar, and a copy of the photo.
fn home_with_card() -> TempDir {
    let home = tempfile::tempdir().unwrap();
    let card = home.path().join("card");
    fs::create_dir(&card).unwrap();
    fs::write(card.join("a.jpg"), "photo").unwrap();
    fs::write(card.join("a.xmp"), "sidecar").unwrap();
    fs::write(card.join("b.jpg"), "photo").unwrap();

    let settings = home.path().join("config/picha/config.toml");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(settings, SETTINGS).unwrap();
    home
}

/// Runs `picha` in `home`, which is also where relative paths start.
fn picha(home: &Path, arguments: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_picha"))
        .args(arguments)
        .current_dir(home)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("PICHA_IMMICH_API_KEY_TEST", "key")
        .output()
        .unwrap()
}

fn last_line(output: &Output) -> String {
    let text = String::from_utf8(output.stdout.clone()).unwrap();
    text.lines().last().unwrap_or_default().to_owned()
}

#[test]
fn imports_only_what_is_new() {
    let home = home_with_card();

    let first = picha(home.path(), &["import", "card"]);
    assert!(first.status.success(), "{first:?}");
    assert_eq!(last_line(&first), "2 imported, 1 skipped, 0 failed");
    let days: Vec<_> = fs::read_dir(home.path().join("Imported"))
        .unwrap()
        .collect();
    assert_eq!(days.len(), 1);

    let second = picha(home.path(), &["import", "card"]);
    assert!(second.status.success(), "{second:?}");
    assert_eq!(last_line(&second), "0 imported, 3 skipped, 0 failed");
}

#[test]
fn a_missing_folder_is_an_error() {
    let home = home_with_card();
    for command in ["import", "sync"] {
        let output = picha(home.path(), &[command, "no-such-card"]);
        assert!(!output.status.success(), "{output:?}");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(error.contains("could not open the folder"), "{error}");
        assert!(error.contains("no-such-card"), "{error}");
    }
}

#[test]
fn syncs_the_import_folder_unless_told_otherwise() {
    let home = home_with_card();
    let before = picha(home.path(), &["sync"]);
    assert!(before.status.success(), "{before:?}");
    assert_eq!(last_line(&before), "Nothing has been imported yet");

    picha(home.path(), &["import", "card"]);
    let after = picha(home.path(), &["sync"]);
    let text = String::from_utf8(after.stdout).unwrap();
    let folder = home.path().join("Imported");
    assert!(
        text.contains(&format!("Syncing {}", folder.display())),
        "{text}"
    );
    // The sidecar isn't counted, as Immich doesn't accept those.
    assert!(text.contains("Checking 1 files"), "{text}");
}
