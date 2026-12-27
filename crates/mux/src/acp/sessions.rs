//! The earlier conversations that an agent can go on with.

use super::{agent_of, invalid, line};
use crate::{Mux, io_error, mcp::shorten};
use agent_client_protocol::{
    AcpAgent, Agent, Client, Error,
    schema::ProtocolVersion,
    v1::{
        ConnectionTo,
        schema::{Implementation, InitializeRequest, ListSessionsRequest},
    },
};
use mux_protocol::{AcpRequest, AgentSession, MuxError, Response};
use std::{path::PathBuf, time::Duration};
use tokio::time::timeout;

const PATIENCE: Duration = Duration::from_secs(30);
const MAX_SESSIONS: usize = 20;
const MAX_ID_BYTES: usize = 1024;

impl Mux {
    /// Runs an agent for one question, apart from all conversations.
    pub async fn ask_agent(&self, request: AcpRequest) -> Result<Response, MuxError> {
        match request {
            AcpRequest::Suggest { pane, cmd, text } => self.suggest(pane, cmd, text).await,
            AcpRequest::Sessions { cmd, root } => {
                if !root.is_absolute() || !root.is_dir() {
                    return Err(invalid("root", "must be the full path of a directory"));
                }
                let found = timeout(PATIENCE, sessions(agent_of(&cmd)?, root)).await;
                let found = found.map_err(|_| MuxError::Timeout)?;
                let found = found.map_err(|error| io_error(shorten(&error.to_string())))?;
                Ok(Response::Sessions(found))
            }
            _ => Err(invalid("request", "is not a question")),
        }
    }
}

async fn sessions(agent: AcpAgent, root: PathBuf) -> Result<Vec<AgentSession>, Error> {
    Client
        .v1()
        .connect_with(agent, async move |cx: ConnectionTo<Agent>| {
            let hello = InitializeRequest::new(ProtocolVersion::V1)
                .client_info(Implementation::new("null-term", env!("CARGO_PKG_VERSION")));
            let can = cx
                .send_request(hello)
                .block_task()
                .await?
                .agent_capabilities;
            if !can.load_session || can.session_capabilities.list.is_none() {
                return Ok(Vec::new());
            }
            let list = ListSessionsRequest::new().cwd(root.clone());
            let found = cx.send_request(list).block_task().await?.sessions;
            // Not every agent looks at the directory that it is asked about.
            let found = found.into_iter().filter(|session| session.cwd == root);
            let found = found.map(|session| AgentSession {
                id: session.session_id.to_string(),
                title: line(session.title.as_deref().unwrap_or_default()),
            });
            let found = found.filter(|session| session.id.len() <= MAX_ID_BYTES);
            Ok(found.take(MAX_SESSIONS).collect())
        })
        .await
}
