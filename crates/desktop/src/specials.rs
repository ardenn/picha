//! Showing what is special about videos: a label on each in the lists, and rows in the details panel.

use std::path::PathBuf;

use adw::prelude::*;
use picha_core::{
    CancellationToken,
    database::Database,
    scan::MediaFile,
    special::{self, Pace, Special, SpecialError},
};
use relm4::{adw, gtk};
use tracing::warn;

use crate::viewer::Speed;

/// The labels of some videos. One that isn't special has an empty label.
pub type Labelled = Vec<(PathBuf, String)>;

/// Finds the labels of the videos among `files`, which are in `folder`, and passes them on a few at a time. Stops when
/// `cancel` is cancelled, or when `on_batch` returns `false`.
///
/// Can read every video, so it has to run in the background.
pub fn find_labels(
    folder: &std::path::Path,
    files: &[MediaFile],
    cancel: &CancellationToken,
    on_batch: impl Fn(Labelled) -> bool,
) {
    let result = Database::open_default()
        .map_err(SpecialError::from)
        .and_then(|database| {
            special::find(&database, folder, files, |found| {
                let labelled = found
                    .into_iter()
                    .map(|(path, specials)| (path, label(&specials).unwrap_or_default()))
                    .collect();
                !cancel.is_cancelled() && on_batch(labelled)
            })
        });
    if let Err(error) = result {
        warn!(
            "could not look for special videos: {:#}",
            anyhow::Error::from(error)
        );
    }
}

/// The label for a video, about the first thing that has one.
fn label(specials: &[Special]) -> Option<String> {
    specials.iter().find_map(|special| match special {
        Special::SlowMotion { frame_rate, .. } => Some(format!("Slo-Mo · {frame_rate:.0} fps")),
        Special::TimeWarp { speed: Some(speed) } => Some(format!("TimeWarp {speed}×")),
        Special::TimeWarp { speed: None } => Some("TimeWarp".to_owned()),
        Special::TimeLapse { pace: Some(pace) } => Some(format!("Time Lapse {:.0}×", pace.speed)),
        Special::TimeLapse { pace: None } => Some("Time Lapse".to_owned()),
        // Nearly every video by a GoPro has it, so a label would say nothing.
        Special::Telemetry => None,
    })
}

/// Makes a row for the details panel. Calls `on_click` when its button is clicked, if it has one.
pub fn row(special: &Special, on_click: impl Fn() + 'static) -> adw::ActionRow {
    let (title, subtitle) = describe(special);
    // A row with a title, a smaller line below it, and room for buttons at the end.
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .build();
    let action = match special {
        Special::SlowMotion { .. } => Some("Play Slowly"),
        Special::Telemetry => Some("Show"),
        Special::TimeWarp { .. } | Special::TimeLapse { .. } => None,
    };
    if let Some(action) = action {
        let button = gtk::Button::builder()
            .label(action)
            .valign(gtk::Align::Center)
            .build();
        button.connect_clicked(move |_| on_click());
        row.add_suffix(&button);
    }
    row
}

fn describe(special: &Special) -> (&'static str, String) {
    match special {
        Special::SlowMotion {
            frame_rate,
            is_burst,
        } => {
            let slower = Speed::Slow.divisor(*frame_rate);
            (
                if *is_burst {
                    "Burst Slo-Mo"
                } else {
                    "Slow Motion"
                },
                format!("{frame_rate:.0} fps · {slower}× slower"),
            )
        }
        Special::TimeWarp { speed: Some(speed) } => ("TimeWarp", format!("{speed}× faster")),
        Special::TimeWarp { speed: None } => ("TimeWarp", "Sped up automatically".to_owned()),
        Special::TimeLapse { pace: Some(pace) } => ("Time Lapse", describe_pace(*pace)),
        Special::TimeLapse { pace: None } => ("Time Lapse", "Photos taken at intervals".to_owned()),
        Special::Telemetry => ("Telemetry", "Recorded by the camera’s sensors".to_owned()),
    }
}

fn describe_pace(pace: Pace) -> String {
    let photos = pace.photos_per_second;
    let interval = if photos < 1.0 {
        format!("1 photo every {:.0} seconds", 1.0 / photos)
    } else {
        format!("{photos:.0} photos a second")
    };
    format!("{interval} · {:.0}× faster", pace.speed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slow_motion(frame_rate: f64, is_burst: bool) -> Special {
        Special::SlowMotion {
            frame_rate,
            is_burst,
        }
    }

    #[test]
    fn labels_the_first_thing_that_stands_out() {
        let label = |specials: &[Special]| label(specials).unwrap_or_default();
        assert_eq!(label(&[Special::Telemetry]), "");
        assert_eq!(
            label(&[slow_motion(119.88, true), Special::Telemetry]),
            "Slo-Mo · 120 fps"
        );
        assert_eq!(
            label(&[Special::TimeWarp { speed: Some(15) }]),
            "TimeWarp 15×"
        );
    }

    #[test]
    fn describes_how_slow_it_plays() {
        let (title, subtitle) = describe(&slow_motion(119.88, false));
        assert_eq!(
            (title, subtitle.as_str()),
            ("Slow Motion", "120 fps · 4× slower")
        );
        let (title, subtitle) = describe(&slow_motion(359.64, true));
        assert_eq!(
            (title, subtitle.as_str()),
            ("Burst Slo-Mo", "360 fps · 12× slower")
        );
    }

    #[test]
    fn describes_a_time_lapse() {
        let describe = |photos_per_second, speed| {
            describe_pace(Pace {
                photos_per_second,
                speed,
            })
        };
        assert_eq!(describe(2.0, 14.985), "2 photos a second · 15× faster");
        assert_eq!(
            describe(0.1, 299.7),
            "1 photo every 10 seconds · 300× faster"
        );
    }
}
