//! A server in the preferences.

use adw::prelude::*;
use picha_core::{ServerId, config::ServerConfig};
use relm4::{
    FactorySender, adw, gtk,
    prelude::{DynamicIndex, FactoryComponent},
};

/// A server whose name can be edited.
#[derive(Debug)]
pub struct ServerEntry {
    pub id: ServerId,
    pub server: ServerConfig,
    pub others: Others,
}

/// What a row has to know about the whole list.
#[derive(Debug, Clone)]
pub struct Others {
    pub default: Option<ServerId>,
    pub count: usize,
}

#[derive(Debug, Clone)]
pub enum Input {
    /// The default server or the number of servers has changed.
    OthersChanged(Others),
}

#[derive(Debug)]
pub enum Output {
    Rename { id: ServerId, name: String },
    MakeDefault(ServerId),
    Remove { id: ServerId, name: String },
}

#[relm4::factory(pub)]
impl FactoryComponent for ServerEntry {
    type Init = Self;
    type Input = Input;
    type Output = Output;
    type CommandOutput = ();
    type ParentWidget = adw::PreferencesGroup;

    view! {
        // A list row that is a text field, with its title as the label.
        #[name = "entry"]
        adw::EntryRow {
            set_use_markup: false,
            set_title: &self.server.url,
            set_text: &self.server.name,
            set_show_apply_button: true,
            connect_apply[sender, id = self.id.clone(), old = self.server.name.clone()] => move |row| {
                let name = row.text().trim().to_owned();
                if name.is_empty() {
                    row.set_text(&old);
                    return;
                }
                // Only fails if the dialog has been closed.
                let _ = sender.output(Output::Rename { id: id.clone(), name });
            },

            add_suffix = &gtk::Label {
                set_label: "Default",
                add_css_class: "dim-label",
                #[watch]
                set_visible: self.is_default(),
            },

            add_suffix = &gtk::Button {
                set_label: "Make Default",
                set_valign: gtk::Align::Center,
                add_css_class: "flat",
                #[watch]
                set_visible: !self.is_default(),
                connect_clicked[sender, id = self.id.clone()] => move |_| {
                    let _ = sender.output(Output::MakeDefault(id.clone()));
                },
            },

            add_suffix = &gtk::Button {
                set_icon_name: "user-trash-symbolic",
                #[watch]
                set_tooltip_text: Some(if self.can_remove() { "Remove" } else { "Make another server the default first" }),
                set_valign: gtk::Align::Center,
                add_css_class: "flat",
                #[watch]
                set_sensitive: self.can_remove(),
                connect_clicked[sender, entry, id = self.id.clone()] => move |_| {
                    let name = entry.text().into();
                    let _ = sender.output(Output::Remove { id: id.clone(), name });
                },
            },
        }
    }

    fn init_model(entry: Self, _index: &DynamicIndex, _sender: FactorySender<Self>) -> Self {
        entry
    }

    fn update(&mut self, input: Input, _sender: FactorySender<Self>) {
        match input {
            Input::OthersChanged(others) => self.others = others,
        }
    }
}

impl ServerEntry {
    fn is_default(&self) -> bool {
        self.others.default.as_ref() == Some(&self.id)
    }

    /// The default server can only be removed last.
    fn can_remove(&self) -> bool {
        !self.is_default() || self.others.count == 1
    }
}
