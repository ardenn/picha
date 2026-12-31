//! The form for adding a server, or changing one.

use adw::prelude::*;
use anyhow::{Context, ensure};
use picha_core::{
    ServerId,
    config::{self, Config, ServerConfig},
    connection::{Connection, api_key_from_env},
    immich::{Client, PERMISSIONS, Url, is_exposed, parse_address},
    keyring::{ApiKey, load_api_key},
    servers::{add_server, edit_server},
};
use relm4::{Component, ComponentParts, ComponentSender, adw, gtk};

use crate::progress::capitalised;

pub struct ServerForm {
    purpose: Purpose,
    name: String,
    address: String,
    /// Whether an API key was entered. The key itself stays in its field until it is needed.
    has_key: bool,
    is_connecting: bool,
    error: String,
}

/// What the form is for.
#[derive(Debug, Clone)]
pub enum Purpose {
    /// Add a server, for which this name is suggested.
    Add(String),
    /// Change this one.
    Edit(ServerId, ServerConfig),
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
    /// The server was saved. Immich has accepted its details, unless only the name is new.
    Connected(Connection),
}

#[derive(Debug)]
pub enum CommandOutput {
    /// The server that was added or changed, or why it couldn't be.
    Checked(anyhow::Result<Connection>),
}

#[relm4::component(pub)]
impl Component for ServerForm {
    type Init = Purpose;
    type Input = Input;
    type Output = Output;
    type CommandOutput = CommandOutput;

    view! {
        gtk::Box {
            set_orientation: gtk::Orientation::Vertical,
            set_spacing: 18,

            // A titled list of rows, drawn as one rounded box.
            adw::PreferencesGroup {
                set_description: Some(model.description()),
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
                    set_text: &model.address,
                    connect_changed[sender] => move |row| {
                        sender.input(Input::AddressChanged(row.text().into()));
                    },
                },

                // A row that opens to show more rows.
                #[name = "permissions_row"]
                adw::ExpanderRow {
                    set_title: "Permissions the Key Needs",
                    set_subtitle: "Pick only these when you create it",
                    set_expanded: matches!(model.purpose, Purpose::Add(_)),
                },

                // An `EntryRow` that hides what is typed.
                #[name = "key_row"]
                adw::PasswordEntryRow {
                    set_title: model.key_title(),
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
                add_css_class: "warning",
                set_label: "The current API key will be sent to the new address.",
                #[watch]
                set_visible: model.sends_key_elsewhere(),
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
                set_label: if model.is_connecting { "Connecting…" } else { model.action() },
                #[watch]
                set_sensitive: model.can_connect(),
                connect_clicked[sender, key_row] => move |_| {
                    let api_key = ApiKey::new(key_row.text().trim().to_owned());
                    sender.input(Input::Connect(api_key));
                },
            },
        }
    }

    fn init(
        purpose: Purpose,
        root: Self::Root,
        sender: ComponentSender<Self>,
    ) -> ComponentParts<Self> {
        let (name, address) = match &purpose {
            Purpose::Add(name) => (name.clone(), String::new()),
            Purpose::Edit(_, server) => (server.name.clone(), server.url.clone()),
        };
        let model = ServerForm {
            purpose,
            name,
            address,
            has_key: false,
            is_connecting: false,
            error: String::new(),
        };
        let widgets = view_output!();
        for (name, reason) in PERMISSIONS {
            widgets
                .permissions_row
                .add_row(&permission_row(name, reason));
        }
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
                let purpose = self.purpose.clone();
                sender.oneshot_command(async move {
                    CommandOutput::Checked(match purpose {
                        Purpose::Add(_) => add(details).await,
                        Purpose::Edit(id, old) => change(id, &old, details).await,
                    })
                });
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
    fn description(&self) -> &'static str {
        match self.purpose {
            Purpose::Add(_) => "Create an API key in Immich, under Account Settings > API Keys.",
            Purpose::Edit(..) => {
                "For the same Immich at another address, or with another key. If it is another Immich, add it as a \
                 new server, as Picha remembers what it has uploaded to each."
            }
        }
    }

