//! `null-term mcp install`, which adds the MCP server to the settings of an agent.

use anyhow::{Context, Result, bail};
use serde_json::json;
use std::{
    fs,
    io::ErrorKind,
    path::PathBuf,
    process::{Command, Stdio},
};
use toml_edit::{Array, DocumentMut, InlineTable, Item, Table, value};

const NAME: &str = "null-term";
/// Enough for the longest wait for the user and the longest command after that.
const TOOL_TIMEOUT_S: i64 = 25 * 60 * 60;

pub fn install(agent: &str) -> Result<()> {
    let program = program()?;
    let program = program
        .to_str()
        .context("the path of null-term is not valid Unicode")?;
    match agent {
        "claude" => install_claude(program)?,
        "codex" => install_codex(program)?,
        "cursor" => {
            install_cursor(program)?;
            println!("Added. It works while null-term runs, once {agent} is started anew.");
            return Ok(());
        }
        _ => bail!("\"{agent}\" is not supported, only claude, codex and cursor are"),
    }
    println!("Added. It works for {agent} in the panes of null-term, once started anew.");
    Ok(())
}

fn program() -> Result<PathBuf> {
    // An AppImage runs from a directory that is gone afterwards.
    #[cfg(target_os = "linux")]
    if let Some(path) = crate::update::appimage() {
        return Ok(path);
    }
    std::env::current_exe().context("could not find the path of null-term")
}

/// Claude Code writes its settings while it runs, so only its own command changes them safely.
fn install_claude(program: &str) -> Result<()> {
    // Adding fails when there is one from before, and removing when there is none.
    claude()
        .args(["mcp", "remove", "--scope", "user", NAME])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .context("could not run claude")?;
    let status = claude()
        .args(["mcp", "add", "--scope", "user", NAME, "--", program, "mcp"])
        .status()
        .context("could not run claude")?;
    if !status.success() {
        bail!("claude could not add the server");
    }
    Ok(())
}

fn claude() -> Command {
    if cfg!(windows) {
        // Finds scripts too, which npm installs.
        let mut command = Command::new("cmd");
        command.args(["/c", "claude"]);
        return command;
    }
    Command::new("claude")
}

fn install_codex(program: &str) -> Result<()> {
    let dir = std::env::var_os("CODEX_HOME")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|home| home.join(".codex")))
        .context("found no home directory")?;
    if !dir.is_dir() {
        bail!("found no settings of Codex in {}", dir.display());
    }
    let file = dir.join("config.toml");
    let text = match fs::read_to_string(&file) {
        Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
        text => text.with_context(|| format!("could not read {}", file.display()))?,
    };
    let text = with_codex_server(&text, program)
        .with_context(|| format!("could not change {}", file.display()))?;
    fs::write(&file, text).with_context(|| format!("could not write {}", file.display()))
}

/// Cursor runs outside of null-term, so the user has to agree to it in the app.
fn install_cursor(program: &str) -> Result<()> {
    let home = std::env::home_dir().context("found no home directory")?;
    let dir = home.join(".cursor");
    if !dir.is_dir() {
        bail!("found no settings of Cursor in {}", dir.display());
    }
    let file = dir.join("mcp.json");
    let change = || {
        let text = match fs::read_to_string(&file) {
            Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
            text => text.with_context(|| format!("could not read {}", file.display()))?,
        };
        with_cursor_server(&text, program)
            .with_context(|| format!("could not change {}", file.display()))
    };
    // Fails before the user is asked.
    change()?;
    super::pair("cursor", &file)?;
    // The file may have changed while the user was thinking.
    fs::write(&file, change()?).with_context(|| format!("could not write {}", file.display()))
}

fn with_cursor_server(text: &str, program: &str) -> Result<String> {
    let mut file = match text.trim() {
        "" => json!({}),
        text => serde_json::from_str(text)?,
    };
    let server = file
        .as_object_mut()
        .context("the settings must be an object")?
        .entry("mcpServers")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("\"mcpServers\" must be an object")?
        .entry(NAME)
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("the server must be an object")?;
    server.insert("command".into(), program.into());
    server.insert("args".into(), json!(["mcp", "--client", "cursor"]));
    Ok(format!("{file:#}\n"))
}

