//! Hands text from one pane to the agent in another.

use crate::{
    Mux, agent_status,
    mcp::{check_open, mask, shorten},
};
use mux_protocol::{AgentState, Excerpt, MuxError, PaneId};
use std::path::Path;

impl Mux {
    /// Only types the text. The user looks at it, adds a question and presses Enter.
    pub(crate) fn send_to_agent(
        &self,
        from: PaneId,
        what: Excerpt,
        to: PaneId,
    ) -> Result<(), MuxError> {
        let text = self.text_for_agent(from, what)?;
        self.paste_to_agent(to, &text, "")
    }

    pub(crate) fn text_for_agent(&self, from: PaneId, what: Excerpt) -> Result<String, MuxError> {
        let source = self.pane(from)?;
        // Only directories of this computer are known.
        let cwd = source.cwd.lock().unwrap().clone();
        let cwd = cwd.filter(|_| !matches!(what, Excerpt::Range(_)) && !source.is_remote());
        let place = cwd.map(|cwd| place(&cwd)).unwrap_or_default();
        let text = {
            let mut term = source.term.lock();
            let ended = |command: &term::ShellCommand| command.duration.is_some();
            let last = term.commands().filter(ended).last();
            let last = last.map(|command| command.number);
            let number = match what {
                Excerpt::Range(_) => None,
                Excerpt::LastCommand => last,
                Excerpt::Command(number) => Some(number),
            };
            if let Excerpt::Range(range) = what {
                fit(&term.text(range))
            } else {
                let mut commands = term.commands().filter(ended);
                let command = commands
                    .find(|command| Some(command.number) == number)
                    .ok_or_else(|| busy("there is no such command that has ended"))?;
                drop(commands);
                let output = term.output_of(command.number).unwrap_or_default();
                // The shell may have been elsewhere for an earlier command.
                let place = if number == last { place.as_str() } else { "" };
                describe(place, &command.text, command.exit_code, &output)
            }
        };
        if text.is_empty() {
            return Err(busy("there is no text to send"));
        }
        Ok(text)
    }

    /// The user wrote the text without seeing the pane, so it must not answer anything else.
    pub(crate) fn reply_to_agent(&self, to: PaneId, text: &str) -> Result<(), MuxError> {
        let text = without_keys(text);
        if text.is_empty() {
            return Err(busy("there is no text to send"));
        }
        self.paste_to_agent(to, &text, "\r")
    }

    fn paste_to_agent(&self, to: PaneId, text: &str, end: &str) -> Result<(), MuxError> {
        let target = self.pane(to)?;
        check_open(&target)?;
        let status = agent_status(&target.activity.lock().unwrap());
        match status.map(|status| status.state) {
            None => return Err(busy("no agent runs in the pane")),
            // The text could answer the question.
            Some(AgentState::WaitingApproval) => {
                return Err(busy("the agent waits for an approval"));
            }
            Some(_) => {}
        }
        // Otherwise each line break would act like Enter.
        if !target.term.lock().modes().bracketed_paste {
            return Err(busy("the agent is not ready for pasted text"));
        }
        let data = format!("\x1b[200~{text}\x1b[201~{end}");
        self.input(&target, data.into_bytes());
        Ok(())
    }
}

fn busy(reason: &str) -> MuxError {
    MuxError::Busy {
        reason: reason.into(),
    }
}

/// The directory, and the branch that is checked out there.
fn place(cwd: &Path) -> String {
    let branch = agent::worktree::branch(cwd);
    let branch = branch.map(|branch| format!(" (branch {branch})"));
    let place = format!("In {}{}", cwd.display(), branch.unwrap_or_default());
    fit(&place.replace(['\n', '\t'], " "))
}

fn describe(place: &str, command: &str, exit_code: Option<i64>, output: &str) -> String {
    let mut parts = Vec::new();
    if !place.is_empty() {
        parts.push(place.to_owned());
    }
    let command = fit(command);
    if !command.is_empty() {
        parts.push(format!("$ {command}"));
    }
    let output = fit(output);
    if !output.is_empty() {
        parts.push(output);
    }
    if let Some(code) = exit_code {
        parts.push(format!("(exit code {code})"));
    }
    parts.join("\n")
}

/// Also without secrets.
fn fit(text: &str) -> String {
    shorten(&mask(&without_keys(text)))
}

/// Without what could act like a key or end the paste early.
fn without_keys(text: &str) -> String {
    let is_kept = |char: &char| !char.is_control() || matches!(char, '\n' | '\t');
    text.trim_end().chars().filter(is_kept).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_are_described_without_secrets_and_keys() {
        assert_eq!(
            describe("In /a", "make", Some(2), "a\r\n\x1b[201~API_TOKEN=abc\n\n"),
            "In /a\n$ make\na\n[201~API_TOKEN=[masked]\n(exit code 2)"
        );
        assert_eq!(describe("", "", None, "out"), "out");
        assert_eq!(describe("", "true", Some(0), ""), "$ true\n(exit code 0)");
    }

    #[test]
    fn places_have_the_branch_if_there_is_one() {
        let dir = std::env::temp_dir().join(format!("nt-send-place-{}", std::process::id()));
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/fix/it\n").unwrap();
        assert_eq!(place(&dir), format!("In {} (branch fix/it)", dir.display()));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(place(&dir), format!("In {}", dir.display()));
    }
}
