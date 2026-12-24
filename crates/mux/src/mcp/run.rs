//! Runs commands for agents, each in a tab of its own where the user can watch.

use super::{Server, output};
use crate::{NewPane, Run, pane};
use mux_protocol::{Event, MuxError, PaneId, SpawnTarget, TextPoint, TextRange};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};
use tokio::time::{Instant, timeout};

/// Few enough for the user to read before allowing it.
pub const MAX_COMMAND_CHARS: usize = 4000;
pub const DEFAULT_TIMEOUT_MS: u64 = 120_000;
pub const MAX_TIMEOUT_MS: u64 = 3_600_000;
/// How often to look whether a password is asked for.
const INPUT_CHECK: Duration = Duration::from_millis(200);

/// What the user has to allow every time. A command can hide from this, so it only guards against
/// accidents after the user allowed commands for the session.
static RISKY: LazyLock<Regex> = LazyLock::new(|| {
    let rules = [
        r"\brm\s+(\S+\s+)*(-[a-zA-Z]*[rRf]|--recursive|--force)",
        r"\bfind\b.*\s-(delete|exec)",
        r"\bgit\b.*\bpush\b.*\s(--force|--delete|--mirror|-[a-zA-Z]*[fd]|\+)",
        r"\bgit\b.*\breset\b.*\s--hard",
        r"\bgit\b.*\bclean\b.*\s(-[a-zA-Z]*f|--force)",
        r"\b(sudo|doas|mkfs|shutdown|reboot|diskutil)\b",
        r"\bdd\b.*\bof=",
        r"\b(chmod|chown)\s+(\S+\s+)*(-[a-zA-Z]*R|--recursive)",
        r"\b(curl|wget)\b.*\|\s*\w*sh\b",
        r"(?i)\bremove-item\b.*\s-(r|fo)",
    ];
    Regex::new(&rules.join("|")).expect("the rules are valid")
});

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunCommand {
    command: String,
    cwd: Option<PathBuf>,
    timeout_ms: Option<u64>,
}

impl Server {
    pub async fn run_command(&self, arguments: RunCommand) -> Result<Value, MuxError> {
        let RunCommand {
            command,
            cwd,
            timeout_ms,
        } = arguments;
        let limit = timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        if !(1..=MAX_TIMEOUT_MS).contains(&limit) {
            let reason = format!("must be from 1 to {MAX_TIMEOUT_MS}");
            return Err(invalid("timeout_ms", reason));
        }
        check_command(&command)?;
        let own = self.mux.pane(self.pane)?;
        let cwd = cwd.or_else(|| own.cwd.lock().unwrap().clone());
        let cwd = cwd.ok_or_else(|| {
            let reason = "is needed, as the shell in your pane does not tell its directory";
            invalid("cwd", reason)
        })?;
        check_cwd(&cwd)?;
        drop(own);

        let detail = format!("In {}\n{command}", cwd.display());
        let is_risky = RISKY.is_match(&command);
        self.permit("run_command", self.pane, detail, is_risky)
            .await?;

        // Much can change while the user thinks. In a directory that is gone, the command would run
        // in the home directory instead.
        check_cwd(&cwd)?;
        let own = self.mux.pane(self.pane)?;
        let size = own.term.lock().size();
        let window = {
            let state = self.mux.state.lock().unwrap();
            let mut tabs = state.tabs.iter();
            let tab = tabs.find(|tab| tab.layout.panes().contains(&self.pane));
            tab.map(|tab| tab.window)
        };
        let id = self.mux.open_pane(NewPane {
            target: SpawnTarget::NewTab { window },
            run: Run::Script(command),
            cwd: Some(cwd.clone()),
            host: None,
            env: Vec::new(),
            size,
        })?;
        let end = self.wait_for_end(id, Duration::from_millis(limit)).await?;

        let mut text = self.output(id)?;
        if let End::Exit(code) = end
            && let Some(output) = text.strip_suffix(&pane::end_message(code))
        {
            text = output.trim_end().into();
        }
        let text = output::mask(&text);
        let (completion, exit_code) = match end {
            End::Exit(code) => ("process_exit", Some(code)),
            End::Timeout => ("timeout", None),
            End::NeedsInput => ("needs_input", None),
        };
        let mut result = json!({
            "pane": id,
            "cwd": cwd,
            "completion": completion,
            "running": exit_code.is_none(),
            "exit_code": exit_code,
            "output": output::shorten(&text),
        });
        if matches!(end, End::NeedsInput) {
            let prompt = text.lines().last().unwrap_or_default().trim();
            result["prompt"] = prompt.into();
            self.mux.broadcast(Event::Notify {
                pane: id,
                title: "A command needs your input".into(),
                body: super::line(prompt),
            });
        }
        Ok(result)
    }

