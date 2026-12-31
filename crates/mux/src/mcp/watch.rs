//! Tells agents which commands ran in a pane, and when something happens there.

use super::{
    Server, only_if, output,
    run::{DEFAULT_TIMEOUT_MS, MAX_TIMEOUT_MS, invalid},
    state_name,
};
use crate::{agent_status, pane::Pane};
use mux_protocol::{McpPolicies, MuxError, PaneId, TextPoint, TextRange};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;
use term::ShellCommand;
use tokio::time::{Instant, sleep};

pub const MAX_LISTED: usize = 50;
const MAX_PATTERN_CHARS: usize = 1000;
const CHECK: Duration = Duration::from_millis(100);
pub const STATES: [&str; 6] = [
    "idle",
    "running",
    "waiting_input",
    "waiting_approval",
    "done",
    "error",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetCommandBlocks {
    pane: Option<PaneId>,
    command: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WaitFor {
    pane: Option<PaneId>,
    panes: Option<Vec<PaneId>>,
    output: Option<String>,
    command_after: Option<u64>,
    agent_states: Option<Vec<String>>,
    timeout_ms: Option<u64>,
}

enum Condition {
    Output(Regex),
    CommandAfter(u64),
    AgentStates(Vec<String>),
    Exit,
}

impl Server {
    pub async fn get_command_blocks(&self, arguments: GetCommandBlocks) -> Result<Value, MuxError> {
        let id = self.target(arguments.pane)?;
        let is_remote = self.mux.pane(id)?.is_remote();
        if Some(id) != self.own() {
            let detail = match arguments.command {
                None => "List the last commands".into(),
                Some(number) => format!("Read the output of command {number}"),
            };
            let choose = |of: McpPolicies| of.history.max(only_if(is_remote, of.remote));
            self.permit("get_command_blocks", choose, id, detail, false)
                .await?;
        } else {
            self.record_unasked("get_command_blocks", id);
        }
        let pane = self.mux.pane(id)?;
        if pane.reads_secret() {
            return Err(MuxError::Denied {
                reason: "a password is being typed in the pane".into(),
            });
        }
        let mut term = pane.term.lock();
        let Some(number) = arguments.command else {
            let commands: Vec<_> = term.commands().collect();
            let first = commands.len().saturating_sub(MAX_LISTED);
            let commands: Vec<_> = commands[first..].iter().map(describe).collect();
            return Ok(json!({ "pane": id, "commands": commands }));
        };
        let command = term.commands().find(|command| command.number == number);
        let command = command.ok_or_else(|| invalid("command", "is not known in the pane"))?;
        let text = term.output_of(number);
        drop(term);
        let mut result = describe(&command);
        result["pane"] = id.into();
        // Null once it is gone from the scrollback.
        result["output"] = text
            .map(|text| output::shorten(&output::mask(&text)))
            .into();
        Ok(result)
    }

    pub async fn wait_for(&self, arguments: WaitFor) -> Result<Value, MuxError> {
        let limit = arguments.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        if !(1..=MAX_TIMEOUT_MS).contains(&limit) {
            let reason = format!("must be from 1 to {MAX_TIMEOUT_MS}");
            return Err(invalid("timeout_ms", reason));
        }
        let condition = condition(
            arguments.output,
            arguments.command_after,
            arguments.agent_states,
        )?;
        let ids = match (arguments.pane, arguments.panes) {
            (pane, None) => vec![self.target(pane)?],
            (Some(_), Some(_)) => {
                return Err(invalid("panes", "cannot be given together with \"pane\""));
            }
            (None, Some(panes)) => {
                if !(1..=MAX_LISTED).contains(&panes.len()) {
                    let reason = format!("must have from 1 to {MAX_LISTED} panes");
                    return Err(invalid("panes", reason));
                }
                // Command numbers differ between panes, and the user allows output for each pane.
                if !matches!(condition, Condition::AgentStates(_) | Condition::Exit) {
                    let reason = "cannot be used with \"output\" or \"command_after\"";
                    return Err(invalid("panes", reason));
                }
                panes
            }
        };
        for &id in &ids {
            self.mux.pane(id)?;
        }
        for &id in &ids {
            // Many patterns together tell what the pane shows, so this is the same as reading it.
            if let Condition::Output(pattern) = &condition
                && Some(id) != self.own()
            {
                let detail = format!("Watch the output for:\n{pattern}");
                let is_remote = self.mux.pane(id)?.is_remote();
                let choose = |of: McpPolicies| of.read.max(only_if(is_remote, of.remote));
                self.permit("read_pane", choose, id, detail, false).await?;
            } else {
                self.record_unasked("wait_for", id);
            }
        }

        let deadline = Instant::now() + Duration::from_millis(limit);
        let mut seen = None;
        loop {
            for &id in &ids {
                // Not held while sleeping, so that this ends when the user closes the pane.
                let pane = self.mux.pane(id)?;
                if let Some(mut result) = check(&pane, &condition, &mut seen) {
                    result["pane"] = id.into();
                    // The user allows reading the commands of other panes in "get_command_blocks".
                    if Some(id) != self.own()
                        && let Some(result) = result.as_object_mut()
                    {
                        result.remove("text");
                    }
                    return Ok(result);
                }
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(match ids[..] {
                    [id] => json!({ "pane": id, "reason": "timeout" }),
                    _ => json!({ "panes": ids, "reason": "timeout" }),
                });
            }
            sleep(left.min(CHECK)).await;
        }
    }
}

fn condition(
    output: Option<String>,
    command_after: Option<u64>,
    agent_states: Option<Vec<String>>,
) -> Result<Condition, MuxError> {
    match (output, command_after, agent_states) {
        (None, None, None) => Ok(Condition::Exit),
        (Some(pattern), None, None) => {
            if agent::visible(&pattern) != pattern {
                return Err(invalid("output", "contains invisible characters"));
            }
            if pattern.is_empty() || pattern.chars().count() > MAX_PATTERN_CHARS {
                let reason = format!("must have from 1 to {MAX_PATTERN_CHARS} characters");
                return Err(invalid("output", reason));
            }
            let pattern = Regex::new(&pattern);
            let pattern = pattern.map_err(|error| invalid("output", error.to_string()))?;
            Ok(Condition::Output(pattern))
        }
        (None, Some(number), None) => Ok(Condition::CommandAfter(number)),
        (None, None, Some(states)) => {
            if states.is_empty() || !states.iter().all(|state| STATES.contains(&state.as_str())) {
                let reason = format!("must be some of {}", STATES.join(", "));
                return Err(invalid("agent_states", reason));
            }
            Ok(Condition::AgentStates(states))
        }
        _ => Err(invalid("arguments", "can only have one thing to wait for")),
    }
}

/// `seen` is how many lines the pane had at the last check.
fn check(pane: &Pane, condition: &Condition, seen: &mut Option<u32>) -> Option<Value> {
    // First, so that what came just before the end still counts.
    let ended = *pane.ended.borrow();
    let is_secret = pane.reads_secret();
    match condition {
        Condition::Output(_) if is_secret => {}
        Condition::Output(pattern) => {
            let text = new_text(pane, seen);
            if let Some(found) = pattern.find(&output::mask(&text)) {
                let text = output::shorten(found.as_str());
                return Some(json!({ "reason": "output", "match": text }));
            }
        }
        Condition::CommandAfter(number) => {
            pane.end_interrupted();
            let term = pane.term.lock();
            let mut commands = term.commands();
            let command = commands.find(|command| command.number > *number && !command.is_running);
            if let Some(command) = command {
                let mut result = describe(&command);
                result["reason"] = "command".into();
                return Some(result);
            }
        }
        Condition::AgentStates(states) => {
            let status = agent_status(&pane.activity.lock().unwrap());
            let state = status.map(|status| state_name(status.state));
            if let Some(state) = state.filter(|state| states.iter().any(|wanted| wanted == state)) {
                return Some(json!({ "reason": "agent_state", "state": state }));
            }
        }
        Condition::Exit => {}
    }
    if let Some(code) = ended {
        return Some(json!({ "reason": "process_exit", "exit_code": code }));
    }
    let is_agent = matches!(condition, Condition::AgentStates(_));
    (is_secret && !is_agent).then(|| json!({ "reason": "needs_input" }))
}

/// The screen and the lines that scrolled out of it since the last check.
fn new_text(pane: &Pane, seen: &mut Option<u32>) -> String {
    let mut term = pane.term.lock();
    let total = term.line_count() as u32;
    let rows = u32::from(term.size().rows);
    let old = seen.replace(total).unwrap_or(total).min(total);
    term.text(TextRange {
        start: TextPoint {
            line: old.saturating_sub(rows),
            col: 0,
        },
        end: TextPoint {
            line: total.saturating_sub(1),
            col: u16::MAX,
        },
        block: false,
    })
}

fn describe(command: &ShellCommand) -> Value {
    json!({
        "command": command.number,
        "text": output::shorten(&output::mask(&command.text)),
        "running": command.is_running,
        "exit_code": command.exit_code,
        "duration_ms": command.duration.map(|duration| duration.as_millis() as u64),
    })
}
