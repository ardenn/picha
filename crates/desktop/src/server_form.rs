//! The form for adding a server.

use adw::prelude::*;
use anyhow::ensure;
use picha_core::{
    config::{self, Config},
    connection::Connection,
    immich::{Client, is_exposed, parse_address},
    keyring::ApiKey,
    servers::add_server,
};
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::progress::capitalised;

pub struct ServerForm {
    name: String,
    address: String,
    /// Whether an API key was entered. The key itself stays in its field until it is needed.
    has_key: bool,
    is_connecting: bool,
    error: String,
}

/// What was entered.
struct Details {
    name: String,
    address: String,
    api_key: ApiKey,
}

#[derive(Debug)]
pub enum Input {
    NameChanged(String),
    AddressChanged(String),
    KeyChanged { is_empty: bool },
    // Not a `String`, because Relm4 can log messages.
    Connect(ApiKey),
}

#[derive(Debug)]
pub enum Output {
    /// Immich accepted the server's details, and it was saved.
    Connected(Connection),
}

#[derive(Debug)]
pub enum CommandOutput {
    /// The server that was added, or why it couldn't be.
    Checked(anyhow::Result<Connection>),
}

#[relm4::component(pub)]
impl Component for ServerForm {
    /// The name to suggest.
    type Init = String;
    type Input = Input;
    type Output = Output;
    type CommandOutput = CommandOutput;

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_spacing: 18,

            // A titled list of rows, drawn as one rounded box.
            adw::PreferencesGroup {
                set_description: Some("Create an API key in Immich, under Account Settings > API Keys."),
                #[watch]
                set_sensitive: !model.is_connecting,

                // A list row that is a text field, with its title as the label.
                adw::EntryRow {
                    set_title: "Name",
                    set_text: &model.name,
                    connect_changed[sender] => move |row| {
                        sender.input(Input::NameChanged(row.text().into()));
                    },
                },

                adw::EntryRow {
                    set_title: "Immich Address",
                    set_input_purpose: gtk::InputPurpose::Url,
                    connect_changed[sender] => move |row| {
                        sender.input(Input::AddressChanged(row.text().into()));
                    },
                },

                // An `EntryRow` that hides what is typed.
                #[name = "key_row"]
                adw::PasswordEntryRow {
                    set_title: "API Key",
                    connect_changed[sender] => move |row| {
                        let is_empty = row.text().trim().is_empty();
                        sender.input(Input::KeyChanged { is_empty });
                    },
                    // Enter does the same as the button.
                    connect_entry_activated[connect_button] => move |_| {
                        connect_button.emit_clicked();
                    },
                },
            },

            gtk::Label {
                set_wrap: true,
                add_css_class: "warning",
                set_label: "This address is not encrypted, so others on the network could read your API key.",
                #[watch]
                set_visible: model.is_exposed(),
            },

            gtk::Label {
                set_wrap: true,
                add_css_class: "error",
                #[watch]
                set_label: &model.error,
                #[watch]
                set_visible: !model.error.is_empty(),
            },

            #[name = "connect_button"]
            gtk::Button {
                set_halign: gtk::Align::Center,
                add_css_class: "suggested-action",
                add_css_class: "pill",
                #[watch]
                set_label: if model.is_connecting { "Connecting…" } else { "Connect" },
                #[watch]
                set_sensitive: model.can_connect(),
                connect_clicked[sender, key_row] => move |_| {
                    let api_key = ApiKey::new(key_row.text().trim().to_owned());
                    sender.input(Input::Connect(api_key));
                },
            },
        }
    }

    fn init(name: String, root: Self::Root, sender: ComponentSender<Self>) -> ComponentParts<Self> {
        let model = ServerForm {
            name,
            address: String::new(),
            has_key: false,
            is_connecting: false,
            error: String::new(),
        };
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::NameChanged(name) => self.name = name,
            Input::AddressChanged(address) => self.address = address,
            Input::KeyChanged { is_empty } => self.has_key = !is_empty,
            Input::Connect(api_key) => {
                let details = Details {
                    name: self.name.trim().to_owned(),
                    address: self.address.trim().to_owned(),
                    api_key,
                };
                self.is_connecting = true;
                self.error.clear();
                sender.oneshot_command(async { CommandOutput::Checked(add(details).await) });
            }
        }
    }

    fn update_cmd_with_view(
        &mut self,
        widgets: &mut Self::Widgets,
        output: CommandOutput,
        sender: ComponentSender<Self>,
        root: &Self::Root,
    ) {
        if matches!(output, CommandOutput::Checked(Ok(_))) {
            // The form can be shown again later, and shouldn't still hold the key.
            widgets.key_row.set_text("");
        }
        self.update_cmd(output, sender.clone(), root);
        self.update_view(widgets, sender);
    }

    fn update_cmd(
        &mut self,
        output: CommandOutput,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        self.is_connecting = false;
        match output {
            CommandOutput::Checked(Ok(connection)) => {
                // Only fails if the window has been closed.
                let _ = sender.output(Output::Connected(connection));
            }
            CommandOutput::Checked(Err(error)) => {
                self.error = capitalised(&format!("{error:#}"));
            }
        }
    }
}

impl ServerForm {
    /// Whether every field is filled in. Mistakes in them are only reported after connecting.
    fn can_connect(&self) -> bool {
        !self.name.trim().is_empty()
            && !self.address.trim().is_empty()
            && self.has_key
            && !self.is_connecting
    }

    /// Whether the API key would be sent unencrypted.
    fn is_exposed(&self) -> bool {
        parse_address(&self.address).is_ok_and(|address| is_exposed(&address))
    }
}

/// Saves the server if Immich accepts its details.
async fn add(details: Details) -> anyhow::Result<Connection> {
    ensure!(!details.name.is_empty(), "Enter a name for the server.");
    ensure!(
        !details.address.is_empty(),
        "Enter the address of your Immich server."
    );
    ensure!(!details.api_key.as_str().is_empty(), "Enter an API key.");

    let config = Config::load(&config::default_path()?)?;
    let connection = Connection {
        id: config.suggest_id(&details.name),
        name: details.name,
        address: parse_address(&details.address)?,
        api_key: details.api_key,
    };
    let client = Client::new(&connection.address, connection.api_key.as_str())?;
    client.current_user().await?;
    add_server(&connection).await?;
    Ok(connection)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled_in() -> ServerForm {
        ServerForm {
            name: "Home".to_owned(),
            address: "https://photos.example.com".to_owned(),
            has_key: true,
            is_connecting: false,
            error: String::new(),
        }
    }

    #[test]
    fn connects_only_when_every_field_is_filled_in() {
        assert!(filled_in().can_connect());

        let mut no_name = filled_in();
        no_name.name = "  ".to_owned();
        assert!(!no_name.can_connect());

        let mut no_address = filled_in();
        no_address.address.clear();
        assert!(!no_address.can_connect());

        let mut no_key = filled_in();
        no_key.has_key = false;
        assert!(!no_key.can_connect());
    }

    #[test]
    fn does_not_connect_twice() {
        let mut connecting = filled_in();
        connecting.is_connecting = true;
        assert!(!connecting.can_connect());
    }

    #[test]
    fn a_mistyped_address_can_still_be_tried() {
        let mut mistyped = filled_in();
        mistyped.address = "not an address".to_owned();
        assert!(mistyped.can_connect());
    }
}
