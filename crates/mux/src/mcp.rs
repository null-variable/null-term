//! The MCP server for the agents that run in panes. `null-term mcp` only relays its messages.

mod control;
mod output;
mod resources;
mod run;
mod watch;
mod worktree;

pub use control::check_open;
pub use output::{mask, secrets, shorten};
pub use run::{RISKY, check_command, check_cwd};

use crate::{
    Mux, NewPane, agent_status,
    audit::Record,
    pane::Pane,
    permission::{Wanted, source_name},
};
use ipc::Stream;
use mux_protocol::{
    AgentState, Decision, Event, GridSize, McpPolicies, MuxError, PaneId, Policy, QUICK_WINDOW,
    Subject, TextPoint, TextRange, WindowId,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        JsonObject, ListResourceTemplatesResult, ListResourcesResult, ListToolsResult,
        PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse,
        ServerCapabilities, ServerConfig, SubscribeRequestParams, SubscriptionFilter, Tool,
        ToolAnnotations, UnsubscribeRequestParams,
    },
    service::{RequestContext, SubscriptionContext},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    io::{Read, Write},
    sync::{Arc, Mutex},
    thread,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

const PIPE_BYTES: usize = 64 * 1024;
const MAX_MESSAGE_CHARS: usize = 500;
/// Apart from what the program in the pane reports itself.
const STATUS_ID: &str = "mcp";

/// Returns when the bridge disconnects.
pub fn serve(mux: Arc<Mux>, subject: Subject, revoked: CancellationToken, stream: Arc<Stream>) {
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
    let hung_up = CancellationToken::new();
    let guard = hung_up.clone().drop_guard();
    thread::spawn(move || {
        let _guard = guard;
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
        let allowed = Mutex::default();
        let service = Arc::new(Server {
            mux,
            subject,
            revoked,
            allowed,
            opened: Mutex::default(),
            hung_up,
            watched: Mutex::default(),
        });
        if let Ok(running) = service.clone().serve(server).await {
            let peer = running.peer().clone();
            // Ends with the runtime.
            tokio::spawn(async move { service.tell_changes(peer).await });
            let _ = running.waiting().await;
        }
    });
}

