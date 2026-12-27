//! Shell commands that an agent suggests for what the user wants to do.

use super::{agent_of, invalid, line};
use crate::{
    Mux, io_error,
    mcp::{RISKY, check_command, mask, shorten},
};
use agent_client_protocol::{
    AcpAgent, Agent, Client, Error,
    schema::ProtocolVersion,
    v1::{
        ConnectionTo,
        schema::{
            ContentBlock, Implementation, InitializeRequest, NewSessionRequest, PromptRequest,
            RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
            SessionNotification, SessionUpdate, TextContent,
        },
    },
};
use mux_protocol::{MuxError, PaneId, Response, Risk, Suggestion};
use serde::Deserialize;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(120);
const MAX_SUGGESTIONS: usize = 3;
const LAST_COMMANDS: usize = 5;
const MAX_WISH_CHARS: usize = 2000;
const MAX_ANSWER_BYTES: usize = 64 * 1024;

/// What an agent answers for one command.
#[derive(Deserialize)]
struct Answer {
    command: String,
    #[serde(default)]
    about: String,
    #[serde(default)]
    risk: Option<String>,
}

impl Mux {
    /// Runs an agent for this one question. It gets no access to files, terminals or tools.
    pub async fn suggest(
        &self,
        pane: PaneId,
        cmd: Vec<String>,
        text: String,
    ) -> Result<Response, MuxError> {
        if text.trim().is_empty() {
            return Err(invalid("text", "is empty"));
        }
        if text.chars().count() > MAX_WISH_CHARS {
            return Err(invalid("text", "is too long"));
        }
        let agent = agent_of(&cmd)?;
        let (root, question) = self.question(pane, &text)?;
        let answer = timeout(PATIENCE, ask(agent, root, question)).await;
        let answer = answer.map_err(|_| MuxError::Timeout)?;
        let answer = answer.map_err(|error| io_error(shorten(&error.to_string())))?;
        Ok(Response::Suggestions(suggestions(&answer)?))
    }

    /// The directory for the agent, and all that it is told.
    fn question(&self, pane: PaneId, wish: &str) -> Result<(PathBuf, String), MuxError> {
        let pane = self.pane(pane)?;
        let is_remote = pane.is_remote();
        let shell = pane.foreground_name();
        let cwd = pane.cwd.lock().unwrap().clone();
        let mut last: Vec<_> = {
            let term = pane.term.lock();
            term.commands().map(|command| command.text).collect()
        };
        last.retain(|command| !command.is_empty());
        let last = last.split_off(last.len().saturating_sub(LAST_COMMANDS));

        let mut facts = Vec::new();
        if is_remote {
            facts.push("The shell runs on another computer, whose system is not known.".into());
        } else {
            facts.push(format!("Operating system: {}", std::env::consts::OS));
            if let Some(shell) = shell {
                facts.push(format!("Shell: {}", line(&shell)));
            }
        }
        if let Some(cwd) = &cwd {
            facts.push(format!(
                "Directory: {}",
                line(&mask(&cwd.to_string_lossy()))
            ));
        }
        if !last.is_empty() {
            facts.push("Last commands, oldest first:".into());
            facts.extend(last.iter().map(|command| line(&mask(command))));
        }
        let question = format!(
            "Suggest shell commands for the request below. Do not run anything and do not use any \
             tools. Answer only with a JSON array of 1 to {MAX_SUGGESTIONS} objects, best first, \
             like this:\n\
             [{{\"command\": \"ls -l\", \"about\": \"Lists the files\", \"risk\": null}}]\n\
             \"command\" is a single line. \"about\" is one short sentence in the language of the \
             request. \"risk\" is \"deletes\" if the command deletes or overwrites data, \
             \"permissions\" if it changes permissions or needs more of them, \"network\" if it \
             uses the network, and otherwise null.\n\n{}\n\nRequest: {}",
            facts.join("\n"),
            mask(wish.trim()),
        );
        // A directory on another computer means nothing here.
        let root = cwd.filter(|cwd| !is_remote && cwd.is_absolute() && cwd.is_dir());
        Ok((root.unwrap_or_else(std::env::temp_dir), question))
    }
}

