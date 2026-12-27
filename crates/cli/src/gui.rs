//! Opening the GUI, which is a separate program so that this one works without a desktop.

use std::{
    env,
    io::ErrorKind,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, bail};
use picha_core::ServerId;

const PROGRAM: &str = "picha-desktop";
const HINT: &str = "To sync from the terminal, use `picha sync <folder>`.";

/// Starts the GUI and returns without waiting for it to close. It uses the default server unless one is given.
pub fn open(server: Option<&ServerId>, debug: bool) -> anyhow::Result<()> {
    if !has_display() {
        bail!("there is no display to open the Picha GUI on. {HINT}");
    }
    let this_program = env::current_exe().context("could not find where picha is installed")?;
    let mut command = Command::new(locate(&this_program));
    if let Some(id) = server {
        command.args(["--server", &id.to_string()]);
    }
    if debug {
        command.arg("--debug");
    }
    let started = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // In a process group of its own, so that Ctrl+C in this terminal doesn't close the GUI.
        .process_group(0)
        .spawn();
    match started {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            bail!("the Picha GUI isn't installed. {HINT}")
        }
        Err(error) => Err(error).context("could not open the Picha GUI"),
    }
}

fn has_display() -> bool {
    ["WAYLAND_DISPLAY", "DISPLAY"]
        .iter()
        .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()))
}

/// Prefers the GUI program next to this one, so that both come from the same version. Otherwise returns the bare
/// name, which is looked up in `PATH`.
fn locate(this_program: &Path) -> PathBuf {
    let beside = this_program.with_file_name(PROGRAM);
    if beside.is_file() {
        beside
    } else {
        PathBuf::from(PROGRAM)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn prefers_the_program_beside_this_one() {
        let folder = tempfile::tempdir().unwrap();
        let this_program = folder.path().join("picha");
        assert_eq!(locate(&this_program), Path::new(PROGRAM));

        let beside = folder.path().join(PROGRAM);
        fs::write(&beside, "").unwrap();
        assert_eq!(locate(&this_program), beside);
    }
}
