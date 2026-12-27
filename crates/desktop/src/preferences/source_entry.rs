//! A source in the preferences.

use adw::prelude::*;
use picha_core::database::Source;
use relm4::{
    FactorySender, adw, gtk,
    prelude::{DynamicIndex, FactoryComponent},
};

/// A source whose name can be edited.
#[derive(Debug)]
pub struct SourceEntry {
    pub source: Source,
}

#[derive(Debug)]
pub enum Output {
    /// The source, with its new name.
    Rename(Source),
    Remove(Source),
}

#[relm4::factory(pub)]
impl FactoryComponent for SourceEntry {
    type Init = Source;
    type Input = ();
    type Output = Output;
    type CommandOutput = ();
    type ParentWidget = adw::PreferencesGroup;

    view! {
        // A list row that is a text field, with its title as the label.
        adw::EntryRow {
            set_use_markup: false,
            set_title: &self.source.folder.display().to_string(),
            set_text: &self.source.name,
            // Shows a tick after an edit. The name is only saved when that or Enter is pressed.
            set_show_apply_button: true,
            connect_apply[sender, source = self.source.clone()] => move |row| {
                let name = row.text().trim().to_owned();
                if name.is_empty() {
                    row.set_text(&source.name);
                    return;
                }
                let folder = source.folder.clone();
                // Only fails if the dialog has been closed.
                let _ = sender.output(Output::Rename(Source { name, folder }));
            },

            add_suffix = &gtk::Button {
                set_icon_name: "user-trash-symbolic",
                set_tooltip_text: Some("Remove"),
                set_valign: gtk::Align::Center,
                add_css_class: "flat",
                connect_clicked[sender, source = self.source.clone()] => move |_| {
                    let _ = sender.output(Output::Remove(source.clone()));
                },
            },
        }
    }

    fn init_model(source: Source, _index: &DynamicIndex, _sender: FactorySender<Self>) -> Self {
        Self { source }
    }
}
