//! Conversations with coding agents that speak the Agent Client Protocol. The mux holds them, and
//! clients only show them.

use crate::PaneId;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub type ChatId = u64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum AcpRequest {
    /// Answered with `Response::Chat` at once. `Event::ChatChanged` tells how it goes.
    Start {
        /// For the user to read.
        name: String,
        /// Speaks ACP on its standard input and output.
        cmd: Vec<String>,
        /// The only directory whose files the agent gets through the mux.
        root: PathBuf,
        /// Goes on with this session of the agent instead of a new one.
        session: Option<String>,
    },
    /// Asks a new agent for its earlier sessions in `root`. Answered with `Response::Sessions`,
    /// and other requests are answered in the meantime.
    Sessions { cmd: Vec<String>, root: PathBuf },
    /// Fails while the agent is still busy with the last one.
    Prompt { chat: ChatId, text: String },
    /// Stops the agent's turn, but not the conversation.
    Cancel { chat: ChatId },
    /// Ends the agent and forgets the conversation.
    Close { chat: ChatId },
    /// Asks a new agent, which can use nothing here, for shell commands that do what `text` says.
    /// Answered with `Response::Suggestions`, and other requests are answered in the meantime.
    Suggest {
        /// The agent hears about its shell, directory and last commands. Secrets are masked.
        pane: PaneId,
        cmd: Vec<String>,
        text: String,
    },
}

/// An earlier conversation that an agent can go on with, also one from its terminal interface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct AgentSession {
    pub id: String,
    /// Empty if the agent has none.
    pub title: String,
}

/// A shell command from an agent. It must never run unseen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Suggestion {
    pub command: String,
    /// One line that tells what it does.
    pub about: String,
    pub risk: Option<Risk>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Risk {
    Deletes,
    Permissions,
    Network,
    /// Known to be dangerous, whatever the agent tells.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Chat {
    pub id: ChatId,
    pub name: String,
    pub root: PathBuf,
    pub state: ChatState,
    /// What the agent calls the conversation, once it has begun.
    pub session: Option<String>,
    /// Oldest first.
    pub entries: Vec<ChatEntry>,
    pub plan: Vec<PlanStep>,
    pub usage: Option<ChatUsage>,
}

impl Chat {
    /// Keeps the mux and its clients at the same conversation. Changes that a newer state already
    /// has do no harm, as long as all later ones follow.
    pub fn apply(&mut self, change: ChatChange) {
        match change {
            ChatChange::Opened(chat) => *self = chat,
            ChatChange::State(state) => self.state = state,
            ChatChange::Session(session) => self.session = Some(session),
            ChatChange::Entry { index, entry } => match self.entries.get_mut(index as usize) {
                Some(old) => *old = entry,
                None => self.entries.push(entry),
            },
            ChatChange::Text { index, start, more } => {
                if let Some(
                    ChatEntry::User(text)
                    | ChatEntry::Agent(text)
                    | ChatEntry::Thought(text)
                    | ChatEntry::Notice(text),
                ) = self.entries.get_mut(index as usize)
                {
                    if text.is_char_boundary(start as usize) {
                        text.truncate(start as usize);
                    }
                    text.push_str(&more);
                }
            }
            ChatChange::Plan(plan) => self.plan = plan,
            ChatChange::Usage(mut usage) => {
                // Agents may leave it out until a turn ends.
                let known = self.usage.take().and_then(|usage| usage.cost);
                usage.cost = usage.cost.or(known);
                self.usage = Some(usage);
            }
            ChatChange::Closed => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum ChatState {
    Starting,
    /// Waits for a prompt.
    Ready,
    Running,
    /// The agent is gone, for this reason.
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum ChatEntry {
    User(String),
    Agent(String),
    /// What the agent thinks on the way to its answer.
    Thought(String),
    Tool(ToolUse),
    /// From null-term, such as why a turn ended early.
    Notice(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ToolUse {
    /// The agent's own name for this use.
    pub id: String,
    pub title: String,
    pub state: ToolState,
    pub files: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum ToolState {
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct PlanStep {
    pub text: String,
    pub state: PlanState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum PlanState {
    Pending,
    Running,
    Done,
}

/// Tokens in the context of the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ChatUsage {
    pub used: u64,
    pub size: u64,
    /// Of the whole conversation, if the agent tells.
    pub cost: Option<ChatCost>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ChatCost {
    /// Millionths of the currency.
    pub micros: u64,
    /// Such as `USD`.
    pub currency: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum ChatChange {
    /// Replaces all that is known about the conversation, if it is not a new one.
    Opened(Chat),
    State(ChatState),
    Session(String),
    /// Replaces the entry at `index`, or adds it if it is the next one.
    Entry {
        index: u32,
        entry: ChatEntry,
    },
    /// Continues the text of the entry at `index` after its first `start` bytes.
    Text {
        index: u32,
        start: u32,
        more: String,
    },
    /// Replaces the whole plan.
    Plan(Vec<PlanStep>),
    Usage(ChatUsage),
    Closed,
}
