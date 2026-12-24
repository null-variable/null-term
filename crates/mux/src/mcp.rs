//! The MCP server for the agents that run in panes. `null-term mcp` only relays its messages.

mod output;

use crate::{Mux, agent_status, pane::Pane};
use ipc::Stream;
use mux_protocol::{AgentState, Event, MuxError, PaneId, TextPoint, TextRange};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
        Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    sync::Arc,
    thread,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PIPE_BYTES: usize = 64 * 1024;
const MAX_MESSAGE_CHARS: usize = 500;
/// Apart from what the program in the pane reports itself.
const STATUS_ID: &str = "mcp";

/// Returns when the bridge disconnects.
pub fn serve(mux: Arc<Mux>, pane: PaneId, stream: Arc<Stream>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build();
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(error) => return eprintln!("could not serve MCP: {error}"),
    };
    let (server, bridge) = tokio::io::duplex(PIPE_BYTES);
    let (mut from_server, mut to_server) = tokio::io::split(bridge);
    // The stream only blocks, so each direction has a thread.
    let (handle, reader) = (runtime.handle().clone(), stream.clone());
    thread::spawn(move || {
        let mut buffer = vec![0; PIPE_BYTES];
        while let Ok(read @ 1..) = (&*reader).read(&mut buffer) {
            if handle
                .block_on(to_server.write_all(&buffer[..read]))
                .is_err()
            {
                return;
            }
        }
        let _ = handle.block_on(to_server.shutdown());
    });
    let handle = runtime.handle().clone();
    thread::spawn(move || {
        let mut buffer = vec![0; PIPE_BYTES];
        while let Ok(read @ 1..) = handle.block_on(from_server.read(&mut buffer)) {
            if (&*stream).write_all(&buffer[..read]).is_err() {
                return;
            }
        }
    });
    runtime.block_on(async {
        if let Ok(running) = (Server { mux, pane }).serve(server).await {
            let _ = running.waiting().await;
        }
    });
}

