//! Opens, types into and closes panes for agents.

use super::{
    Server, only_if,
    run::{MAX_COMMAND_CHARS, RISKY, check_cwd, invalid},
};
use crate::{NewPane, Run, pane::Pane};
use mux_protocol::{McpPolicies, Modes, MuxError, PaneId, SpawnTarget, SplitDir};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

pub const MAX_KEYS: usize = 32;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreatePane {
    #[serde(default)]
    place: Place,
    cwd: Option<PathBuf>,
}

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Place {
    #[default]
    Tab,
    Right,
    Down,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SendInput {
    pane: PaneId,
    #[serde(default)]
    text: String,
    #[serde(default)]
    keys: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClosePane {
    pane: PaneId,
}

impl Server {
    pub async fn create_pane(&self, arguments: CreatePane) -> Result<Value, MuxError> {
        let CreatePane { place, cwd } = arguments;
        let split = |dir| {
            let pane = self.own().ok_or_else(|| {
                let reason = "must be \"tab\", as you have no pane of your own to split";
                invalid("place", reason)
            })?;
            let ratio = 0.5;
            Ok(Some(SpawnTarget::Split { pane, dir, ratio }))
        };
        let split = match place {
            Place::Tab => None,
            Place::Right => split(SplitDir::Right)?,
            Place::Down => split(SplitDir::Down)?,
        };
        let cwd = match (cwd, self.own()) {
            (None, Some(own)) => self.mux.pane(own)?.cwd.lock().unwrap().clone(),
            (cwd, _) => cwd,
        };
        if let Some(cwd) = &cwd {
            check_cwd(cwd)?;
        }
        let place_name = match place {
            Place::Tab => "in a new tab",
            Place::Right => "to the right",
            Place::Down => "below",
        };
        let folder = cwd.as_ref().map_or_else(
            || "the home directory".into(),
            |cwd| cwd.display().to_string(),
        );
        let detail = format!("Open a shell {place_name}\nIn {folder}");
        self.permit("create_pane", |of| of.open, self.own(), detail, false)
            .await?;

        // It may be gone by now.
        if let Some(cwd) = &cwd {
            check_cwd(cwd)?;
        }
        let size = self.size()?;
        let target = split.unwrap_or_else(|| SpawnTarget::NewTab {
            window: self.window(),
        });
        let id = self.open(NewPane {
            target,
            run: Run::Shell,
            cwd,
            host: None,
            env: Vec::new(),
            size,
        })?;
        Ok(json!({ "pane": id }))
    }

    pub async fn send_input(&self, arguments: SendInput) -> Result<Value, MuxError> {
        let SendInput {
            pane: id,
            text,
            keys,
        } = arguments;
        check_input(&text, &keys)?;
        let is_remote = {
            let pane = self.mux.pane(id)?;
            check_open(&pane)?;
            pane.is_remote()
        };
        // The text comes last, so that it cannot pass for something else.
        let pressed = keys.join(", ");
        let detail = match (text.is_empty(), keys.is_empty()) {
            (true, _) => format!("Press {pressed}"),
            (false, true) => format!("Type:\n{text}"),
            (false, false) => format!("Press {pressed} after typing:\n{text}"),
        };
        let is_harmful = RISKY.is_match(&text);
        let choose = |of: McpPolicies| {
            let policy = of.input.max(only_if(is_remote, of.remote));
            policy.max(only_if(is_harmful, of.harmful))
        };
        self.permit("send_input", choose, id, detail, is_remote || is_harmful)
            .await?;

        let pane = self.mux.pane(id)?;
        check_open(&pane)?;
        if pane.is_remote() && !is_remote {
            return Err(MuxError::Busy {
                reason: "the pane went to another machine in the meantime".into(),
            });
        }
        let (modes, last) = {
            let term = pane.term.lock();
            (term.modes(), term.commands().last())
        };
        let data = encode(&text, &keys, modes)?;
        pane.term.lock().note_input(&data);
        pane.write(data);
        // From before the input, to wait for the command that it starts.
        Ok(json!({ "last_command": last.map_or(0, |command| command.number) }))
    }

    pub async fn close_pane(&self, ClosePane { pane: id }: ClosePane) -> Result<Value, MuxError> {
        self.mux.pane(id)?;
        if !self.opened.lock().unwrap().contains(&id) {
            return Err(MuxError::Denied {
                reason: "you can only close panes that you opened since you connected".into(),
            });
        }
        let detail = "Close the pane and end what runs in it".into();
        self.permit("close_pane", |of| of.close, id, detail, false)
            .await?;
        self.mux.pane(id)?.close();
        Ok(json!({}))
    }
}

/// Input for a pane that has ended would close it, and passwords are up to the user.
pub fn check_open(pane: &Pane) -> Result<(), MuxError> {
    if pane.ended.borrow().is_some() {
        return Err(invalid("pane", "its program has ended"));
    }
    if pane.reads_secret() {
        return Err(MuxError::Denied {
            reason: "a password is being typed in the pane".into(),
        });
    }
    Ok(())
}

/// The user has to see all of what is going to be typed.
fn check_input(text: &str, keys: &[String]) -> Result<(), MuxError> {
    if text.is_empty() && keys.is_empty() {
        return Err(invalid("text", "is needed if there are no keys"));
    }
    let shown = text.replace('\n', "");
    if agent::visible(&shown) != shown {
        let reason = "contains invisible characters; use \"keys\" for keys such as tab";
        return Err(invalid("text", reason));
    }
    if text.chars().count() > MAX_COMMAND_CHARS {
        let reason = format!("has more than {MAX_COMMAND_CHARS} characters");
        return Err(invalid("text", reason));
    }
    if keys.len() > MAX_KEYS {
        return Err(invalid("keys", format!("has more than {MAX_KEYS} keys")));
    }
    encode("", keys, Modes::default()).map(|_| ())
}

pub fn encode(text: &str, keys: &[String], modes: Modes) -> Result<Vec<u8>, MuxError> {
    let mut data = match text {
        "" => String::new(),
        _ if modes.bracketed_paste => format!("\x1b[200~{text}\x1b[201~"),
        _ => text.replace('\n', "\r"),
    }
    .into_bytes();
    for name in keys {
        let arrow = |letter| {
            let start = if modes.app_cursor { "\x1bO" } else { "\x1b[" };
            format!("{start}{letter}").into_bytes()
        };
        let key = match name.as_str() {
            "enter" => b"\r".to_vec(),
            "tab" => b"\t".to_vec(),
            "shift-tab" => b"\x1b[Z".to_vec(),
            "escape" => b"\x1b".to_vec(),
            "backspace" => b"\x7f".to_vec(),
            "up" => arrow('A'),
            "down" => arrow('B'),
            "right" => arrow('C'),
            "left" => arrow('D'),
            _ => match name.strip_prefix("ctrl-").map(str::as_bytes) {
                Some([letter @ b'a'..=b'z']) => vec![letter & 0x1f],
                _ => return Err(invalid("keys", "contains an unknown key")),
            },
        };
        data.extend(key);
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_becomes_what_the_program_expects() {
        let keys = |names: &[&str]| {
            names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>()
        };
        let plain = Modes::default();
        let set = Modes {
            app_cursor: true,
            bracketed_paste: true,
            ..plain
        };
        let named = keys(&["up", "ctrl-c", "enter"]);
        assert_eq!(encode("a\nb", &named, plain).unwrap(), b"a\rb\x1b[A\x03\r");
        assert_eq!(
            encode("a\nb", &named, set).unwrap(),
            b"\x1b[200~a\nb\x1b[201~\x1bOA\x03\r"
        );
        assert_eq!(encode("", &keys(&["enter"]), set).unwrap(), b"\r");
        for wrong in ["", "ctrl-", "ctrl-C", "ctrl-ab", "Enter"] {
            assert!(check_input("", &keys(&[wrong])).is_err(), "{wrong}");
        }
        for wrong in ["", "\x1b[201~", "a\tb", "a\rb", "a\u{202e}"] {
            assert!(check_input(wrong, &[]).is_err(), "{wrong:?}");
        }
        assert!(check_input("한글\nls", &[]).is_ok());
    }
}
