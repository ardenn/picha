//! Showing which files belong together: a mark on each in the library, and rows in the details panel.

use std::path::PathBuf;

use adw::prelude::*;
use picha_core::{
    recipe::Recipe,
    related::{Related, Relation, Relatives},
};
use relm4::{adw, gtk};

use crate::progress;

/// Says in a line what a file belongs to, such as `Made from GX010138.MP4`.
pub fn summary(relatives: &Relatives) -> String {
    let mut parts = Vec::new();
    let original = relatives
        .others
        .iter()
        .find(|other| other.relation == Relation::Original);
    if let Some(original) = original {
        parts.push(format!("Made from {}", progress::name(&original.path)));
    }
    if let Some(chapter) = relatives.chapter {
        parts.push(format!("Chapter {chapter} of a recording"));
    }
    let made = relatives
        .others
        .iter()
        .filter(|other| matches!(other.relation, Relation::Made(_)));
    match made.count() {
        0 => {}
        1 => parts.push("1 file made from it".to_owned()),
        count => parts.push(format!("{count} files made from it")),
    }
    parts.join(" · ")
}

/// Makes a row for the details panel about another file. Calls `on_click` with its path when it is clicked.
pub fn row(related: &Related, on_click: impl Fn(PathBuf) + 'static) -> adw::ActionRow {
    // With the class `property`, a row has a small title above the value.
    let row = adw::ActionRow::builder()
        .title(title(related.relation))
        .subtitle(progress::name(&related.path))
        // Otherwise a name with `&` or `<` in it would be taken for formatting.
        .use_markup(false)
        .activatable(true)
        .tooltip_text("Go to This File")
        .css_classes(["property"])
        .build();
    row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    let path = related.path.clone();
    row.connect_activated(move |_| on_click(path.clone()));
    row
}

fn title(relation: Relation) -> String {
    match relation {
        Relation::Original => "Made From".to_owned(),
        Relation::Chapter(chapter) => format!("Chapter {chapter}"),
        Relation::Made(Recipe::Frame { .. }) => "Saved Frame".to_owned(),
        Relation::Made(Recipe::Video { speed, telemetry }) => match (speed, telemetry) {
            (0 | 1, true) => "Video with Telemetry".to_owned(),
            (0 | 1, false) => "Copy".to_owned(),
            (_, true) => format!("Video at {speed}× with Telemetry"),
            (_, false) => format!("Video at {speed}×"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_a_file_belongs_to() {
        let related = |relation| Related {
            path: "/photos/GX010138.MP4".into(),
            relation,
        };
        let frame = Relation::Made(Recipe::Frame { number: 7 });
        let summary = |chapter, others: &[Relation]| {
            summary(&Relatives {
                chapter,
                others: others.iter().copied().map(related).collect(),
            })
        };
        assert_eq!(
            summary(None, &[Relation::Original]),
            "Made from GX010138.MP4"
        );
        assert_eq!(
            summary(Some(2), &[Relation::Chapter(1), frame]),
            "Chapter 2 of a recording · 1 file made from it"
        );
        assert_eq!(summary(None, &[frame, frame]), "2 files made from it");
    }

    #[test]
    fn says_how_a_video_was_made() {
        let title = |speed, telemetry| title(Relation::Made(Recipe::Video { speed, telemetry }));
        assert_eq!(title(8, false), "Video at 8×");
        assert_eq!(title(15, true), "Video at 15× with Telemetry");
        assert_eq!(title(1, true), "Video with Telemetry");
    }
}
