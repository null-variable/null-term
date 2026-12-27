//! Conversations with agents over the Agent Client Protocol.

mod sessions;
mod suggest;
mod terminal;

use self::terminal::Terminals;
use crate::{
    Mux, State, io_error,
    mcp::{RISKY, mask, shorten},
    permission::{Wanted, source_name},
};
use agent_client_protocol::{
    AcpAgent, AcpAgentConfig, Agent, Client, Error,
    schema::ProtocolVersion,
    v1::{
        ConnectionTo,
        schema::{
            CancelNotification, ClientCapabilities, ContentBlock, ContentChunk,
            CreateTerminalRequest, CreateTerminalResponse, FileSystemCapabilities, Implementation,
            InitializeRequest, KillTerminalRequest, KillTerminalResponse, LoadSessionRequest,
            NewSessionRequest, PermissionOptionKind, PlanEntryStatus, PromptRequest,
            ReadTextFileRequest, ReadTextFileResponse, ReleaseTerminalRequest,
            ReleaseTerminalResponse, RequestPermissionOutcome, RequestPermissionRequest,
            RequestPermissionResponse, SelectedPermissionOutcome, SessionId, SessionNotification,
            SessionUpdate, StopReason, TerminalOutputRequest, TextContent, ToolCallLocation,
            ToolCallStatus, WaitForTerminalExitRequest, WaitForTerminalExitResponse,
            WriteTextFileRequest, WriteTextFileResponse,
        },
    },
};
use mux_protocol::{
    AcpRequest, Chat, ChatChange, ChatCost, ChatEntry, ChatId, ChatState, ChatUsage, Decision,
    Event, MuxError, PlanState, PlanStep, Response, Subject, ToolState, ToolUse,
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::Arc,
    thread::{self, JoinHandle},
};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio_util::sync::CancellationToken;

// Together these keep the state of all conversations below the size limit of a message.
const MAX_CHATS: usize = 8;
const MAX_CHAT_BYTES: usize = 1024 * 1024;
const MAX_ENTRY_BYTES: usize = 128 * 1024;
const MAX_STEPS: usize = 100;
const MAX_FILES: usize = 20;
const MAX_LINE_CHARS: usize = 500;

const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Default)]
pub struct Chats(BTreeMap<ChatId, Open>);

struct Open {
    chat: Chat,
    /// The one that the last text belongs to, if the agent tells.
    message: Option<String>,
    orders: UnboundedSender<Order>,
    /// Cancelled to end the agent.
    closed: CancellationToken,
    thread: JoinHandle<()>,
}

enum Order {
    Prompt(String),
    Cancel,
}

impl Chats {
    pub fn all(&self) -> Vec<Chat> {
        self.0.values().map(|open| open.chat.clone()).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Returns once no agent runs any more. They need the state lock for that.
    pub fn end(self) {
        for open in self.0.values() {
            open.closed.cancel();
        }
        for open in self.0.into_values() {
            let _ = open.thread.join();
        }
    }
}

impl State {
    fn change_chat(&mut self, id: ChatId, change: ChatChange) {
        let Some(open) = self.chats.0.get_mut(&id) else {
            return;
        };
        open.chat.apply(change.clone());
        self.broadcast(Event::ChatChanged { chat: id, change });
        self.trim_chat(id);
    }

    /// Forgets the older half of a conversation that got too long.
    fn trim_chat(&mut self, id: ChatId) {
        let Some(open) = self.chats.0.get_mut(&id) else {
            return;
        };
        let entries = &mut open.chat.entries;
        if entries.len() < 2 || entries.iter().map(entry_bytes).sum::<usize>() <= MAX_CHAT_BYTES {
            return;
        }
        entries.drain(..entries.len() / 2);
        let change = ChatChange::Opened(open.chat.clone());
        self.broadcast(Event::ChatChanged { chat: id, change });
    }

    fn add_entry(&mut self, id: ChatId, entry: ChatEntry) {
        let Some(open) = self.chats.0.get_mut(&id) else {
            return;
        };
        open.message = None;
        let index = open.chat.entries.len() as u32;
        self.change_chat(id, ChatChange::Entry { index, entry });
    }

