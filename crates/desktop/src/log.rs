//! The log, which goes to a file as well as the terminal, as the window is usually opened without one.

use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    sync::Mutex,
};

use anyhow::Context;
use directories::ProjectDirs;
use tracing::{Level, warn};
use tracing_subscriber::{
    filter::Targets, fmt, fmt::writer::MakeWriterExt, layer::SubscriberExt, util::SubscriberInitExt,
};

/// A log larger than this many bytes is put aside when Picha starts.
const MAX_SIZE: u64 = 1_000_000;

/// Starts logging. With `debug`, Picha's own code says more about what it does.
pub fn start(debug: bool) {
    let layer = fmt::layer().with_ansi(false);
    match open_default() {
        Ok(file) => tracing_subscriber::registry()
            .with(layer.with_writer(io::stderr.and(Mutex::new(file))))
            .with(filter(debug))
            .init(),
        Err(error) => {
            tracing_subscriber::registry()
                .with(layer.with_writer(io::stderr))
                .with(filter(debug))
                .init();
            warn!("only logging to the terminal: {error:#}");
        }
    }
}

fn filter(debug: bool) -> Targets {
    let own_level = if debug { Level::DEBUG } else { Level::INFO };
    // Relm4 logs every message at the levels below this one.
    Targets::new()
        .with_default(Level::WARN)
        .with_target("picha_core", own_level)
        .with_target("picha_desktop", own_level)
}

/// Opens the log of the user, usually `~/.local/state/picha/picha.log`.
fn open_default() -> anyhow::Result<File> {
    let folders =
        ProjectDirs::from("dev", "makalila", "picha").context("there is no home folder")?;
    let folder = folders
        .state_dir()
        .context("there is no folder for logs on this system")?;
    let path = folder.join("picha.log");
    open(&path).with_context(|| format!("could not open {}", path.display()))
}

/// Opens the log at `path` to add to it. One that has grown large is kept as `picha.log.old`, instead of the last.
fn open(path: &Path) -> io::Result<File> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    if fs::metadata(path).is_ok_and(|log| log.len() > MAX_SIZE) {
        fs::rename(path, old(path))?;
    }
    OpenOptions::new().create(true).append(true).open(path)
}

fn old(path: &Path) -> PathBuf {
    path.with_extension("log.old")
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn adds_to_the_log_until_it_is_large() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("state/picha.log");
        for line in ["one ", "two"] {
            open(&path).unwrap().write_all(line.as_bytes()).unwrap();
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "one two");
        assert!(!old(&path).exists());

        open(&path).unwrap().set_len(MAX_SIZE + 1).unwrap();
        open(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().len(), 0);
        assert_eq!(fs::metadata(old(&path)).unwrap().len(), MAX_SIZE + 1);
    }

    #[test]
    fn only_picha_says_more_when_debugging() {
        for (debug, target, expected) in [
            (false, "picha_desktop::app", false),
            (true, "picha_desktop::app", true),
            (true, "relm4::component", false),
        ] {
            assert_eq!(filter(debug).would_enable(target, &Level::DEBUG), expected);
        }
    }
}