struct Server {
    mux: Arc<Mux>,
    /// Where the agent runs, as its token proved.
    pane: PaneId,
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("null-term", env!("CARGO_PKG_VERSION")))
            .with_instructions(format!(
                "Tools for the terminal that you run in. Your own pane is {}.",
                self.pane
            ))
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(tools()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = request.arguments.unwrap_or_default();
        let result = match self.call(&request.name, arguments) {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
        };
        Ok(result.into())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoArguments {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadPane {
    pane: Option<PaneId>,
    start_line: Option<u32>,
    line_count: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetStatus {
    state: ReportedState,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReportedState {
    Idle,
    Running,
    WaitingInput,
    WaitingApproval,
    Done,
    Error,
    Clear,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Notify {
    #[serde(default)]
    title: String,
    body: String,
}

impl Server {
    fn call(&self, tool: &str, arguments: JsonObject) -> Result<Value, MuxError> {
        // The token is worth nothing once its pane has closed.
        let own = self.mux.pane(self.pane)?;
        match tool {
            "list_panes" => {
                let NoArguments {} = parse(arguments)?;
                Ok(self.list_panes())
            }
            "read_pane" => self.read_pane(parse(arguments)?),
            "set_status" => {
                self.set_status(&own, parse(arguments)?);
                Ok(json!({}))
            }
            "notify" => {
                let Notify { title, body } = parse(arguments)?;
                self.mux.broadcast(Event::Notify {
                    pane: self.pane,
                    title: line(&title),
                    body: line(&body),
                });
                Ok(json!({}))
            }
            _ => Err(MuxError::InvalidArgument {
                field: "tool".into(),
                reason: format!("\"{tool}\" does not exist"),
            }),
        }
    }

    fn list_panes(&self) -> Value {
        let (tabs, panes) = {
            let state = self.mux.state.lock().unwrap();
            let panes: Vec<_> = state.panes.values().cloned().collect();
            (state.tabs.clone(), panes)
        };
        let panes: Vec<_> = panes
            .iter()
            .map(|pane| {
                let tab = tabs
                    .iter()
                    .find(|tab| tab.layout.panes().contains(&pane.id));
                let agent = agent_status(&pane.records.lock().unwrap()).map(|status| {
                    json!({
                        "state": state_name(status.state),
                        "app": status.app,
                        "message": output::mask(&status.message),
                    })
                });
                json!({
                    "pane": pane.id,
                    "own": pane.id == self.pane,
                    "tab": tab.map(|tab| tab.id),
                    "window": tab.map(|tab| tab.window),
                    "title": output::mask(&pane.title.lock().unwrap()),
                    "process": *pane.process.lock().unwrap(),
                    "cwd": *pane.cwd.lock().unwrap(),
                    "host": pane.host,
                    "agent": agent,
                })
            })
            .collect();
        json!({ "panes": panes })
    }

    fn read_pane(&self, arguments: ReadPane) -> Result<Value, MuxError> {
        let id = arguments.pane.unwrap_or(self.pane);
        if id != self.pane {
            return Err(MuxError::Denied {
                reason: "only your own pane can be read".into(),
            });
        }
        let pane = self.mux.pane(id)?;
        if pane.reads_secret() {
            return Err(MuxError::Denied {
                reason: "a password is being typed in the pane".into(),
            });
        }
        let mut term = pane.term.lock();
        let total = term.line_count() as u32;
        let screen = u32::from(term.size().rows);
        let count = arguments.line_count.unwrap_or(screen);
        if count == 0 {
            return Err(MuxError::InvalidArgument {
                field: "line_count".into(),
                reason: "must be at least 1".into(),
            });
        }
        let start = arguments
            .start_line
            .unwrap_or_else(|| total.saturating_sub(count));
        let end = start.saturating_add(count - 1);
        let text = term.text(TextRange {
            start: TextPoint {
                line: start,
                col: 0,
            },
            end: TextPoint {
                line: end,
                col: u16::MAX,
            },
            block: false,
        });
        drop(term);
        Ok(json!({
            "pane": id,
            "start_line": start,
            "total_lines": total,
            "text": output::shorten(&output::mask(text.trim_end())),
        }))
    }

    fn set_status(&self, own: &Pane, SetStatus { state, message }: SetStatus) {
        use agent::{Blocked, State};
        let state = match state {
            ReportedState::Idle => Some(State::Idle),
            ReportedState::Running => Some(State::Working),
            ReportedState::WaitingInput => Some(State::Blocked(Some(Blocked::Question))),
            ReportedState::WaitingApproval => Some(State::Blocked(Some(Blocked::Permission))),
            ReportedState::Done => Some(State::Done),
            ReportedState::Error => Some(State::Error),
            ReportedState::Clear => None,
        };
        let report = agent::Report {
            id: STATUS_ID.into(),
            status: state.map(|state| agent::Status {
                state,
                app: None,
                message: line(&message),
            }),
        };
        self.mux
            .update_records(own, |records| records.apply(report));
    }
}

fn parse<T: DeserializeOwned>(arguments: JsonObject) -> Result<T, MuxError> {
    serde_json::from_value(Value::Object(arguments)).map_err(|error| MuxError::InvalidArgument {
        field: "arguments".into(),
        reason: error.to_string(),
    })
}

/// One line to show outside of the terminal.
fn line(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let shown = agent::visible(&text);
    shown.chars().take(MAX_MESSAGE_CHARS).collect()
}

fn state_name(state: AgentState) -> &'static str {
    match state {
        AgentState::Idle => "idle",
        AgentState::Running => "running",
        AgentState::WaitingInput => "waiting_input",
        AgentState::WaitingApproval => "waiting_approval",
        AgentState::Done => "done",
        AgentState::Error => "error",
    }
}

fn tools() -> Vec<Tool> {
    let tool = |name: &'static str, description: &'static str, properties, required: &[&str]| {
        let schema = json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        });
        let Value::Object(schema) = schema else {
            unreachable!("the schema is an object")
        };
        Tool::new(name, description, schema)
    };
    let reads = || ToolAnnotations::new().read_only(true).open_world(false);
    let reports = || {
        ToolAnnotations::new()
            .read_only(false)
            .destructive(false)
            .open_world(false)
    };
    vec![
        tool(
            "list_panes",
            "Lists the open terminal panes with their tab, window, directory, program and agent state.",
            json!({}),
            &[],
        )
        .with_annotations(reads()),
        tool(
            "read_pane",
            "Reads text from your own pane, by default its screen. Secrets are masked, and the \
             middle of long text is left out: read fewer lines at a time to get all of it.",
            json!({
                "pane": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Your own pane by default.",
                },
                "start_line": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Counted from the oldest line kept. By default, the last lines are read.",
                },
                "line_count": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "The height of the screen by default.",
                },
            }),
            &[],
        )
        .with_annotations(reads()),
        tool(
            "set_status",
            "Shows the user what you are doing, next to your pane.",
            json!({
                "state": {
                    "type": "string",
                    "enum": [
                        "idle", "running", "waiting_input", "waiting_approval", "done", "error",
                        "clear",
                    ],
                    "description": "\"clear\" takes back what you set before.",
                },
                "message": { "type": "string", "description": "One short line." },
            }),
            &["state"],
        )
        .with_annotations(reports()),
        tool(
            "notify",
            "Asks for the user's attention with a notification.",
            json!({
                "title": { "type": "string" },
                "body": { "type": "string", "description": "One short line." },
            }),
            &["body"],
        )
        .with_annotations(reports()),
    ]
}
