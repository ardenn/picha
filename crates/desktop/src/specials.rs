//! Showing what is special about videos: a label on each in the lists, and rows in the details panel.

use std::path::PathBuf;

use adw::prelude::*;
use picha_core::{
    CancellationToken,
    database::Database,
    scan::MediaFile,
    special::{self, Special, SpecialError},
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
        Special::SlowMotion { frame_rate } => Some(format!("{frame_rate:.0} fps")),
        Special::TimeWarp { speed: Some(speed) } => Some(format!("{speed}×")),
        Special::TimeWarp { speed: None } => Some("TimeWarp".to_owned()),
        Special::TimeLapse => Some("Time lapse".to_owned()),
        // Nearly every video by a GoPro has it, so a label would say nothing.
        Special::Telemetry => None,
    })
}

/// Makes a row for the details panel. Calls `on_play` when its button is clicked, if it has one.
pub fn row(special: &Special, on_play: impl Fn() + 'static) -> adw::ActionRow {
    let (title, subtitle) = describe(special);
    // A row with a title, a smaller line below it, and room for buttons at the end.
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .build();
    if matches!(special, Special::SlowMotion { .. }) {
        let button = gtk::Button::builder()
            .label("Play Slowly")
            .valign(gtk::Align::Center)
            .build();
        button.connect_clicked(move |_| on_play());
        row.add_suffix(&button);
    }
    row
}

fn describe(special: &Special) -> (&'static str, String) {
    match special {
        Special::SlowMotion { frame_rate } => {
            let slower = Speed::Slow.divisor(*frame_rate);
            (
                "Slow Motion",
                format!("{frame_rate:.0} fps · {slower}× slower"),
            )
        }
        Special::TimeWarp { speed: Some(speed) } => ("TimeWarp", format!("{speed}× faster")),
        Special::TimeWarp { speed: None } => ("TimeWarp", "Sped up automatically".to_owned()),
        Special::TimeLapse => ("Time Lapse", "Pictures taken at intervals".to_owned()),
        Special::Telemetry => ("Telemetry", "Recorded by the camera’s sensors".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SLOW_MOTION: Special = Special::SlowMotion { frame_rate: 119.88 };

    #[test]
    fn labels_the_first_thing_that_stands_out() {
        let label = |specials: &[Special]| label(specials).unwrap_or_default();
        assert_eq!(label(&[Special::Telemetry]), "");
        assert_eq!(label(&[SLOW_MOTION, Special::Telemetry]), "120 fps");
        assert_eq!(label(&[Special::TimeWarp { speed: Some(15) }]), "15×");
    }

    #[test]
    fn describes_how_slow_it_plays() {
        assert_eq!(describe(&SLOW_MOTION).1, "120 fps · 4× slower");
        let faster = Special::SlowMotion { frame_rate: 359.64 };
        assert_eq!(describe(&faster).1, "360 fps · 12× slower");
    }
}
