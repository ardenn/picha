//! Feeds random packets to the GPMF reader. Run it from `crates/telemetry` with `cargo +nightly fuzz run packet`.
#![no_main]

use libfuzzer_sys::fuzz_target;
use picha_telemetry::gpmf::{Items, read_items};

fuzz_target!(|packet: &[u8]| read_all(read_items(packet)));

fn read_all(items: Items) {
    let mut types = String::new();
    for item in items.flatten() {
        let _ = item.rows(&types);
        types = item.text().unwrap_or(types);
        read_all(item.children());
    }
}