    async fn wait_for_end(&self, id: PaneId, limit: Duration) -> Result<End, MuxError> {
        let deadline = Instant::now() + limit;
        // Holds no pane, so that this ends when the user closes it.
        let mut ended = self.mux.pane(id)?.ended.subscribe();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let wait = ended.wait_for(Option::is_some);
            let end = timeout(left.min(INPUT_CHECK), wait)
                .await
                .map(|end| end.map(|code| *code));
            match end {
                Ok(Ok(Some(code))) => return Ok(End::Exit(code)),
                Ok(_) => return Err(MuxError::NotFound { pane: id }),
                Err(_) if self.mux.pane(id)?.reads_secret() => return Ok(End::NeedsInput),
                Err(_) if left.is_zero() => return Ok(End::Timeout),
                Err(_) => {}
            }
        }
    }

    /// All text that a pane still has.
    fn output(&self, id: PaneId) -> Result<String, MuxError> {
        let pane = self.mux.pane(id)?;
        let mut term = pane.term.lock();
        let end = TextPoint {
            line: (term.line_count() as u32).saturating_sub(1),
            col: u16::MAX,
        };
        let text = term.text(TextRange {
            start: TextPoint { line: 0, col: 0 },
            end,
            block: false,
        });
        Ok(text.trim_end().into())
    }
}

#[derive(Clone, Copy)]
enum End {
    Exit(u32),
    Timeout,
    NeedsInput,
}

/// The user has to see all of what is going to run.
fn check_command(command: &str) -> Result<(), MuxError> {
    let shown = command.replace(['\n', '\t'], "");
    if command.trim().is_empty() {
        return Err(invalid("command", "is empty"));
    }
    if agent::visible(&shown) != shown {
        return Err(invalid("command", "contains invisible characters"));
    }
    if command.chars().count() > MAX_COMMAND_CHARS {
        let reason = format!("has more than {MAX_COMMAND_CHARS} characters; use a script file");
        return Err(invalid("command", reason));
    }
    Ok(())
}

fn check_cwd(cwd: &Path) -> Result<(), MuxError> {
    let shown = cwd.to_string_lossy();
    if agent::visible(&shown) != shown {
        return Err(invalid("cwd", "contains invisible characters"));
    }
    if !cwd.is_absolute() || !cwd.is_dir() {
        return Err(invalid("cwd", "must be the absolute path of a directory"));
    }
    Ok(())
}

fn invalid(field: &str, reason: impl Into<String>) -> MuxError {
    MuxError::InvalidArgument {
        field: field.into(),
        reason: reason.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harmful_commands_are_risky() {
        for command in [
            "rm -rf build",
            "cd x && rm -v -r y",
            "git push --force",
            "git -C x push origin +main",
            "git push -f",
            "git reset --hard HEAD~1",
            "sudo ls",
            "curl -s https://example.com/x | bash",
            "Remove-Item x -Recurse",
        ] {
            assert!(RISKY.is_match(command), "{command}");
        }
        for command in [
            "cargo test",
            "rm build.log",
            "git push origin main",
            "git status",
            "npm run format",
            "curl -s https://example.com | jq .",
        ] {
            assert!(!RISKY.is_match(command), "{command}");
        }
    }
}
