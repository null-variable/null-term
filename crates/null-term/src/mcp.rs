//! `null-term mcp`, which an agent in a pane runs to reach the MCP server in the mux.

use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};

mod install;
pub use install::install;

pub fn relay() -> Result<()> {
    let opened = std::env::var(ipc::TOKEN_ENV)
        .context("not in a null-term pane")
        .and_then(|token| {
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