/// All that the agent says in one turn.
async fn ask(agent: AcpAgent, root: PathBuf, question: String) -> Result<String, Error> {
    let answer = Arc::new(Mutex::new(String::new()));
    let heard = answer.clone();
    Client
        .v1()
        .on_receive_notification(
            async move |notification: SessionNotification, _cx| {
                if let SessionUpdate::AgentMessageChunk(chunk) = notification.update
                    && let ContentBlock::Text(text) = chunk.content
                {
                    let mut heard = heard.lock().unwrap();
                    if heard.len() + text.text.len() <= MAX_ANSWER_BYTES {
                        heard.push_str(&text.text);
                    }
                }
                Ok(())
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            async move |_: RequestPermissionRequest, responder, _cx| {
                let outcome = RequestPermissionOutcome::Cancelled;
                responder.respond(RequestPermissionResponse::new(outcome))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_with(agent, async move |cx: ConnectionTo<Agent>| {
            let hello = InitializeRequest::new(ProtocolVersion::V1)
                .client_info(Implementation::new("null-term", env!("CARGO_PKG_VERSION")));
            cx.send_request(hello).block_task().await?;
            let session = cx.send_request(NewSessionRequest::new(root));
            let session = session.block_task().await?.session_id;
            let content = vec![ContentBlock::Text(TextContent::new(question))];
            let turn = cx.send_request(PromptRequest::new(session, content));
            turn.block_task().await?;
            Ok(())
        })
        .await?;
    let answer = std::mem::take(&mut *answer.lock().unwrap());
    Ok(answer)
}

fn suggestions(answer: &str) -> Result<Vec<Suggestion>, MuxError> {
    // Agents like to put text or a code fence around it.
    let array = answer.find('[').zip(answer.rfind(']'));
    let array = array.and_then(|(start, end)| answer.get(start..=end));
    let answers: Option<Vec<Answer>> = array.and_then(|array| serde_json::from_str(array).ok());
    let answers = answers.ok_or_else(|| MuxError::Io {
        message: "the agent did not answer with commands".into(),
    })?;
    let suggestions = answers.into_iter().filter_map(|answer| {
        let command = answer.command.trim().to_owned();
        // More lines could run before the user has seen them.
        if command.contains(char::is_control) || check_command(&command).is_err() {
            return None;
        }
        let risk = match answer.risk.as_deref() {
            Some("deletes") => Some(Risk::Deletes),
            Some("permissions") => Some(Risk::Permissions),
            // The agent must not make it look harmless.
            _ if RISKY.is_match(&command) => Some(Risk::Other),
            Some("network") => Some(Risk::Network),
            _ => None,
        };
        let about = line(&answer.about);
        Some(Suggestion {
            command,
            about,
            risk,
        })
    });
    Ok(suggestions.take(MAX_SUGGESTIONS).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_read_with_care() {
        let answer = r#"Here you are:
```json
[{"command": "echo a\nrm b", "about": "two lines"},
 {"command": " ls ", "about": "Lists\nfiles", "risk": null},
 {"command": "rm -rf x", "about": "", "risk": "network"},
 {"command": "curl x", "risk": "network"},
 {"command": "pwd"}]
```"#;
        let found = suggestions(answer).unwrap();
        let found: Vec<_> = found
            .iter()
            .map(|found| (&*found.command, &*found.about, found.risk))
            .collect();
        assert_eq!(
            found,
            [
                ("ls", "Lists files", None),
                ("rm -rf x", "", Some(Risk::Other)),
                ("curl x", "", Some(Risk::Network)),
            ]
        );
        assert!(suggestions("[]").unwrap().is_empty());
        assert!(suggestions("I cannot do that").is_err());
        assert!(suggestions("] [").is_err());
    }
}