struct Server {
    mux: Arc<Mux>,
    /// Whose token the bridge has.
    subject: Subject,
    /// Cancelled once the user takes the token back.
    revoked: CancellationToken,
    /// Tools and the panes that the user allowed them on until the bridge disconnects.
    allowed: Mutex<HashSet<(&'static str, Option<PaneId>)>>,
    /// The panes that the agent opened since the bridge connected.
    opened: Mutex<HashSet<PaneId>>,
    /// Cancelled once the bridge is gone. The library lets calls go on for some seconds more.
    hung_up: CancellationToken,
    /// See `tell_changes`.
    watched: Mutex<Vec<resources::Watched>>,
}

pub fn disabled() -> MuxError {
    MuxError::Denied {
        reason: "MCP is turned off in the settings of null-term".into(),
    }
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_resources_subscribe()
                .build(),
        )
        .with_server_info(Implementation::new("null-term", env!("CARGO_PKG_VERSION")))
        .with_instructions(match &self.subject {
            Subject::Pane(pane) => {
                format!("Tools for the terminal that you run in. Your own pane is {pane}.")
            }
            Subject::Client(_) | Subject::Chat(_) => {
                "Tools for the terminal null-term. You run outside of it and \
                                       have no pane of your own, so always name one."
                    .into()
            }
        })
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
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let arguments = request.arguments.unwrap_or_default();
        let result = self.call_until(&request.name, arguments, &context.ct).await;
        let result = match result {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
        };
        Ok(result.into())
    }

    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(self.resources()))
    }

    async fn list_resource_templates(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        let templates = resources::templates();
        Ok(ListResourceTemplatesResult::with_all_items(templates))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        Ok(self.read(request.uri, &context.ct).await?.into())
    }

    fn accepted_subscription_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        let uris = requested.resource_subscriptions.iter().flatten();
        let uris = uris.filter(|uri| self.watch(uri).is_some());
        let uris = uris.take(resources::MAX_WATCHED).cloned();
        let filter = SubscriptionFilter::builder();
        Some(filter.resource_subscriptions(uris).build())
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), ErrorData> {
        let changes = self.stream_changes(&context);
        let ct = &context.request_context().ct;
        ct.run_until_cancelled(changes).await;
        Ok(())
    }

    async fn subscribe(
        &self,
        request: SubscribeRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let resource = self.watch(&request.uri);
        let resource = resource.ok_or_else(|| resources::unknown(&request.uri))?;
        let mut watched = self.watched.lock().unwrap();
        watched.retain(|other| other.uri != request.uri);
        if watched.len() >= resources::MAX_WATCHED {
            return Err(ErrorData::invalid_request("too many subscriptions", None));
        }
        watched.push(resource);
        Ok(())
    }

    async fn unsubscribe(
        &self,
        request: UnsubscribeRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        let mut watched = self.watched.lock().unwrap();
        watched.retain(|other| other.uri != request.uri);
        Ok(())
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
    /// Also ends once the user takes the token back.
    async fn call_until(
        &self,
        tool: &str,
        arguments: JsonObject,
        cancelled: &CancellationToken,
    ) -> Result<Value, MuxError> {
        let call = self.call(tool, arguments);
        let call = self.revoked.run_until_cancelled(call);
        let denied = |reason: &str| {
            Err(MuxError::Denied {
                reason: reason.into(),
            })
        };
        match cancelled.run_until_cancelled(call).await {
            Some(Some(result)) => result,
            Some(None) => denied("the user no longer allows you to use null-term"),
            None => denied("the call was cancelled"),
        }
    }

    async fn call(&self, tool: &str, arguments: JsonObject) -> Result<Value, MuxError> {
        // The token is worth nothing once its pane has closed.
        let own = self.own().map(|pane| self.mux.pane(pane)).transpose()?;
        if !self.mux.state.lock().unwrap().settings.mcp.enabled {
            return Err(disabled());
        }
        match tool {
            "list_panes" => {
                let NoArguments {} = parse(arguments)?;
                self.record_unasked("list_panes", self.own());
                Ok(self.list_panes())
            }
            "read_pane" => self.read_pane(parse(arguments)?).await,
            "get_command_blocks" => self.get_command_blocks(parse(arguments)?).await,
            "wait_for" => self.wait_for(parse(arguments)?).await,
            "run_command" => self.run_command(parse(arguments)?).await,
            "create_pane" => self.create_pane(parse(arguments)?).await,
            "create_worktree" => self.create_worktree(parse(arguments)?).await,
            "send_input" => self.send_input(parse(arguments)?).await,
            "close_pane" => self.close_pane(parse(arguments)?).await,
            "set_status" => {
                let own = own.ok_or_else(no_own_pane)?;
                self.set_status(&own, parse(arguments)?);
                self.record_unasked("set_status", own.id);
                Ok(json!({}))
            }
            "notify" => {
                let Notify { title, body } = parse(arguments)?;
                let own = own.ok_or_else(no_own_pane)?;
                self.record_unasked("notify", own.id);
                self.mux.broadcast(Event::Notify {
                    pane: own.id,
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
                let agent = agent_status(&pane.activity.lock().unwrap()).map(|status| {
                    json!({
                        "state": state_name(status.state),
                        "app": status.app,
                        "message": output::mask(&status.message),
                    })
                });
                json!({
                    "pane": pane.id,
                    "own": Some(pane.id) == self.own(),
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

    fn own(&self) -> Option<PaneId> {
        match self.subject {
            Subject::Pane(pane) => Some(pane),
            Subject::Client(_) | Subject::Chat(_) => None,
        }
    }

    /// The pane that a call is about, which is the agent's own if it names none.
    fn target(&self, pane: Option<PaneId>) -> Result<PaneId, MuxError> {
        pane.or(self.own()).ok_or_else(no_own_pane)
    }

    /// The window that shows the agent, or any for one outside of null-term.
    fn window(&self) -> Option<WindowId> {
        let state = self.mux.state.lock().unwrap();
        let mut tabs = state.tabs.iter();
        let tab = tabs.find(|tab| match self.own() {
            Some(own) => tab.layout.panes().contains(&own),
            None => tab.window != QUICK_WINDOW,
        });
        tab.map(|tab| tab.window)
    }

    /// For a new pane, until a window shows it.
    fn size(&self) -> Result<GridSize, MuxError> {
        match self.own() {
            Some(own) => Ok(self.mux.pane(own)?.term.lock().size()),
            None => Ok(GridSize {
                cols: 80,
                rows: 24,
                cell_px: (8, 16),
            }),
        }
    }

    fn open(&self, new: NewPane) -> Result<PaneId, MuxError> {
        let id = self.mux.open_pane(new)?;
        self.opened.lock().unwrap().insert(id);
        Ok(id)
    }

    fn record(&self, tool: &'static str, pane: Option<PaneId>, detail: &str) -> Record<'_> {
        let (from, detail) = (self.subject.clone(), output::mask(detail));
        self.mux.audit.record(tool, from, pane, detail)
    }

    /// For what agents may always do.
    fn record_unasked(&self, tool: &'static str, pane: impl Into<Option<PaneId>>) {
        self.record(tool, pane.into(), "").end("allow", "default");
    }

    /// Asks the user, unless the settings or an earlier answer decide. If it `is_risky`, only the
    /// settings can decide, and only against it. `choose` picks the policy that applies.
    async fn permit(
        &self,
        tool: &'static str,
        choose: impl FnOnce(McpPolicies) -> Policy,
        pane: impl Into<Option<PaneId>>,
        detail: String,
        is_risky: bool,
    ) -> Result<(), MuxError> {
        let pane = pane.into();
        let record = self.record(tool, pane, &detail);
        let policy = choose(self.mux.state.lock().unwrap().settings.mcp.policies);
        let is_allowed = self.allowed.lock().unwrap().contains(&(tool, pane));
        match policy {
            Policy::Deny => {
                record.end("deny", "settings");
                return Err(MuxError::Denied {
                    reason: "the settings of null-term do not allow it".into(),
                });
            }
            Policy::Allow if !is_risky => {
                record.end("allow", "settings");
                return Ok(());
            }
            Policy::Ask if is_allowed && !is_risky => {
                record.end("allow", "session");
                return Ok(());
            }
            Policy::Allow | Policy::Ask => {}
        }
        let wanted = Wanted {
            pane,
            from: self.subject.clone(),
            tool,
            detail,
            can_remember: !is_risky,
        };
        let answer = self.hung_up.run_until_cancelled(self.mux.ask(wanted)).await;
        let answer = answer.unwrap_or_else(|| {
            Err(MuxError::Denied {
                reason: "the bridge disconnected".into(),
            })
        });
        match &answer {
            Ok((Decision::Deny, source)) => record.end("deny", source_name(*source)),
            Ok((Decision::AllowOnce, source)) => record.end("allow_once", source_name(*source)),
            Ok((Decision::AllowSession, source)) => {
                record.end("allow_session", source_name(*source));
            }
            Err(MuxError::Timeout) => record.end("deny", "timeout"),
            Err(MuxError::Busy { .. }) => record.end("deny", "too_many_requests"),
            Err(_) => drop(record),
        }
        match answer?.0 {
            Decision::Deny => Err(MuxError::Denied {
                reason: "the user did not allow it".into(),
            }),
            Decision::AllowOnce => Ok(()),
            Decision::AllowSession => {
                self.allowed.lock().unwrap().insert((tool, pane));
                Ok(())
            }
        }
    }

    async fn read_pane(&self, arguments: ReadPane) -> Result<Value, MuxError> {
        if arguments.line_count == Some(0) {
            return Err(MuxError::InvalidArgument {
                field: "line_count".into(),
                reason: "must be at least 1".into(),
            });
        }
        let id = self.target(arguments.pane)?;
        let pane = self.mux.pane(id)?;
        if Some(id) != self.own() {
            let detail = match (arguments.start_line, arguments.line_count) {
                (None, None) => "Read the screen".into(),
                (None, Some(count)) => format!("Read the last {count} lines"),
                (Some(start), None) => format!("Read a screen of lines from line {start}"),
                (Some(start), Some(count)) => format!("Read {count} lines from line {start}"),
            };
            let is_remote = pane.is_remote();
            let choose = |of: McpPolicies| of.read.max(only_if(is_remote, of.remote));
            self.permit("read_pane", choose, id, detail, false).await?;
        } else {
            self.record_unasked("read_pane", id);
        }
        if pane.reads_secret() {
            return Err(MuxError::Denied {
                reason: "a password is being typed in the pane".into(),
            });
        }
        let mut term = pane.term.lock();
        let total = term.line_count() as u32;
        let screen = u32::from(term.size().rows);
        let count = arguments.line_count.unwrap_or(screen);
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

/// A policy that also applies in some cases, to combine with `max`.
fn only_if(applies: bool, policy: Policy) -> Policy {
    if applies { policy } else { Policy::Allow }
}

fn no_own_pane() -> MuxError {
    MuxError::InvalidArgument {
        field: "pane".into(),
        reason: "is needed, as you run outside of null-term and have none of your own".into(),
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
            "Reads text from a pane, by default the screen of your own. The user may have to allow \
             reading other panes, which can take minutes. Secrets are masked, and the \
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
            "get_command_blocks",
            "Lists the last commands of the shell in a pane, or reads the output of one of them. \
             Only knows commands of shells with shell integration. The user may have to allow \
             it for other panes, which can take minutes. Secrets are masked, and the middle of \
             long output is left out.",
            json!({
                "pane": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Your own pane by default.",
                },
                "command": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "The number of a command from the list, to read its output.",
                },
            }),
            &[],
        )
        .with_annotations(reads()),
        tool(
            "wait_for",
            "Waits until something happens in a pane. Give one of \"output\", \"command_after\" \
             and \"agent_states\", or none to wait for the end of a command that \"run_command\" \
             started. \"reason\" tells why the call returned: \"output\", \"command\", \
             \"agent_state\", \"process_exit\", \"needs_input\" when only the user can go on by \
             typing a password, or \"timeout\". The user may have to allow watching the output \
             of other panes, which can take minutes. To collect the work of several agents, give \
             their \"panes\": the call returns for the first one, so call again with the rest.",
            json!({
                "pane": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Your own pane by default.",
                },
                "panes": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": watch::MAX_LISTED,
                    "items": { "type": "integer", "minimum": 1 },
                    "description": "Waits for any of these instead of \"pane\". Only with \
                                    \"agent_states\" or to wait for the end of commands.",
                },
                "output": {
                    "type": "string",
                    "description": "A regular expression to find in what the screen shows now \
                                    or later.",
                },
                "command_after": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Waits for the end of the first command with a higher number \
                                    than this, such as \"last_command\" from \"send_input\". \
                                    Needs shell integration.",
                },
                "agent_states": {
                    "type": "array",
                    "minItems": 1,
                    "items": { "type": "string", "enum": watch::STATES },
                    "description": "Waits until the agent in the pane is in one of them.",
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": run::MAX_TIMEOUT_MS,
                    "default": run::DEFAULT_TIMEOUT_MS,
                },
            }),
            &[],
        )
        .with_annotations(reads()),
        tool(
            "run_command",
            "Runs a command line with the user's shell and waits for it to end, in a new tab or, \
             with \"pane\", in a shell that waits at its prompt. The \
             user may have to allow it, which can take minutes. \"completion\" tells why the call \
             returned: with \"process_exit\", \"osc133\" and \"marker\" the command ended, and \"exit_code\" is \
             null if the shell did not tell it. \
             \"idle\" is only an estimate, for hosts and programs that do not tell when a command \
             ends: there was no output for \"idle_ms\", the exit code is unknown, and the command \
             may still run or ask something; \"prompt\" is the last line. With \
             \"timeout\" it still runs, and with \"needs_input\" it waits for a password that only \
             the user can type; go on with \"wait_for\" and \"read_pane\". The tab stays open. \
             Secrets in the output are masked, and the middle of long output is left out.",
            json!({
                "command": {
                    "type": "string",
                    "maxLength": run::MAX_COMMAND_CHARS,
                },
                "pane": {
                    "type": "integer",
                    "description": "An open pane to run a single line in, instead of a new \
                                    tab. Something has to wait there at an empty prompt.",
                },
                "cwd": {
                    "type": "string",
                    "description": "An absolute path. By default the directory of the shell in \
                                    your pane, if it is known.",
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": run::MAX_TIMEOUT_MS,
                    "default": run::DEFAULT_TIMEOUT_MS,
                    "description": "How long to wait for the end once the command runs.",
                },
                "idle_ms": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": run::MAX_IDLE_MS,
                    "default": run::DEFAULT_IDLE_MS,
                    "description": "How long without output counts as the end, where nothing \
                                    else tells it.",
                },
            }),
            &["command"],
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .open_world(true),
        ),
        tool(
            "create_pane",
            "Opens a pane with the user's shell. The user may have to allow it, which can take \
             minutes. To run a single command, \"run_command\" is better: it tells the exit code.",
            json!({
                "place": {
                    "type": "string",
                    "enum": ["tab", "right", "down"],
                    "default": "tab",
                    "description": "A new tab, or a split next to or below your own pane.",
                },
                "cwd": {
                    "type": "string",
                    "description": "An absolute path. By default the directory of the shell in \
                                    your pane or, if it is not known, the home directory.",
                },
            }),
            &[],
        )
        .with_annotations(reports()),
        tool(
            "create_worktree",
            "Creates a git branch with a worktree of its own, next to the repository, and opens a \
             tab there. Use it to let another agent work in parallel. The user may have to allow \
             it, which can take minutes. Does not wait for the command: use \"wait_for\".",
            json!({
                "branch": {
                    "type": "string",
                    "description": "The name of the new branch. It starts from the commit that is \
                                    checked out in \"cwd\".",
                },
                "command": {
                    "type": "string",
                    "maxLength": run::MAX_COMMAND_CHARS,
                    "description": "What to run there, such as an agent with its task. By default \
                                    the user's shell.",
                },
                "cwd": {
                    "type": "string",
                    "description": "An absolute path in the repository. By default the directory \
                                    of the shell in your pane, if it is known.",
                },
            }),
            &["branch"],
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .open_world(true),
        ),
        tool(
            "send_input",
            "Types text into a pane and then presses keys. The user may have to allow it, which \
             can take minutes. Text alone does not press Enter at its end. Fails while the pane \
             waits for a password, which only the user can type.",
            json!({
                "pane": { "type": "integer", "minimum": 1 },
                "text": {
                    "type": "string",
                    "maxLength": run::MAX_COMMAND_CHARS,
                    "description": "Line breaks act like Enter in programs that do not tell \
                                    pasted text apart.",
                },
                "keys": {
                    "type": "array",
                    "maxItems": control::MAX_KEYS,
                    "items": {
                        "type": "string",
                        "pattern": "^(enter|tab|shift-tab|escape|backspace|up|down|left|right|ctrl-[a-z])$",
                    },
                    "description": "Pressed in this order after the text, such as \"enter\" or \
                                    \"ctrl-c\".",
                },
            }),
            &["pane"],
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .open_world(true),
        ),
        tool(
            "close_pane",
            "Closes a pane that you opened and ends what runs in it. The user may have to allow \
             it, which can take minutes.",
            json!({ "pane": { "type": "integer", "minimum": 1 } }),
            &["pane"],
        )
        .with_annotations(
            ToolAnnotations::new()
                .read_only(false)
                .destructive(true)
                .open_world(false),
        ),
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
