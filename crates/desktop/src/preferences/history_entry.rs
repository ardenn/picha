//! A change to metadata in the preferences, which can be undone.

use adw::prelude::*;
use jiff::ZonedDateTime;
use picha_core::database::{EditBatch, EditState};
use relm4::{
    FactorySender, adw, gtk,
    prelude::{DynamicIndex, FactoryComponent},
};

use crate::details::items;

#[derive(Debug)]
pub struct HistoryEntry {
    batch: EditBatch,
}

#[derive(Debug)]
pub enum Output {
    Undo(EditBatch),
}

#[relm4::factory(pub)]
impl FactoryComponent for HistoryEntry {
    type Init = EditBatch;
    type Input = ();
    type Output = Output;
    type CommandOutput = ();
    type ParentWidget = adw::PreferencesGroup;

    view! {
        // A list row with a title and subtitle, and room for widgets at either end.
        adw::ActionRow {
            set_use_markup: false,
            set_title: &self.batch.description,
            set_subtitle: &summary(&self.batch, &ZonedDateTime::now()),

            add_suffix = &gtk::Button {
                set_label: "Undo",
                set_valign: gtk::Align::Center,
                set_sensitive: self.batch.state == EditState::InPlace,
                connect_clicked[sender, batch = self.batch.clone()] => move |_| {
                    // Only fails if the dialog has been closed.
                    let _ = sender.output(Output::Undo(batch.clone()));
                },
            },
        }
    }

    fn init_model(batch: EditBatch, _index: &DynamicIndex, _sender: FactorySender<Self>) -> Self {
        Self { batch }
    }
}

/// Says how many files were changed and when, and why that can't be undone if so.
fn summary(batch: &EditBatch, now: &ZonedDateTime) -> String {
    let time = batch.created_at.to_zoned_datetime(now.time_zone().clone());
    let format = if time.date() == now.date() {
        "Today, %H:%M"
    } else {
        "%-d %b %Y, %H:%M"
    };
    let files = items(usize::try_from(batch.files).unwrap_or(usize::MAX));
    let state = match batch.state {
        EditState::InPlace => "",
        EditState::Undone => " · undone",
        EditState::Uploaded => " · uploaded, can't be undone",
    };
    format!("{files} · {}{state}", time.strftime(format))
}

#[cfg(test)]
mod tests {
    use jiff::tz::TimeZone;

    use super::*;

    #[test]
    fn says_when_and_whether_it_can_be_undone() {
        let now = "2026-12-28T12:00:00Z".parse::<jiff::Timestamp>().unwrap();
        let now = now.to_zoned_datetime(TimeZone::UTC);
        let mut batch = EditBatch {
            id: 1,
            description: "Shift Time, −37 s".to_owned(),
            created_at: "2026-12-28T10:09:00Z".parse().unwrap(),
            files: 7,
            state: EditState::InPlace,
        };
        assert_eq!(summary(&batch, &now), "7 items · Today, 10:09");
        batch.created_at = "2026-12-27T10:09:00Z".parse().unwrap();
        batch.files = 1;
        batch.state = EditState::Uploaded;
        assert_eq!(
            summary(&batch, &now),
            "1 item · 27 Dec 2026, 10:09 · uploaded, can't be undone"
        );
    }
}
