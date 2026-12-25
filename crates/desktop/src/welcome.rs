//! The screen for setting up the first server.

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

pub struct Welcome {
    is_connecting: bool,
    is_exposed: bool,
    error: String,
}

/// What was entered.
#[derive(Debug)]
pub struct Details {
    name: String,
    address: String,
    // Not a `String`, because Relm4 can log messages.
    api_key: ApiKey,
}

#[derive(Debug)]
pub enum Input {
    AddressChanged(String),
    Connect(Details),
}

#[relm4::component(pub)]
impl Component for Welcome {
    type Init = ();
    type Input = Input;
    /// The server that was added.
    type Output = Connection;
    type CommandOutput = anyhow::Result<Connection>;

    view! {
        adw::StatusPage {
            set_title: "Welcome to Picha",
            set_description: Some("Connect to your Immich server to get started."),

            adw::Clamp {
                set_maximum_size: 420,

                gtk::Box {
                    set_orientation: gtk::Orientation::Vertical,
                    set_spacing: 18,

                    adw::PreferencesGroup {
                        set_description: Some("Create an API key in Immich, under Account Settings > API Keys."),
                        #[watch]
                        set_sensitive: !model.is_connecting,

                        #[name = "name_row"]
                        adw::EntryRow {
                            set_title: "Name",
                            set_text: "Home",
                        },

                        #[name = "address_row"]
                        adw::EntryRow {
                            set_title: "Immich Address",
                            set_input_purpose: gtk::InputPurpose::Url,
                            connect_changed[sender] => move |row| {
                                sender.input(Input::AddressChanged(row.text().into()));
                            },
                        },

                        #[name = "key_row"]
                        adw::PasswordEntryRow {
                            set_title: "API Key",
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
                        set_visible: model.is_exposed,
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
                        set_sensitive: !model.is_connecting,
                        connect_clicked[sender, name_row, address_row, key_row] => move |_| {
                            sender.input(Input::Connect(Details {
                                name: name_row.text().trim().to_owned(),
                                address: address_row.text().trim().to_owned(),
                                api_key: ApiKey::new(key_row.text().trim().to_owned()),
                            }));
                        },
                    },
                },
            },
        }
    }

    fn init((): (), root: Self::Root, sender: ComponentSender<Self>) -> ComponentParts<Self> {
        let model = Welcome {
            is_connecting: false,
            is_exposed: false,
            error: String::new(),
        };
        let widgets = view_output!();
        ComponentParts { model, widgets }
    }

    fn update(&mut self, input: Input, sender: ComponentSender<Self>, _root: &Self::Root) {
        match input {
            Input::AddressChanged(address) => {
                self.is_exposed = parse_address(&address).is_ok_and(|address| is_exposed(&address));
            }
            Input::Connect(details) => {
                self.is_connecting = true;
                self.error.clear();
                sender.oneshot_command(add(details));
            }
        }
    }

    fn update_cmd(
        &mut self,
        result: anyhow::Result<Connection>,
        sender: ComponentSender<Self>,
        _root: &Self::Root,
    ) {
        self.is_connecting = false;
        match result {
            Ok(connection) => {
                // Only fails if the window has been closed.
                let _ = sender.output(connection);
            }
            Err(error) => self.error = format!("{error:#}"),
        }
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