    fn add_text(&mut self, id: ChatId, chunk: ContentChunk, new: fn(String) -> ChatEntry) {
        let Some(open) = self.chats.0.get_mut(&id) else {
            return;
        };
        let text = match chunk.content {
            ContentBlock::Text(text) => shorten(&text.text),
            ContentBlock::ResourceLink(link) => line(&link.uri),
            _ => "[cannot be shown here]".into(),
        };
        let message = chunk.message_id.map(|id| id.to_string());
        let continues = open.message == message
            && open.chat.entries.last().is_some_and(|last| {
                std::mem::discriminant(last) == std::mem::discriminant(&new(String::new()))
                    && entry_bytes(last) + text.len() <= MAX_ENTRY_BYTES
            });
        if let (true, Some(last)) = (continues, open.chat.entries.last()) {
            let change = ChatChange::Text {
                index: open.chat.entries.len() as u32 - 1,
                start: entry_bytes(last) as u32,
                more: text,
            };
            self.change_chat(id, change);
            return;
        }
        self.add_entry(id, new(text));
        if let Some(open) = self.chats.0.get_mut(&id) {
            open.message = message;
        }
    }

    /// Changes what is known about the use of a tool, or adds it.
    fn update_tool(&mut self, id: ChatId, tool: String, change: impl FnOnce(&mut ToolUse)) {
        let Some(open) = self.chats.0.get(&id) else {
            return;
        };
        let known = open.chat.entries.iter().enumerate().rev();
        let known = known.filter_map(|(index, entry)| match entry {
            ChatEntry::Tool(known) if known.id == tool => Some((index as u32, known.clone())),
            _ => None,
        });
        let found = known.into_iter().next();
        let (index, mut known) = match found {
            Some((index, known)) => (Some(index), known),
            None => {
                let new = ToolUse {
                    id: tool,
                    title: String::new(),
                    state: ToolState::Pending,
                    files: Vec::new(),
                };
                (None, new)
            }
        };
        change(&mut known);
        let entry = ChatEntry::Tool(known);
        match index {
            Some(index) => self.change_chat(id, ChatChange::Entry { index, entry }),
            None => self.add_entry(id, entry),
        }
    }

    fn update_chat(&mut self, id: ChatId, update: SessionUpdate) {
        match update {
            // Later on, the prompts are known already.
            SessionUpdate::UserMessageChunk(chunk) if self.is_starting(id) => {
                self.add_text(id, chunk, ChatEntry::User);
            }
            SessionUpdate::AgentMessageChunk(chunk) => self.add_text(id, chunk, ChatEntry::Agent),
            SessionUpdate::AgentThoughtChunk(chunk) => self.add_text(id, chunk, ChatEntry::Thought),
            SessionUpdate::ToolCall(call) => {
                self.update_tool(id, call.tool_call_id.to_string(), |tool| {
                    tool.title = line(&call.title);
                    tool.state = tool_state(call.status);
                    tool.files = files(call.locations);
                });
            }
            SessionUpdate::ToolCallUpdate(update) => {
                let fields = update.fields;
                self.update_tool(id, update.tool_call_id.to_string(), |tool| {
                    if let Some(title) = fields.title {
                        tool.title = line(&title);
                    }
                    if let Some(status) = fields.status {
                        tool.state = tool_state(status);
                    }
                    if let Some(locations) = fields.locations {
                        tool.files = files(locations);
                    }
                });
            }
            SessionUpdate::Plan(plan) => {
                let steps = plan.entries.into_iter().take(MAX_STEPS);
                let steps = steps.map(|step| PlanStep {
                    text: line(&step.content),
                    state: match step.status {
                        PlanEntryStatus::InProgress => PlanState::Running,
                        PlanEntryStatus::Completed => PlanState::Done,
                        _ => PlanState::Pending,
                    },
                });
                self.change_chat(id, ChatChange::Plan(steps.collect()));
            }
            SessionUpdate::UsageUpdate(usage) => {
                let (used, size) = (usage.used, usage.size);
                let cost = usage.cost.map(|cost| ChatCost {
                    micros: (cost.amount * 1e6).round() as u64,
                    currency: agent::visible(&cost.currency).chars().take(8).collect(),
                });
                self.change_chat(id, ChatChange::Usage(ChatUsage { used, size, cost }));
            }
            _ => {}
        }
    }

    fn is_starting(&self, id: ChatId) -> bool {
        let open = self.chats.0.get(&id);
        open.is_some_and(|open| open.chat.state == ChatState::Starting)
    }

