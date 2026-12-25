//! The Picha GUI.

mod app;
mod progress;

use std::env;

use anyhow::Context;
use picha_core::immich::{Client, parse_address};
use relm4::RelmApp;

use crate::app::App;

fn main() {
    RelmApp::new("dev.makalila.Picha").run::<App>(connect());
}

/// Prepares a client from the `PICHA_IMMICH_URL` and `PICHA_IMMICH_API_KEY` environment variables.
fn connect() -> anyhow::Result<Client> {
    let address = env::var("PICHA_IMMICH_URL").context("could not read PICHA_IMMICH_URL")?;
    let api_key =
        env::var("PICHA_IMMICH_API_KEY").context("could not read PICHA_IMMICH_API_KEY")?;
    Ok(Client::new(&parse_address(&address)?, &api_key)?)
}
