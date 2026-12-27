//! Commands that an agent runs in panes, where the user can watch and step in.

use super::invalid;
use crate::{
    Mux, NewPane, Run,
    mcp::{RISKY, check_command, check_cwd, mask},
    permission::{Wanted, source_name},
};
use agent_client_protocol::v1::schema::{
    CreateTerminalRequest, TerminalExitStatus, TerminalId, TerminalOutputResponse,
};
use mux_protocol::{
    ChatId, Decision, GridSize, MuxError, PaneId, QUICK_WINDOW, SpawnTarget, Subject,
};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
};

const DEFAULT_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

/// The panes that one conversation opened.
#[derive(Default)]
pub struct Terminals(Mutex<Known>);

#[derive(Default)]
struct Known {
    /// The user allowed all commands that are not risky.
    allowed: bool,
    open: BTreeMap<PaneId, Terminal>,
    /// The agent is done with these. They stay for the user until the next command.
    released: Vec<PaneId>,
}

#[derive(Clone, Copy)]
pub struct Terminal {
    pub pane: PaneId,
    /// How many bytes of output the agent wants at most.
    limit: usize,
}

impl Terminals {
    pub fn find(&self, id: &TerminalId) -> Result<Terminal, MuxError> {
        let pane: Option<PaneId> = id.0.parse().ok();
        let known = self.0.lock().unwrap();
        let terminal = pane.and_then(|pane| known.open.get(&pane).copied());
        terminal.ok_or_else(|| invalid("terminalId", "not found"))
    }
}

impl Mux {
    pub async fn open_terminal(
        self: &Arc<Self>,
        chat: ChatId,
        terminals: &Terminals,
        root: &Path,
        request: CreateTerminalRequest,
    ) -> Result<TerminalId, MuxError> {
        let limit = request.output_byte_limit;
        let limit = limit.map_or(DEFAULT_OUTPUT_BYTES, |limit| {
            limit.min(MAX_OUTPUT_BYTES as u64) as usize
        });
        let script = script(request.command, &request.args)?;
        check_command(&script)?;
        let cwd = request.cwd.unwrap_or_else(|| root.into());
        check_cwd(&cwd)?;
        let env: Vec<_> = request.env.into_iter().map(|v| (v.name, v.value)).collect();
        let detail = describe(&cwd, &env, &script)?;
        let is_risky = RISKY.is_match(&script);
        self.permit_command(chat, terminals, detail, is_risky)
            .await?;

        // Much can change while the user thinks.
        check_cwd(&cwd)?;
        let window = {
            let state = self.state.lock().unwrap();
            let mut tabs = state.tabs.iter();
            let tab = tabs.find(|tab| tab.window != QUICK_WINDOW);
            tab.map(|tab| tab.window)
        };
        let pane = self.open_pane(NewPane {
            target: SpawnTarget::NewTab { window },
            run: Run::Script(script),
            cwd: Some(cwd),
            host: None,
            env,
            // Until a window shows it.
            size: GridSize {
                cols: 80,
                rows: 24,
                cell_px: (8, 16),
            },
        })?;
        let released = {
            let mut known = terminals.0.lock().unwrap();
            known.open.insert(pane, Terminal { pane, limit });
            std::mem::take(&mut known.released)
        };
        // Only now, so that the window does not lose its last tab in between.
        for old in released {
            // Fails only if the user has closed it already.
            if let Ok(old) = self.pane(old) {
                old.close();
            }
        }
        Ok(TerminalId::new(pane.to_string()))
    }

    async fn permit_command(
        &self,
        chat: ChatId,
        terminals: &Terminals,
        detail: String,
        is_risky: bool,
    ) -> Result<(), MuxError> {
        let from = Subject::Chat(chat);
        let record = self
            .audit
            .record("run_command", from.clone(), None, mask(&detail));
        if !is_risky && terminals.0.lock().unwrap().allowed {
            record.end("allow", "session");
            return Ok(());
        }
        let wanted = Wanted {
            pane: None,
            from,
            tool: "run_command",
            detail,
            can_remember: !is_risky,
        };
        match self.ask(wanted).await {
            Ok((Decision::AllowOnce, source)) => record.end("allow_once", source_name(source)),
            Ok((Decision::AllowSession, source)) => {
                record.end("allow_session", source_name(source));
                terminals.0.lock().unwrap().allowed = true;
            }
            Ok((Decision::Deny, source)) => {
                record.end("deny", source_name(source));
                return Err(MuxError::Denied {
                    reason: "the user did not allow it".into(),
                });
            }
            Err(error) => {
                if error == MuxError::Timeout {
                    record.end("deny", "timeout");
                }
                return Err(error);
            }
        }
        Ok(())
    }