    /// Nobody waits for the answers any more.
    fn end_chat_requests(&mut self, id: ChatId) {
        let error = MuxError::Denied {
            reason: "the agent was stopped".into(),
        };
        self.end_requests(&error, |request| request.from == Subject::Chat(id));
    }
}

impl Mux {
    pub fn handle_acp(self: &Arc<Self>, request: AcpRequest) -> Result<Response, MuxError> {
        match request {
            AcpRequest::Start {
                name,
                cmd,
                root,
                session,
            } => self.start_chat(name, cmd, root, session),
            AcpRequest::Prompt { chat, text } => {
                if text.trim().is_empty() {
                    return Err(invalid("text", "is empty"));
                }
                if text.len() > MAX_ENTRY_BYTES {
                    return Err(invalid("text", "is too long"));
                }
                let mut state = self.state.lock().unwrap();
                let open = state.chat(chat)?;
                if open.chat.state != ChatState::Ready {
                    return Err(MuxError::Busy {
                        reason: "the agent does not wait for a prompt".into(),
                    });
                }
                let sent = open.orders.send(Order::Prompt(text.clone()));
                sent.map_err(|_| invalid("chat", "the agent has ended"))?;
                state.add_entry(chat, ChatEntry::User(text));
                state.change_chat(chat, ChatChange::State(ChatState::Running));
                Ok(Response::Ok)
            }
            AcpRequest::Cancel { chat } => {
                let mut state = self.state.lock().unwrap();
                let open = state.chat(chat)?;
                if open.chat.state == ChatState::Running {
                    // Fails only if the agent has just ended, which stops it too.
                    let _ = open.orders.send(Order::Cancel);
                    state.end_chat_requests(chat);
                }
                Ok(Response::Ok)
            }
            AcpRequest::Close { chat } => {
                let mut state = self.state.lock().unwrap();
                state.chat(chat)?.closed.cancel();
                state.end_chat_requests(chat);
                state.chats.0.remove(&chat);
                let change = ChatChange::Closed;
                state.broadcast(Event::ChatChanged { chat, change });
                Ok(Response::Ok)
            }
            AcpRequest::Suggest { .. } | AcpRequest::Sessions { .. } => {
                unreachable!("answered in `serve_client`")
            }
        }
    }

