//! Feeds random files to all of the telemetry reader. Run it from `crates/telemetry` with
//! `cargo +nightly fuzz run video`.
#![no_main]

use std::io::Cursor;

use libfuzzer_sys::fuzz_target;
use picha_telemetry::{Recording, export::Format, track::totals};

fuzz_target!(|video: &[u8]| {
    if let Ok(mut recording) = Recording::read(&mut Cursor::new(video)) {
        recording.append(recording.clone());
        for format in [Format::Gpx, Format::Csv, Format::GeoJson] {
            format.write(&recording, &mut Vec::new()).unwrap();
        }
        let _ = totals(&recording.stretches());
    }
});