    pub fn terminal_output(&self, terminal: &Terminal) -> TerminalOutputResponse {
        let Ok((text, code)) = self.output(terminal.pane) else {
            return TerminalOutputResponse::new("[The user closed the terminal.]", false)
                .exit_status(TerminalExitStatus::new());
        };
        let (text, truncated) = last_bytes(mask(&text), terminal.limit);
        let status = code.map(|code| TerminalExitStatus::new().exit_code(code));
        TerminalOutputResponse::new(text, truncated).exit_status(status)
    }

    /// Has no exit code if the user closes the pane.
    pub async fn terminal_end(&self, pane: PaneId) -> TerminalExitStatus {
        // Holds no pane, so that this ends when the user closes it.
        let ended = self.pane(pane).map(|pane| pane.ended.subscribe());
        let code = match ended {
            Ok(mut ended) => ended
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|code| *code),
            Err(_) => None,
        };
        TerminalExitStatus::new().exit_code(code)
    }

    /// Ends the command. Its output stays.
    pub fn kill_terminal(&self, pane: PaneId) {
        // Fails only if the user has closed it already.
        if let Ok(pane) = self.pane(pane)
            && pane.ended.borrow().is_none()
        {
            pane.end_program();
        }
    }

    pub fn release_terminal(&self, terminals: &Terminals, pane: PaneId) {
        self.kill_terminal(pane);
        let mut known = terminals.0.lock().unwrap();
        known.open.remove(&pane);
        known.released.push(pane);
    }
}

/// Agents send either a program with its arguments or a whole command line.
fn script(command: String, args: &[String]) -> Result<String, MuxError> {
    if args.is_empty() {
        return Ok(command);
    }
    let words = std::iter::once(&*command).chain(args.iter().map(String::as_str));
    shlex::try_join(words).map_err(|_| invalid("command", "contains a zero byte"))
}

/// The user has to see all that can change what the command does.
fn describe(cwd: &Path, env: &[(String, String)], script: &str) -> Result<String, MuxError> {
    let mut lines = vec![format!("In {}", cwd.display())];
    for (name, value) in env {
        if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
            return Err(invalid("env", "has an invalid entry"));
        }
        let entry = format!("With {name}={value:?}");
        check_command(&entry)?;
        lines.push(entry);
    }
    lines.push(script.into());
    Ok(lines.join("\n"))
}

fn last_bytes(mut text: String, limit: usize) -> (String, bool) {
    if text.len() <= limit {
        return (text, false);
    }
    let start = text.ceil_char_boundary(text.len() - limit);
    (text.split_off(start), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_stay_apart_and_lines_stay_whole() {
        let args = ["it's".to_owned(), "$HOME; ls".to_owned()];
        let joined = script("echo".into(), &args).unwrap();
        assert_eq!(
            shlex::split(&joined).unwrap(),
            ["echo", "it's", "$HOME; ls"]
        );
        assert_eq!(script("a | b".into(), &[]).unwrap(), "a | b");
        assert!(script("echo".into(), &["\0".into()]).is_err());
    }

    #[test]
    fn the_user_sees_the_environment() {
        let cwd = Path::new("dir");
        let env = |name: &str, value: &str| [(name.to_owned(), value.to_owned())];
        let shown = describe(cwd, &env("A", "b\nc"), "make").unwrap();
        assert_eq!(shown, "In dir\nWith A=\"b\\nc\"\nmake");
        assert!(describe(cwd, &env("A=B", "c"), "make").is_err());
        assert!(describe(cwd, &env("A", "\0"), "make").is_err());
    }

    #[test]
    fn long_output_keeps_its_end() {
        assert_eq!(last_bytes("abc".into(), 3), ("abc".into(), false));
        assert_eq!(last_bytes("abc".into(), 2), ("bc".into(), true));
        assert_eq!(last_bytes("한글".into(), 4), ("글".into(), true));
        assert_eq!(last_bytes("abc".into(), 0), (String::new(), true));
    }
}