    fn start_chat(
        self: &Arc<Self>,
        name: String,
        cmd: Vec<String>,
        root: PathBuf,
        session: Option<String>,
    ) -> Result<Response, MuxError> {
        let agent = agent_of(&cmd)?;
        if !root.is_absolute() || !root.is_dir() {
            return Err(invalid("root", "must be the full path of a directory"));
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(io_error)?;

        // Held until the conversation is in the state, which the thread needs first.
        let mut state = self.state.lock().unwrap();
        if state.chats.0.len() >= MAX_CHATS {
            return Err(MuxError::Busy {
                reason: format!("at most {MAX_CHATS} conversations can be open"),
            });
        }
        let id = state.next_id();
        let (orders, received) = mpsc::unbounded_channel();
        let closed = CancellationToken::new();
        let chat = Chat {
            id,
            name: line(&name),
            root: root.clone(),
            state: ChatState::Starting,
            session: None,
            entries: Vec::new(),
            plan: Vec::new(),
            usage: None,
        };
        let thread = {
            let (mux, closed) = (self.clone(), closed.clone());
            thread::spawn(move || {
                let talk = mux.clone().talk(id, agent, root, session, received);
                // Without a result, it was closed and is not in the state any more.
                let Some(result) = runtime.block_on(closed.run_until_cancelled(talk)) else {
                    return;
                };
                let reason = match result {
                    Ok(()) => "the agent has ended".into(),
                    Err(error) => shorten(&error.to_string()),
                };
                let mut state = mux.state.lock().unwrap();
                state.end_chat_requests(id);
                state.change_chat(id, ChatChange::State(ChatState::Failed(reason)));
            })
        };
        let change = ChatChange::Opened(chat.clone());
        state.chats.0.insert(
            id,
            Open {
                chat,
                message: None,
                orders,
                closed,
                thread,
            },
        );
        state.broadcast(Event::ChatChanged { chat: id, change });
        Ok(Response::Chat(id))
    }

    /// Returns when the agent ends.
    async fn talk(
        self: Arc<Self>,
        id: ChatId,
        agent: AcpAgent,
        root: PathBuf,
        session: Option<String>,
        mut orders: UnboundedReceiver<Order>,
    ) -> Result<(), Error> {
        let (updated, asked, read, written) =
            (self.clone(), self.clone(), self.clone(), self.clone());
        let (read_root, write_root) = (root.clone(), root.clone());
        let (opener, shown, waited, killer, releaser) = (
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
        );
        let open_root = root.clone();
        let opened = Arc::new(Terminals::default());
        let (show_from, wait_from, kill_from, release_from) = (
            opened.clone(),
            opened.clone(),
            opened.clone(),
            opened.clone(),
        );
        Client
            .v1()
            .on_receive_notification(
                async move |notification: SessionNotification, _cx| {
                    let mut state = updated.state.lock().unwrap();
                    state.update_chat(id, notification.update);
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |request: RequestPermissionRequest, responder, cx| {
                    let mux = asked.clone();
                    // Other messages must not wait for the user.
                    cx.spawn(async move {
                        let outcome = mux.permit_tool(id, request).await;
                        responder.respond(RequestPermissionResponse::new(outcome))
                    })
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: ReadTextFileRequest, responder, _cx| {
                    read.record_file(id, "read_text_file", &request.path);
                    match read_file(&read_root, &request) {
                        Ok(text) => responder.respond(ReadTextFileResponse::new(text)),
                        Err(error) => responder.respond_with_error(refusal(&error)),
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: WriteTextFileRequest, responder, _cx| {
                    written.record_file(id, "write_text_file", &request.path);
                    match write_file(&write_root, &request.path, &request.content) {
                        Ok(()) => responder.respond(WriteTextFileResponse::new()),
                        Err(error) => responder.respond_with_error(refusal(&error)),
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: CreateTerminalRequest, responder, cx| {
                    let (mux, opened, root) = (opener.clone(), opened.clone(), open_root.clone());
                    // Other messages must not wait for the user.
                    cx.spawn(async move {
                        match mux.open_terminal(id, &opened, &root, request).await {
                            Ok(terminal) => {
                                responder.respond(CreateTerminalResponse::new(terminal))
                            }
                            Err(error) => responder.respond_with_error(refusal(&error)),
                        }
                    })
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: TerminalOutputRequest, responder, _cx| match show_from
                    .find(&request.terminal_id)
                {
                    Ok(terminal) => responder.respond(shown.terminal_output(&terminal)),
                    Err(error) => responder.respond_with_error(refusal(&error)),
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: WaitForTerminalExitRequest, responder, cx| {
                    let terminal = match wait_from.find(&request.terminal_id) {
                        Ok(terminal) => terminal,
                        Err(error) => return responder.respond_with_error(refusal(&error)),
                    };
                    let mux = waited.clone();
                    // Other messages must not wait for the command.
                    cx.spawn(async move {
                        let status = mux.terminal_end(terminal.pane).await;
                        responder.respond(WaitForTerminalExitResponse::new(status))
                    })
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: KillTerminalRequest, responder, _cx| match kill_from
                    .find(&request.terminal_id)
                {
                    Ok(terminal) => {
                        killer.kill_terminal(terminal.pane);
                        responder.respond(KillTerminalResponse::new())
                    }
                    Err(error) => responder.respond_with_error(refusal(&error)),
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: ReleaseTerminalRequest, responder, _cx| match release_from
                    .find(&request.terminal_id)
                {
                    Ok(terminal) => {
                        releaser.release_terminal(&release_from, terminal.pane);
                        responder.respond(ReleaseTerminalResponse::new())
                    }
                    Err(error) => responder.respond_with_error(refusal(&error)),
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(agent, async move |cx: ConnectionTo<Agent>| {
                let files = FileSystemCapabilities::new()
                    .read_text_file(true)
                    .write_text_file(true);
                let hello = InitializeRequest::new(ProtocolVersion::V1)
                    // The arguments of commands are quoted for POSIX shells.
                    .client_capabilities(ClientCapabilities::new().fs(files).terminal(cfg!(unix)))
                    .client_info(Implementation::new("null-term", env!("CARGO_PKG_VERSION")));
                let hello = cx.send_request(hello).block_task().await?;
                let session = match session {
                    Some(_) if !hello.agent_capabilities.load_session => {
                        return Err(refusal(&"the agent cannot go on with a session"));
                    }
                    Some(session) => {
                        let session = SessionId::new(session);
                        let load = LoadSessionRequest::new(session.clone(), root);
                        cx.send_request(load).block_task().await?;
                        session
                    }
                    None => {
                        let session = cx.send_request(NewSessionRequest::new(root));
                        session.block_task().await?.session_id
                    }
                };
                self.change_chat(id, ChatChange::Session(session.to_string()));
                self.change_chat(id, ChatChange::State(ChatState::Ready));

                loop {
                    let order = tokio::select! {
                        order = orders.recv() => order,
                        () = cx.incoming_closed() => None,
                    };
                    let Some(order) = order else { break };
                    let text = match order {
                        Order::Prompt(text) => text,
                        Order::Cancel => {
                            cx.send_notification(CancelNotification::new(session.clone()))?;
                            continue;
                        }
                    };
                    let content = vec![ContentBlock::Text(TextContent::new(text))];
                    let mux = self.clone();
                    cx.send_request(PromptRequest::new(session.clone(), content))
                        .on_receiving_result(async move |result| {
                            let notice = match result {
                                Ok(response) => stop_notice(response.stop_reason).map(Into::into),
                                Err(error) => Some(shorten(&error.to_string())),
                            };
                            let mut state = mux.state.lock().unwrap();
                            if let Some(notice) = notice {
                                state.add_entry(id, ChatEntry::Notice(notice));
                            }
                            state.change_chat(id, ChatChange::State(ChatState::Ready));
                            Ok(())
                        })?;
                }
                Ok(())
            })
            .await
    }

    fn change_chat(&self, id: ChatId, change: ChatChange) {
        self.state.lock().unwrap().change_chat(id, change);
    }

    fn record_file(&self, id: ChatId, tool: &'static str, path: &Path) {
        let detail = mask(&path.to_string_lossy());
        let record = self.audit.record(tool, Subject::Chat(id), None, detail);
        record.end("allow", "default");
    }

    async fn permit_tool(
        &self,
        id: ChatId,
        request: RequestPermissionRequest,
    ) -> RequestPermissionOutcome {
        let detail = self.describe(id, &request);
        let option = |kind| {
            let option = request.options.iter().find(|option| option.kind == kind)?;
            let selected = SelectedPermissionOutcome::new(option.option_id.clone());
            Some(RequestPermissionOutcome::Selected(selected))
        };
        let always = option(PermissionOptionKind::AllowAlways);
        let wanted = Wanted {
            pane: None,
            from: Subject::Chat(id),
            tool: "use_tool",
            detail: detail.clone(),
            can_remember: always.is_some() && !RISKY.is_match(&detail),
        };
        let record = self
            .audit
            .record("use_tool", Subject::Chat(id), None, mask(&detail));
        let outcome = match self.ask(wanted).await {
            Ok((Decision::AllowOnce, source)) => {
                record.end("allow_once", source_name(source));
                // Never more than what the user agreed to.
                option(PermissionOptionKind::AllowOnce)
            }
            Ok((Decision::AllowSession, source)) => {
                record.end("allow_session", source_name(source));
                always
            }
            Ok((Decision::Deny, source)) => {
                record.end("deny", source_name(source));
                option(PermissionOptionKind::RejectOnce)
            }
            Err(MuxError::Timeout) => {
                record.end("deny", "timeout");
                option(PermissionOptionKind::RejectOnce)
            }
            Err(_) => None,
        };
        outcome.unwrap_or(RequestPermissionOutcome::Cancelled)
    }

    /// All that the agent tells about what it wants to do.
    fn describe(&self, id: ChatId, request: &RequestPermissionRequest) -> String {
        let fields = &request.tool_call.fields;
        let known = || {
            let state = self.state.lock().unwrap();
            let tool = request.tool_call.tool_call_id.to_string();
            let entries = &state.chats.0.get(&id)?.chat.entries;
            entries.iter().rev().find_map(|entry| match entry {
                ChatEntry::Tool(known) if known.id == tool => Some(known.title.clone()),
                _ => None,
            })
        };
        let title = fields.title.clone().or_else(known);
        let mut parts = vec![title.unwrap_or_else(|| "Use a tool".into())];
        for location in fields.locations.iter().flatten() {
            parts.push(location.path.display().to_string());
        }
        if let Some(input) = &fields.raw_input {
            parts.push(format!("{input:#}"));
        }
        let text = parts.join("\n");
        let lines: Vec<_> = text.lines().map(agent::visible).collect();
        shorten(&lines.join("\n"))
    }
}

impl State {
    fn chat(&self, id: ChatId) -> Result<&Open, MuxError> {
        let open = self.chats.0.get(&id);
        open.ok_or_else(|| invalid("chat", "not found"))
    }
}

fn agent_of(cmd: &[String]) -> Result<AcpAgent, MuxError> {
    if cmd.is_empty() {
        return Err(invalid("cmd", "is empty"));
    }
    #[cfg(unix)]
    let cmd = {
        let script = shlex::try_join(cmd.iter().map(String::as_str));
        let script = script.map_err(|_| invalid("cmd", "contains a zero byte"))?;
        pty::script_argv(None, &format!("exec {script}"))
    };
    let (program, args) = cmd.split_first().expect("checked above");
    let config = AcpAgentConfig::new(program).args(args.to_vec());
    Ok(AcpAgent::new(config))
}

fn entry_bytes(entry: &ChatEntry) -> usize {
    match entry {
        ChatEntry::User(text)
        | ChatEntry::Agent(text)
        | ChatEntry::Thought(text)
        | ChatEntry::Notice(text) => text.len(),
        ChatEntry::Tool(tool) => {
            let files = tool.files.iter().map(|file| file.as_os_str().len());
            tool.id.len() + tool.title.len() + files.sum::<usize>()
        }
    }
}

/// For what has to fit in one line.
fn line(text: &str) -> String {
    agent::visible(&text.replace('\n', " "))
        .chars()
        .take(MAX_LINE_CHARS)
        .collect()
}

fn files(locations: Vec<ToolCallLocation>) -> Vec<PathBuf> {
    let files = locations.into_iter().map(|location| location.path);
    files.take(MAX_FILES).collect()
}

fn tool_state(status: ToolCallStatus) -> ToolState {
    match status {
        ToolCallStatus::InProgress => ToolState::Running,
        ToolCallStatus::Completed => ToolState::Done,
        ToolCallStatus::Failed => ToolState::Failed,
        _ => ToolState::Pending,
    }
}

fn stop_notice(reason: StopReason) -> Option<&'static str> {
    match reason {
        StopReason::EndTurn => None,
        StopReason::MaxTokens => Some("The agent ran out of tokens."),
        StopReason::MaxTurnRequests => Some("The agent reached its limit of requests for a turn."),
        StopReason::Refusal => Some("The agent refused to go on."),
        StopReason::Cancelled => Some("Stopped."),
        _ => Some("The agent stopped early."),
    }
}

fn invalid(field: &str, reason: &str) -> MuxError {
    MuxError::InvalidArgument {
        field: field.into(),
        reason: reason.into(),
    }
}

fn refusal(error: &impl std::fmt::Display) -> Error {
    Error::invalid_params().data(json!(error.to_string()))
}

/// Follows all links. The end of the path does not have to exist.
fn real_path(path: &Path) -> io::Result<PathBuf> {
    match path.canonicalize() {
        // A link to nowhere would lead a new file there.
        Err(error) if error.kind() == ErrorKind::NotFound && path.symlink_metadata().is_err() => {
            match (path.parent(), path.file_name()) {
                (Some(parent), Some(name)) => Ok(real_path(parent)?.join(name)),
                _ => Err(error),
            }
        }
        path => path,
    }
}

fn path_inside(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let denied = |reason| io::Error::new(ErrorKind::PermissionDenied, reason);
    if !path.is_absolute() {
        return Err(denied("the path must be a full one"));
    }
    let path = real_path(path)?;
    if !path.starts_with(root.canonicalize()?) {
        return Err(denied("the path is outside of the workspace"));
    }
    // Reading anything else, such as a pipe, may never end.
    if path.exists() && !path.is_file() {
        return Err(denied("the path is not a file"));
    }
    Ok(path)
}

fn read_file(root: &Path, request: &ReadTextFileRequest) -> io::Result<String> {
    let path = path_inside(root, &request.path)?;
    if fs::metadata(&path)?.len() > MAX_FILE_BYTES {
        return Err(io::Error::new(
            ErrorKind::FileTooLarge,
            "the file is too large",
        ));
    }
    let text = fs::read_to_string(path)?;
    if request.line.is_none() && request.limit.is_none() {
        return Ok(text);
    }
    let skipped = request.line.unwrap_or(1).saturating_sub(1) as usize;
    let limit = request.limit.map_or(usize::MAX, |limit| limit as usize);
    let lines = text.split_inclusive('\n').skip(skipped).take(limit);
    Ok(lines.collect())
}

fn write_file(root: &Path, path: &Path, text: &str) -> io::Result<()> {
    let path = path_inside(root, path)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, text)
}