    fn key_title(&self) -> &'static str {
        match self.purpose {
            Purpose::Add(_) => "API Key",
            Purpose::Edit(..) => "New API Key (leave empty to keep the current one)",
        }
    }

    fn action(&self) -> &'static str {
        match self.purpose {
            Purpose::Add(_) => "Connect",
            Purpose::Edit(..) => "Save",
        }
    }

    /// Whether the current key would go to an address that it wasn't meant for.
    fn sends_key_elsewhere(&self) -> bool {
        match &self.purpose {
            Purpose::Add(_) => false,
            Purpose::Edit(_, old) => {
                !self.has_key
                    && parse_address(self.address.trim()).is_ok_and(|new| is_moved(old, &new))
            }
        }
    }

    /// Whether every field is filled in. Mistakes in them are only reported after connecting.
    fn can_connect(&self) -> bool {
        !self.name.trim().is_empty()
            && !self.address.trim().is_empty()
            && (self.has_key || matches!(self.purpose, Purpose::Edit(..)))
            && !self.is_connecting
    }

    /// Whether the API key would be sent unencrypted.
    fn is_exposed(&self) -> bool {
        parse_address(&self.address).is_ok_and(|address| is_exposed(&address))
    }
}

/// Shows a permission, with a button to copy its name.
fn permission_row(name: &'static str, reason: &str) -> adw::ActionRow {
    let button = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text("Copy")
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    button.connect_clicked(move |button| {
        button.clipboard().set_text(name);
        button.set_icon_name("object-select-symbolic");
        button.set_tooltip_text(Some("Copied"));
    });
    // A list row with a title and subtitle, and room for widgets at either end.
    let row = adw::ActionRow::builder()
        .title(name)
        .subtitle(reason)
        .build();
    row.add_suffix(&button);
    row
}

/// Whether `new` isn't the address that the server has now.
fn is_moved(server: &ServerConfig, new: &Url) -> bool {
    parse_address(&server.url).ok().as_ref() != Some(new)
}

fn check_filled_in(details: &Details) -> anyhow::Result<()> {
    ensure!(!details.name.is_empty(), "Enter a name for the server.");
    ensure!(
        !details.address.is_empty(),
        "Enter the address of your Immich server."
    );
    Ok(())
}

/// Saves what is new about a server. Unless that is only its name, Immich has to accept it first.
async fn change(id: ServerId, old: &ServerConfig, details: Details) -> anyhow::Result<Connection> {
    check_filled_in(&details)?;
    let address = parse_address(&details.address)?;
    let is_new_key = !details.api_key.as_str().is_empty();
    let needs_check = is_new_key || is_moved(old, &address);
    let api_key = if is_new_key {
        ensure!(
            api_key_from_env(&id).is_none(),
            "The API key is given by {}, so it can’t be changed here.",
            id.api_key_variable()
        );
        details.api_key
    } else {
        let current = match api_key_from_env(&id) {
            Some(key) => Some(key),
            None => load_api_key(&id).await?,
        };
        current.context("No API key is saved for this server. Enter one.")?
    };
    let connection = Connection {
        id,
        name: details.name,
        address,
        api_key,
    };
    if needs_check {
        let client = Client::new(&connection.address, connection.api_key.as_str())?;
        client.check_key().await?;
    }
    edit_server(&connection).await?;
    Ok(connection)
}

/// Saves the server if Immich accepts its details.
async fn add(details: Details) -> anyhow::Result<Connection> {
    check_filled_in(&details)?;
    ensure!(!details.api_key.as_str().is_empty(), "Enter an API key.");

    let config = Config::load(&config::default_path()?)?;
    let connection = Connection {
        id: config.suggest_id(&details.name),
        name: details.name,
        address: parse_address(&details.address)?,
        api_key: details.api_key,
    };
    let client = Client::new(&connection.address, connection.api_key.as_str())?;
    client.check_key().await?;
    add_server(&connection).await?;
    Ok(connection)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filled_in() -> ServerForm {
        ServerForm {
            purpose: Purpose::Add(String::new()),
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
    fn a_server_can_keep_its_key() {
        let server = ServerConfig {
            name: "Home".to_owned(),
            url: "https://photos.example.com/".to_owned(),
        };
        let mut form = ServerForm {
            purpose: Purpose::Edit("home".parse().unwrap(), server),
            has_key: false,
            ..filled_in()
        };
        assert!(form.can_connect());
        // Only the slash at the end is missing.
        assert!(!form.sends_key_elsewhere());

        form.address = "https://other.example.com".to_owned();
        assert!(form.sends_key_elsewhere());
        form.has_key = true;
        assert!(!form.sends_key_elsewhere());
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
