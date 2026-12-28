//! Feeds random files to all of the telemetry reader. Run it from `crates/telemetry` with
//! `cargo +nightly fuzz run video`.
#![no_main]

use std::io::Cursor;

use libfuzzer_sys::fuzz_target;
use picha_telemetry::{Recording, export};

fuzz_target!(|video: &[u8]| {
    if let Ok(mut recording) = Recording::read(&mut Cursor::new(video)) {
        recording.append(recording.clone());
        export::write_gpx(&recording, &mut Vec::new()).unwrap();
        export::write_csv(&recording, &mut Vec::new()).unwrap();
        export::write_geojson(&recording, &mut Vec::new()).unwrap();
    }
});