/// Leaves everything else in the file as it is, with the comments.
fn with_codex_server(text: &str, program: &str) -> Result<String> {
    let mut file: DocumentMut = text.parse()?;
    let servers = file.entry("mcp_servers").or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    // Only values fit in an inline table.
    let new = if servers.is_inline_table() {
        value(InlineTable::new())
    } else {
        toml_edit::table()
    };
    let server = servers
        .as_table_like_mut()
        .context("\"mcp_servers\" must be a table")?
        .entry(NAME)
        .or_insert(new)
        .as_table_like_mut()
        .context("the server must be a table")?;
    server.insert("command", value(program));
    server.insert("args", value(Array::from_iter(["mcp"])));
    // Codex passes no others on, and these tell which pane it runs in.
    let names = [ipc::TOKEN_ENV, ipc::SOCKET_ENV];
    server.insert("env_vars", value(Array::from_iter(names)));
    server.insert("tool_timeout_sec", value(TOOL_TIMEOUT_S));
    Ok(file.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn codex_keeps_its_other_settings() {
        let old = "# mine\nmodel = \"x\"\n\n[mcp_servers.other]\ncommand = \"y\" # why\n";
        let new = with_codex_server(old, r"C:\null-term.exe").unwrap();
        assert!(new.starts_with(old), "{new}");
        let file: DocumentMut = new.parse().unwrap();
        let server = &file["mcp_servers"][NAME];
        assert_eq!(server["command"].as_str(), Some(r"C:\null-term.exe"));
        assert_eq!(server["args"][0].as_str(), Some("mcp"));
        assert_eq!(server["env_vars"][0].as_str(), Some(ipc::TOKEN_ENV));
        assert_eq!(with_codex_server(&new, r"C:\null-term.exe").unwrap(), new);

        let moved = with_codex_server(&format!("{new}enabled = false\n"), "/new").unwrap();
        let file: DocumentMut = moved.parse().unwrap();
        let server = &file["mcp_servers"][NAME];
        assert_eq!(server["command"].as_str(), Some("/new"));
        assert_eq!(server["enabled"].as_bool(), Some(false));
    }

    #[test]
    fn cursor_keeps_its_other_settings() {
        let old = r#"{ "z": 1, "mcpServers": { "other": { "url": "y" } }, "a": 2 }"#;
        let new = with_cursor_server(old, "/app").unwrap();
        let file: Value = serde_json::from_str(&new).unwrap();
        let keys: Vec<_> = file.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["z", "mcpServers", "a"]);
        assert_eq!(file["mcpServers"]["other"]["url"], "y");
        let server = &file["mcpServers"][NAME];
        assert_eq!(server["command"], "/app");
        assert_eq!(server["args"], json!(["mcp", "--client", "cursor"]));
        assert_eq!(with_cursor_server(&new, "/app").unwrap(), new);

        assert!(with_cursor_server("", "/app").unwrap().contains("/app"));
        for wrong in ["[]", "{", r#"{ "mcpServers": 1 }"#, "{} // mine"] {
            with_cursor_server(wrong, "/app").unwrap_err();
        }
    }

    #[test]
    fn codex_settings_of_any_shape_work() {
        for old in ["", "mcp_servers = { other = { command = \"y\" } }\n"] {
            let new = with_codex_server(old, "/app").unwrap();
            let file: DocumentMut = new.parse().unwrap();
            let command = file["mcp_servers"][NAME]["command"].as_str();
            assert_eq!(command, Some("/app"), "{new}");
        }
        for wrong in ["mcp_servers = 1", "[mcp_servers]\nnull-term = 1", "["] {
            with_codex_server(wrong, "/app").unwrap_err();
        }
    }
}
