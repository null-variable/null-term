//! What agents can read by address, and be told about when it changes.

use super::Server;
use mux_protocol::{MuxError, PaneId};
use rmcp::{
    ErrorData, Peer, RoleServer,
    model::{
        ReadResourceResult, Resource, ResourceContents, ResourceTemplate,
        ResourceUpdatedNotificationParam,
    },
    service::SubscriptionContext,
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

/// How often to look for changes, which is also the most often that an agent hears of them.
const CHECK: Duration = Duration::from_millis(500);
pub const MAX_WATCHED: usize = 100;

#[derive(Clone, Copy)]
enum Target {
    Screen(PaneId),
    Block(PaneId, u64),
}

impl Target {
    fn parse(uri: &str) -> Option<Self> {
        let path = uri.strip_prefix("null-term://pane/")?;
        let (pane, rest) = path.split_once('/')?;
        let pane = pane.parse().ok()?;
        match rest.strip_prefix("blocks/") {
            Some(number) => Some(Self::Block(pane, number.parse().ok()?)),
            None => (rest == "screen").then_some(Self::Screen(pane)),
        }
    }
}

/// Differs once the resource does.
#[derive(PartialEq)]
struct State {
    version: Option<u64>,
    is_running: bool,
}

/// A resource that an agent wants to hear about.
pub struct Watched {
    pub uri: String,
    target: Target,
    seen: Option<State>,
}

impl Server {
    pub fn resources(&self) -> Vec<Resource> {
        let state = self.mux.state.lock().unwrap();
        let screen = |pane: &PaneId| {
            Resource::new(
                format!("null-term://pane/{pane}/screen"),
                format!("Screen of pane {pane}"),
            )
            .with_mime_type("text/plain")
        };
        state.panes.keys().map(screen).collect()
    }

    /// The user is asked as for the tools that read the same.
    pub async fn read(
        &self,
        uri: String,
        cancelled: &CancellationToken,
    ) -> Result<ReadResourceResult, ErrorData> {
        let target = Target::parse(&uri).ok_or_else(|| unknown(&uri))?;
        let (tool, arguments) = match target {
            Target::Screen(pane) => ("read_pane", json!({ "pane": pane })),
            Target::Block(pane, number) => (
                "get_command_blocks",
                json!({ "pane": pane, "command": number }),
            ),
        };
        let Value::Object(arguments) = arguments else {
            unreachable!("the arguments are an object")
        };
        let result = self.call_until(tool, arguments, cancelled).await;
        let result = result.map_err(|error| match error {
            MuxError::NotFound { .. } | MuxError::InvalidArgument { .. } => unknown(&uri),
            error => ErrorData::invalid_request(error.to_string(), None),
        })?;
        let contents = match target {
            Target::Screen(_) => {
                ResourceContents::text(result["text"].as_str().unwrap_or_default(), uri)
            }
            Target::Block(..) => {
                ResourceContents::text(result.to_string(), uri).with_mime_type("application/json")
            }
        };
        Ok(ReadResourceResult::new(vec![contents]))
    }

    /// Reading asks the user, but that something changed tells no more than `list_panes`.
    pub fn watch(&self, uri: &str) -> Option<Watched> {
        let target = Target::parse(uri)?;
        let (Target::Screen(pane) | Target::Block(pane, _)) = target;
        self.mux.pane(pane).ok()?;
        Some(Watched {
            uri: uri.into(),
            target,
            seen: self.state_of(target),
        })
    }

    /// `None` once it is gone, or before it is there.
    fn state_of(&self, target: Target) -> Option<State> {
        let (Target::Screen(id) | Target::Block(id, _)) = target;
        let pane = self.mux.pane(id).ok()?;
        let term = pane.term.lock();
        match target {
            Target::Screen(_) => Some(State {
                version: Some(term.version()),
                is_running: false,
            }),
            Target::Block(_, number) => {
                let command = term.commands().find(|command| command.number == number)?;
                Some(State {
                    version: command.is_running.then(|| term.version()),
                    is_running: command.is_running,
                })
            }
        }
    }

    /// Whether the agent may still hear anything.
    fn is_open(&self) -> bool {
        let has_pane = self.own().is_none_or(|own| self.mux.pane(own).is_ok());
        has_pane && !self.revoked.is_cancelled()
    }

    /// Returns the addresses of what changed since the last call.
    fn changed(&self, watched: &mut [Watched]) -> Vec<String> {
        if !self.mux.state.lock().unwrap().settings.mcp.enabled {
            return Vec::new();
        }
        let mut uris = Vec::new();
        for resource in watched {
            let state = self.state_of(resource.target);
            if resource.seen != state {
                resource.seen = state;
                uris.push(resource.uri.clone());
            }
        }
        uris
    }

    /// For agents with a protocol from before 2026-07-28, which subscribe to one at a time.
    pub async fn tell_changes(&self, peer: Peer<RoleServer>) {
        while self.is_open() {
            sleep(CHECK).await;
            let uris = self.changed(&mut self.watched.lock().unwrap());
            for uri in uris {
                let changed = ResourceUpdatedNotificationParam::new(uri);
                if peer.notify_resource_updated(changed).await.is_err() {
                    return;
                }
            }
        }
    }

    /// For later protocols, until the agent cancels it.
    pub async fn stream_changes(&self, context: &SubscriptionContext) {
        let uris = context.accepted().resource_subscriptions.iter().flatten();
        let mut watched: Vec<_> = uris.filter_map(|uri| self.watch(uri)).collect();
        while self.is_open() {
            sleep(CHECK).await;
            for uri in self.changed(&mut watched) {
                if context.sink().notify_resource_updated(uri).await.is_err() {
                    return;
                }
            }
        }
    }
}

pub fn unknown(uri: &str) -> ErrorData {
    ErrorData::resource_not_found("there is no such resource", Some(json!({ "uri": uri })))
}

pub fn templates() -> Vec<ResourceTemplate> {
    vec![
        ResourceTemplate::new("null-term://pane/{id}/screen", "Screen of a pane")
            .with_mime_type("text/plain"),
        ResourceTemplate::new("null-term://pane/{id}/blocks/{n}", "Command in a pane")
            .with_description("A command with its exit code and output, by its number.")
            .with_mime_type("application/json"),
    ]
}
