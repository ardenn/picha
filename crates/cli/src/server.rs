//! The `picha server` commands.

use std::{
    io::{self, Write},
    net::IpAddr,
};

use anyhow::{Context, bail};
use picha_core::{
    ServerId,
    config::{self, Config, ServerConfig},
    connection::{Connection, api_key_from_env, find_connection},
    immich::{Client, Url, User, parse_address},
    keyring::{ApiKey, check_keyring, load_api_key},
    servers::{ServerError, add_server, edit_server, remove_server, set_default_server},
};

/// Asks for a server's details, and saves them if Immich accepts them.
pub async fn add() -> anyhow::Result<()> {
    let config = Config::load(&config::default_path()?)?;
    let name = ask("Name for this server, such as Home: ")?;
    if name.is_empty() {
        bail!("no name was entered");
    }
    let suggested = config.suggest_id(&name);
    let answer = ask(&format!(
        "ID to use in commands (leave blank for {suggested}): "
    ))?;
    let id = if answer.is_empty() {
        suggested
    } else {
        answer.parse()?
    };
    // `add_server` checks this too, but only after all the questions.
    if config.servers.contains_key(&id) {
        bail!(ServerError::AlreadyExists(id));
    }

    let given_key = api_key_from_env(&id);
    if given_key.is_none() {
        check_can_save_key(&id).await?;
    }

    let address = parse_address(&ask("Immich address: ")?)?;
    warn_if_exposed(&address);
    let api_key = match given_key {
        Some(key) => {
            println!("Using the API key in {}.", id.api_key_variable());
            key
        }
        None => ask_for_key()?,
    };

    let connection = Connection {
        id,
        name,
        address,
        api_key,
    };
    let user = test(&connection).await?;
    add_server(&connection).await?;
    println!("Connected as {}.", describe(&user));
    let role = if config.servers.is_empty() {
        ", the default server"
    } else {
        ""
    };
    println!("Saved {} as `{}`{role}.", connection.name, connection.id);
    Ok(())
}

/// Asks for a server's details again, keeping what is left blank, and saves them if Immich accepts them.
pub async fn edit(id: ServerId) -> anyhow::Result<()> {
    let config = Config::load(&config::default_path()?)?;
    let server = config.server(&id)?;
    let old = &server.url;
    let given_key = api_key_from_env(&id);
    if given_key.is_none() {
        check_can_save_key(&id).await?;
    }

    let answer = ask(&format!("Name (leave blank to keep {}): ", server.name))?;
    let name = if answer.is_empty() {
        server.name.clone()
    } else {
        answer
    };
    let answer = ask(&format!("Immich address (leave blank to keep {old}): "))?;
    let address = parse_address(if answer.is_empty() { old } else { &answer })?;
    warn_if_exposed(&address);
    let saved_key = match given_key {
        Some(_) => None,
        None => load_api_key(&id).await?,
    };
    let api_key = match (given_key, saved_key) {
        (Some(key), _) => {
            println!("Using the API key in {}.", id.api_key_variable());
            key
        }
        (None, Some(saved)) => {
            let is_moved = parse_address(old).ok().as_ref() != Some(&address);
            ask_for_new_key(is_moved.then_some(&address))?.unwrap_or(saved)
        }
        (None, None) => ask_for_key()?,
    };

    let connection = Connection {
        id,
        name,
        address,
        api_key,
    };
    let user = test(&connection).await?;
    edit_server(&connection).await?;
    println!("Connected as {}.", describe(&user));
    println!("Saved {} (`{}`).", connection.name, connection.id);
    Ok(())
}

/// Chooses the server to use when none is given.
pub fn set_default(id: &ServerId) -> anyhow::Result<()> {
    set_default_server(id)?;
    println!("`{id}` is now the default server.");
    Ok(())
}

/// Removes a server and its key.
pub async fn remove(id: &ServerId) -> anyhow::Result<()> {
    remove_server(id).await?;
    println!("Removed `{id}`.");
    Ok(())
}

/// Lists the servers that are set up.
pub fn list() -> anyhow::Result<()> {
    let config = Config::load(&config::default_path()?)?;
    if config.servers.is_empty() {
        println!("No servers are set up. Add one with `picha server add`.");
        return Ok(());
    }
    let mut rows = vec![["ID", "NAME", "ADDRESS", "DEFAULT"].map(str::to_owned)];
    for (id, ServerConfig { name, url }) in &config.servers {
        let is_default = config.default.as_ref() == Some(id);
        let default = if is_default { "yes" } else { "" };
        rows.push([
            id.to_string(),
            name.clone(),
            url.clone(),
            default.to_owned(),
        ]);
    }
    print!("{}", format_table(&rows));
    Ok(())
}

/// Lines up the columns, with two spaces between them.
fn format_table<const N: usize>(rows: &[[String; N]]) -> String {
    let mut widths = [0; N];
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            // Characters rather than bytes, as names can contain accents.
            *width = cell.chars().count().max(*width);
        }
    }
    let mut table = String::new();
    for row in rows {
        let cells = row.iter().zip(widths);
        let padded: Vec<_> = cells
            .map(|(cell, width)| format!("{cell:width$}"))
            .collect();
        table.push_str(padded.join("  ").trim_end());
        table.push('\n');
    }
    table
}

/// Connects to a server, and shows whose API key is used.
pub async fn show_status(id: Option<&ServerId>) -> anyhow::Result<()> {
    let connection = find_connection(id).await?;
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
async fn check_can_save_key(id: &ServerId) -> anyhow::Result<()> {
    check_keyring().await.with_context(|| {
        let variable = id.api_key_variable();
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
    fn lines_up_table_columns() {
        let rows = [
            ["ID", "NAME", "DEFAULT"],
            ["a", "Café", "yes"],
            ["b-2", "X", ""],
        ];
        let table = format_table(&rows.map(|row| row.map(str::to_owned)));
        assert_eq!(table, "ID   NAME  DEFAULT\na    Café  yes\nb-2  X\n");
    }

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
