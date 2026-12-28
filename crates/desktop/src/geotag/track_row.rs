//! A track in the list on the page.

use std::path::PathBuf;

use adw::prelude::*;
use jiff::tz::TimeZone;
use picha_core::gpx::Track;
use relm4::{
    FactorySender, adw, gtk,
    prelude::{DynamicIndex, FactoryComponent},
};

use super::session::write_span;

#[derive(Debug)]
pub struct TrackRow {
    pub path: PathBuf,
    pub track: Track,
}

#[derive(Debug)]
pub enum Output {
    Remove(DynamicIndex),
}

#[relm4::factory(pub)]
impl FactoryComponent for TrackRow {
    type Init = (PathBuf, Track);
    type Input = ();
    type Output = Output;
    type CommandOutput = ();
    type ParentWidget = adw::ExpanderRow;

    view! {
        // A list row with a title and subtitle, and room for widgets at either end.
        adw::ActionRow {
            // Otherwise an `&` in a name would be read as markup.
            set_use_markup: false,
            set_title: &self.name(),
            set_title_lines: 1,
            set_subtitle: &self.summary(),
            set_tooltip_text: self.path.to_str(),

            add_suffix = &gtk::Button {
                set_icon_name: "window-close-symbolic",
                set_tooltip_text: Some("Don't Use This Track"),
                set_valign: gtk::Align::Center,
                add_css_class: "flat",
                connect_clicked[sender, index] => move |_| {
                    // Only fails if the page has been closed.
                    let _ = sender.output(Output::Remove(index.clone()));
                },
            },
        }
    }

    fn init_model(
        (path, track): Self::Init,
        _index: &DynamicIndex,
        _sender: FactorySender<Self>,
    ) -> Self {
        Self { path, track }
    }
}

impl TrackRow {
    pub fn name(&self) -> String {
        let name = self.path.file_name().unwrap_or_default();
        name.to_string_lossy().into_owned()
    }

    fn summary(&self) -> String {
        let points = match self.track.points().len() {
            1 => "1 point".to_owned(),
            count => format!("{count} points"),
        };
        match self.track.span() {
            Some(span) => format!("{points} · {}", write_span(span, &TimeZone::system())),
            None => points,
        }
    }
}
