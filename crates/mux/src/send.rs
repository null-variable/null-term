//! Hands text from one pane to the agent in another.

use crate::{
    Mux, agent_status,
    mcp::{check_open, mask, shorten},
};
use mux_protocol::{AgentState, MuxError, PaneId, TextRange};

impl Mux {
    /// Only types the text. The user looks at it, adds a question and presses Enter.
    pub(crate) fn send_to_agent(
        &self,
        from: PaneId,
        range: Option<TextRange>,
        to: PaneId,
    ) -> Result<(), MuxError> {
        let source = self.pane(from)?;
        let text = {
            let mut term = source.term.lock();
            match range {
                Some(range) => fit(&term.text(range)),
                None => {
                    let ended = term.commands().filter(|command| command.duration.is_some());
                    let command = ended
                        .last()
                        .ok_or_else(|| busy("no command has ended yet"))?;
                    let output = term.output_of(command.number).unwrap_or_default();
                    describe(&command.text, command.exit_code, &output)
                }
            }
        };
        if text.is_empty() {
            return Err(busy("there is no text to send"));
        }

        self.paste_to_agent(to, &text, "")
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

fn describe(command: &str, exit_code: Option<i64>, output: &str) -> String {
    let mut parts = Vec::new();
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
            describe("make", Some(2), "a\r\n\x1b[201~API_TOKEN=abc\n\n"),
            "$ make\na\n[201~API_TOKEN=[masked]\n(exit code 2)"
        );
        assert_eq!(describe("", None, "out"), "out");
        assert_eq!(describe("true", Some(0), ""), "$ true\n(exit code 0)");
    }
}
