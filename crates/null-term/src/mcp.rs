//! `null-term mcp`, which an agent runs to reach the MCP server in the mux.

use anyhow::{Context, Result, bail};
use ipc::Client;
use keyring::v1::Entry;
use mux_protocol::{ClientRole, Request, Response};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Write},
    path::Path,
};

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
    let opened = token.and_then(|token| {
        ipc::open_mcp(&ipc::socket_path()?, token).context("could not reach null-term")
    });
    let stream = match opened {
        Ok(stream) => stream,
        Err(error) => {
            refuse(&format!("{error:#}"))?;
            return Err(error);
        }
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let _ = io::copy(&mut io::stdin().lock(), &mut &stream);
            // The agent is gone. Nothing else would end the wait for the mux.
            std::process::exit(0);
        });
        // Every message ends with a line break, at which stdout flushes.
        io::copy(&mut &stream, &mut io::stdout().lock())?;
        // The other thread still waits for the agent.
        std::process::exit(1);
    })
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

/// Answers the first request with why there is no server, for the agent to show.
fn refuse(reason: &str) -> Result<()> {
    let mut line = String::new();
    io::stdin().lock().read_line(&mut line)?;
    if let Some(answer) = refusal(&line, reason) {
        writeln!(io::stdout(), "{answer}")?;
    }
    Ok(())
}

fn refusal(request: &str, reason: &str) -> Option<Value> {
    let request: Value = serde_json::from_str(request).ok()?;
    let id = request.get("id")?;
    Some(json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": -32000, "message": reason },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_requests_are_refused() {
        let answer = refusal(r#"{"jsonrpc":"2.0","id":"a","method":"initialize"}"#, "no").unwrap();
        assert_eq!(answer["id"], "a");
        assert_eq!(answer["error"]["message"], "no");
        for other in ["", "{", r#"{"jsonrpc":"2.0","method":"x"}"#] {
            assert_eq!(refusal(other, "no"), None);
        }
    }
}
