//! The ways in which Picha makes a new photo or video from another.

use serde::{Deserialize, Serialize};

/// How a file was made. The database keeps this as JSON, so its names must never change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Recipe {
    /// One frame of a video, as a photo.
    Frame {
        /// Its number, counting from 0.
        number: u32,
    },
    /// A copy of a video.
    Video {
        /// How many times as fast it plays.
        speed: u32,
        /// Whether its telemetry is drawn on top.
        telemetry: bool,
    },
}
