//! `null-term mcp`, which an agent runs to reach the MCP server in the mux.

use anyhow::{Context, Result, bail};
use ipc::Client;
use keyring::v1::Entry;
use mux_protocol::{ClientRole, Request, Response};
use std::path::Path;

mod install;
pub use install::install;

/// `client` is the name that an agent outside of null-term was paired with.
pub fn relay(client: Option<&str>) -> Result<()> {
    let token = match client {
        Some(name) => entry(name)
            .and_then(|entry| Ok(entry.get_password()?))
            .with_context(|| {
                format!("\"{name}\" is not paired; run `null-term mcp install {name}`")
            }),
        None => std::env::var(ipc::TOKEN_ENV).context(
            "not in a null-term pane; agents outside of one have to be paired, \
             as `null-term mcp install cursor` does",
        ),
    };
    headless::relay_mcp(token)
}

/// Where the keychain of the system has the token of a paired client.
fn entry(name: &str) -> Result<Entry> {
    Ok(Entry::new("null-term", &format!("pair/{name}"))?)
}

fn connect() -> Result<Client> {
    Client::connect(&ipc::socket_path()?, ClientRole::Cli, |_| {})
        .context("could not reach null-term; is it running?")
}

/// Waits for the user to agree in the app. `config` is the file that will name null-term.
fn pair(name: &str, config: &Path) -> Result<()> {
    let client = connect()?;
    println!("Waiting for you to allow it in the window of null-term.");
    let (name, config) = (name.to_owned(), config.to_path_buf());
    let request = Request::PairMcp {
        name: name.clone(),
        config,
    };
    let Response::Text(token) = client.call(request)? else {
        bail!("null-term gave no token");
    };
    let saved = entry(&name).and_then(|entry| Ok(entry.set_password(&token)?));
    if saved.is_err() {
        // Nobody has the token.
        client.call(Request::UnpairMcp { name })?;
    }
    saved.context("could not save the token in the keychain")
}

pub fn list_clients() -> Result<()> {
    let Response::Pairs(clients) = connect()?.call(Request::GetPairs)? else {
        bail!("null-term gave no list");
    };
    for client in clients {
        let used = match client.used {
            Some(used) => format!("last used {}", jiff::Timestamp::from_second(used)?),
            None => "never used".into(),
        };
        println!("{}\t{used}", client.name);
    }
    Ok(())
}

pub fn unpair(name: &str) -> Result<()> {
    let client = connect()?;
    client.call(Request::UnpairMcp { name: name.into() })?;
    println!("\"{name}\" can no longer use null-term.");
    forget(name);
    Ok(())
}

/// Deletes the token of a client that is no longer paired. It is worth nothing any more.
pub fn forget(name: &str) {
    // Tests stay out of the keychain of the user.
    if cfg!(test) {
        return;
    }
    if let Err(error) = entry(name).and_then(|entry| Ok(entry.delete_credential()?)) {
        eprintln!("could not delete the old token from the keychain: {error:#}");
    }
}
