//! Reading what a GoPro's sensors recorded alongside a video.

pub mod chapters;
pub mod export;
pub mod gpmf;
pub mod mp4;
pub mod recording;
pub mod series;
pub mod track;

pub use recording::{Fix, GpsPoint, Reading, Recording};
