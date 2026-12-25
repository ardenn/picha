//! The `picha server` commands.

use std::{
    io::{self, Write},
    net::IpAddr,
};

use anyhow::{Context, bail};
use picha_core::{
    ServerName,
    config::{self, Config},
    connection::{Connection, api_key_from_env, find_connection},
    immich::{Client, Url, User, parse_address},
    keyring::{ApiKey, check_keyring, load_api_key},
    servers::{ServerError, add_server, edit_server, remove_server, set_default_server},
};

/// Asks for a server's details, and saves them if Immich accepts them.
pub async fn add(name: Option<ServerName>) -> anyhow::Result<()> {
    let name = match name {
        Some(name) => name,
        None => ask("Name for this server, such as home: ")?.parse()?,
    };
    // `add_server` checks this too, but only after all the questions.
    let config = Config::load(&config::default_path()?)?;
    if config.servers.contains_key(&name) {
        bail!(ServerError::AlreadyExists(name));
    }

    let given_key = api_key_from_env(&name);
    if given_key.is_none() {
        check_can_save_key(&name).await?;
    }

    let address = parse_address(&ask("Immich address: ")?)?;
    warn_if_exposed(&address);
    let api_key = match given_key {
        Some(key) => {
            println!("Using the API key in {}.", name.api_key_variable());
            key
        }
        None => ask_for_key()?,
    };

    let connection = Connection {
        name,
        address,
        api_key,
    };
    let user = test(&connection).await?;
    add_server(&connection).await?;
    println!("Connected as {}.", describe(&user));
    let role = if config.servers.is_empty() {
        " as the default server"
    } else {
        ""
    };
    println!("Saved `{}`{role}.", connection.name);
    Ok(())
}

/// Asks for a server's details again, keeping what is left blank, and saves them if Immich accepts them.
pub async fn edit(name: ServerName) -> anyhow::Result<()> {
    let config = Config::load(&config::default_path()?)?;
    let old = &config.server(&name)?.url;
    let given_key = api_key_from_env(&name);
    if given_key.is_none() {
        check_can_save_key(&name).await?;
    }

    let answer = ask(&format!("Immich address (leave blank to keep {old}): "))?;
    let address = parse_address(if answer.is_empty() { old } else { &answer })?;
    warn_if_exposed(&address);
    let saved_key = match given_key {
        Some(_) => None,
        None => load_api_key(&name).await?,
    };
    let api_key = match (given_key, saved_key) {
        (Some(key), _) => {
            println!("Using the API key in {}.", name.api_key_variable());
            key
        }
        (None, Some(saved)) => {
            let is_moved = parse_address(old).ok().as_ref() != Some(&address);
            ask_for_new_key(is_moved.then_some(&address))?.unwrap_or(saved)
        }
        (None, None) => ask_for_key()?,
    };

    let connection = Connection {
        name,
        address,
        api_key,
    };
    let user = test(&connection).await?;
    edit_server(&connection).await?;
    println!("Connected as {}.", describe(&user));
    println!("Saved `{}`.", connection.name);
    Ok(())
}

/// Chooses the server to use when none is named.
pub fn set_default(name: &ServerName) -> anyhow::Result<()> {
    set_default_server(name)?;
    println!("`{name}` is now the default server.");
    Ok(())
}

/// Removes a server and its key.
pub async fn remove(name: &ServerName) -> anyhow::Result<()> {
    remove_server(name).await?;
    println!("Removed `{name}`.");
    Ok(())
}

/// Lists the servers that are set up.
pub fn list() -> anyhow::Result<()> {
    let config = Config::load(&config::default_path()?)?;
    if config.servers.is_empty() {
        println!("No servers are set up. Add one with `picha server add`.");
    }
    let names = config.servers.keys().map(|name| name.to_string().len());
    let width = names.max().unwrap_or(0);
    for (name, server) in &config.servers {
        let is_default = config.default.as_ref() == Some(name);
        let mark = if is_default { "  (default)" } else { "" };
        println!("{name:width$}  {}{mark}", server.url);
    }
    Ok(())
}

/// Connects to a server, and shows whose API key is used.
pub async fn show_status(name: Option<&ServerName>) -> anyhow::Result<()> {
    let connection = find_connection(name).await?;
    println!("Server: {} ({})", connection.name, connection.address);
    let user = test(&connection).await?;
    println!("User: {}", describe(&user));
    Ok(())
}

async fn test(connection: &Connection) -> anyhow::Result<User> {
    let client = Client::new(&connection.address, connection.api_key.as_str())?;
    let user = client.current_user().await;
    user.with_context(|| format!("could not connect to {}", connection.address))
}

/// Called before asking for a key, so that nobody types one in for nothing.
async fn check_can_save_key(name: &ServerName) -> anyhow::Result<()> {
    check_keyring().await.with_context(|| {
        let variable = name.api_key_variable();
        format!("the API key can't be saved; set {variable} to the key, then run this again")
    })
}

fn ask(question: &str) -> io::Result<String> {
    print!("{question}");
    // Without a line ending, the question isn't shown until it is flushed.
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}

fn ask_for_key() -> anyhow::Result<ApiKey> {
    println!("Create an API key in Immich, under Account Settings > API Keys.");
    read_key("API key (hidden as you type): ")?.context("no API key was entered")
}

/// Returns `None` if the current key is to be kept. `new_address` is where it will be sent, if that has changed.
fn ask_for_new_key(new_address: Option<&Url>) -> anyhow::Result<Option<ApiKey>> {
    let if_blank = match new_address {
        Some(address) => format!("send the current one to {address}"),
        None => "keep the current one".to_owned(),
    };
    read_key(&format!(
        "API key (hidden as you type, leave blank to {if_blank}): "
    ))
}

/// Returns `None` if nothing was entered.
fn read_key(question: &str) -> anyhow::Result<Option<ApiKey>> {
    let key = rpassword::prompt_password(question).context("could not read the API key")?;
    let key = key.trim();
    Ok((!key.is_empty()).then(|| ApiKey::new(key.to_owned())))
}

fn warn_if_exposed(address: &Url) {
    if is_exposed(address) {
        println!(
            "Warning: this address is not encrypted, so others on the network could read your API key."
        );
    }
}

/// Whether requests to `address` cross a network without encryption.
fn is_exposed(address: &Url) -> bool {
    let host = address.host_str().unwrap_or_default();
    // IPv6 addresses are in brackets.
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>();
    let is_this_computer = host == "localhost" || ip.is_ok_and(|ip| ip.is_loopback());
    address.scheme() == "http" && !is_this_computer
}

fn describe(user: &User) -> String {
    match &user.name {
        Some(name) => format!("{name} ({})", user.email),
        None => user.email.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_http_to_another_computer_is_exposed() {
        for (address, expected) in [
            ("http://192.168.1.5:2283", true),
            ("http://photos.example.com", true),
            ("https://photos.example.com", false),
            ("http://localhost:2283", false),
            ("http://127.0.0.1:2283", false),
            ("http://[::1]:2283", false),
        ] {
            assert_eq!(is_exposed(&address.parse().unwrap()), expected, "{address}");
        }
    }
}
