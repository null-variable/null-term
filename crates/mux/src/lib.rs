//! The process that owns every session. Clients attach over a local socket.
//!
//! Lock order: never take the state lock while holding a pane's terminal lock.

mod acp;
mod audit;
mod coding;
mod files;
#[cfg(unix)]
pub mod handoff;
mod mcp;
mod old;
mod pairs;
mod pane;
mod permission;
mod recording;
mod send;
mod sessions;

pub use recording::{export_recording, recordings};

use ipc::{Listener, Stream};
use mux_protocol::{
    AcpRequest, AgentState, AgentStatus, ClientRole, Envelope, Event, EventKind, GridSize,
    MIN_PROTOCOL, McpSettings, MuxError, PROTOCOL, PaneFilter, PaneId, PaneInfo, QUICK_WINDOW,
    RecordingRequest, RecordingSettings, Request, Response, SpawnTarget, SplitTree, Subject, Tab,
    TabId, ThemeColors, WindowId, WindowState, read_message, write_message,
};
use pane::Pane;
use pty::Program;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::BufReader,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use term::TermEvent;
use tokio_util::sync::CancellationToken;

/// How long sessions survive without a GUI.
pub const REATTACH_GRACE: Duration = Duration::from_secs(60);
/// How long the GUI that `Request::ExpectGui` announced may take.
/// In characters.
const MAX_TAB_NAME: usize = 200;
const TAKEOVER_LIMIT: Duration = Duration::from_secs(10);
const MAX_GRID_SIDE: u16 = 4096;
const MAX_SCROLLBACK: u32 = 1_000_000;

struct Mux {
    listener: Listener,
    socket: PathBuf,
    /// Where the shells find their scripts, if those could be written.
    scripts: Option<PathBuf>,
    audit: audit::Log,
    pairs: pairs::Pairs,
    /// Locked before `state`.
    sessions: Mutex<sessions::Sessions>,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    next_id: u64,
    panes: BTreeMap<PaneId, Arc<Pane>>,
    tabs: Vec<Tab>,
    /// What `Request::SaveWindows` set.
    windows: Vec<WindowState>,
    /// What `Request::ExpectGui` set, until a GUI attaches.
    fallback: Option<Vec<String>>,
    clients: HashMap<u64, Client>,
    settings: Settings,
    /// What `Request::SetColors` set.
    colors: Option<ThemeColors>,
    /// Whether a client has set them, which is when saved sessions open again.
    is_configured: bool,
    pending: permission::Pending,
    /// Cancelled once the user takes back what a client of this name was allowed.
    paired: HashMap<String, CancellationToken>,
    files: files::Files,
    chats: acp::Chats,
    /// The tokens of panes whose program may run already, but which are not in `panes` yet.
    starting: Vec<String>,
    stopping: bool,
}

/// What `Request::Configure` sets.
#[cfg_attr(unix, derive(Clone, serde::Serialize, serde::Deserialize))]
struct Settings {
    shell: Option<String>,
    scrollback: u32,
    shell_integration: bool,
    encoding: String,
    mcp: McpSettings,
    recording: RecordingSettings,
    keep_alive: bool,
    restore_scrollback: bool,
    parallel_transfers: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            shell: None,
            scrollback: term::SCROLLBACK_LINES,
            shell_integration: true,
            encoding: "UTF-8".into(),
            mcp: McpSettings::default(),
            recording: RecordingSettings::default(),
            keep_alive: false,
            restore_scrollback: true,
            parallel_transfers: 3,
        }
    }
}

impl State {
    fn has_other_gui(&self, client: u64) -> bool {
        let mut clients = self.clients.iter();
        clients.any(|(id, other)| *id != client && other.role == ClientRole::Gui)
    }

    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    /// Leaves the layout to the caller.
    fn keep_pane(&mut self, pane: Arc<Pane>) {
        let id = pane.id;
        // Under the state lock, so a change of the settings meanwhile is not missed.
        pane.term.lock().set_scrollback(self.settings.scrollback);
        if let Some(colors) = &self.colors {
            pane.term.lock().set_theme(colors.clone());
        }
        if let Some(encoding) = coding::find(&self.settings.encoding) {
            pane.coding.lock().unwrap().set_default(encoding);
        }
        if let Some(host) = pane.host.clone() {
            self.broadcast(Event::HostChanged { pane: id, host });
        }
        self.panes.insert(id, pane);
    }

    /// Changes to the layout are announced under the same lock, so clients see them in order.
    fn add_pane(&mut self, pane: Arc<Pane>, target: SpawnTarget) {
        let id = pane.id;
        self.keep_pane(pane);
        let (placed, window) = match target {
            SpawnTarget::NewTab { window } => (false, window),
            SpawnTarget::Split { pane, dir, ratio } => {
                let placed = self
                    .tabs
                    .iter_mut()
                    .any(|tab| tab.layout.split(pane, id, dir, ratio));
                (placed, self.tabs.last().map(|tab| tab.window))
            }
        };
        // The pane to split can close while the new program starts.
        if !placed {
            let tab = self.new_tab(id, window);
            self.tabs.push(tab);
        }
        self.announce_layout();
    }

    fn new_tab(&mut self, pane: PaneId, window: Option<WindowId>) -> Tab {
        Tab {
            id: self.next_id(),
            window: window.unwrap_or_else(|| self.next_id()),
            layout: SplitTree::Pane(pane),
            name: None,
        }
    }

    fn check_window(&self, window: Option<WindowId>) -> Result<(), MuxError> {
        // Only the GUI knows about a window whose last tab has closed.
        let was_given = |window| window <= self.next_id;
        if window.is_none_or(|window| window == QUICK_WINDOW || was_given(window)) {
            return Ok(());
        }
        Err(MuxError::InvalidArgument {
            field: "window".into(),
            reason: "not found".into(),
        })
    }

    fn remove_pane(&mut self, id: PaneId, code: u32) -> Option<Arc<Pane>> {
        let pane = self.panes.remove(&id);
        self.tabs = self.tabs_without(id);
        self.broadcast(Event::Exited { pane: id, code });
        self.announce_layout();
        self.end_requests(&MuxError::NotFound { pane: id }, |request| {
            request.pane == Some(id) || request.from == Subject::Pane(id)
        });
        pane
    }

    fn tabs_without(&self, pane: PaneId) -> Vec<Tab> {
        let without = |tab: &Tab| {
            let layout = tab.layout.clone().without(pane)?;
            let name = tab.name.clone();
            Some(Tab {
                layout,
                name,
                ..*tab
            })
        };
        self.tabs.iter().filter_map(without).collect()
    }

    fn move_pane(&mut self, id: PaneId, target: SpawnTarget) -> Result<(), MuxError> {
        let find = |pane| match self.panes.contains_key(&pane) {
            true => Ok(()),
            false => Err(MuxError::NotFound { pane }),
        };
        find(id)?;
        let mut tabs = self.tabs_without(id);
        match target {
            SpawnTarget::NewTab { window } => {
                self.check_window(window)?;
                // Already alone there, so its tab keeps its id and position.
                let alone = self.tabs.iter().any(|tab| {
                    let in_place = match window {
                        Some(window) => tab.window == window,
                        None => {
                            tab.window != QUICK_WINDOW
                                && tabs.iter().all(|other| other.window != tab.window)
                        }
                    };
                    in_place && tab.layout == SplitTree::Pane(id)
                });
                if alone {
                    return Ok(());
                }
                tabs.push(self.new_tab(id, window));
            }
            SpawnTarget::Split { pane, dir, ratio } => {
                find(pane)?;
                let placed = tabs
                    .iter_mut()
                    .any(|tab| tab.layout.split(pane, id, dir, ratio));
                if !placed {
                    return Err(MuxError::InvalidArgument {
                        field: "target".into(),
                        reason: "is the pane itself or inside too many splits".into(),
                    });
                }
            }
        }
        self.tabs = tabs;
        self.announce_layout();
        Ok(())
    }

    fn set_layout(&mut self, id: TabId, layout: SplitTree) -> Result<(), MuxError> {
        let invalid = |field: &str, reason: &str| MuxError::InvalidArgument {
            field: field.into(),
            reason: reason.into(),
        };
        let sorted = |layout: &SplitTree| {
            let mut panes = layout.panes();
            panes.sort_unstable();
            panes
        };
        let tab = self
            .tabs
            .iter_mut()
            .find(|tab| tab.id == id)
            .ok_or_else(|| invalid("tab", "not found"))?;
        // A pane can open or close while the client rearranges the old layout.
        if sorted(&tab.layout) != sorted(&layout) {
            return Err(invalid("layout", "must hold the tab's panes"));
        }
        tab.layout = layout;
        self.announce_layout();
        Ok(())
    }

    fn rename_tab(&mut self, id: TabId, name: &str) -> Result<(), MuxError> {
        let tab = self.tabs.iter_mut().find(|tab| tab.id == id);
        let tab = tab.ok_or_else(|| MuxError::InvalidArgument {
            field: "tab".into(),
            reason: "not found".into(),
        })?;
        let name: String = name.chars().filter(|char| !char.is_control()).collect();
        let name: String = name.trim().chars().take(MAX_TAB_NAME).collect();
        tab.name = (!name.is_empty()).then_some(name);
        self.announce_layout();
        Ok(())
    }

    fn announce_layout(&mut self) {
        let tabs = self.tabs.clone();
        self.broadcast(Event::LayoutChanged { tabs });
    }

    fn broadcast(&mut self, event: Event) {
        for client in self.clients.values_mut() {
            if !client.hears(&event) {
                continue;
            }
            let held = match event {
                Event::PaneDirty { pane } => Some((pane, Held::Dirty)),
                Event::Bell { pane } => Some((pane, Held::Bell)),
                _ => None,
            };
            let is_held = held.is_some();
            if held.is_some_and(|held| !client.held.insert(held)) {
                continue;
            }
            // The client sees from the numbers that some are missing, and asks for the state.
            // shortcut: only once another event comes.
            client.seq += 1;
            // There is only one of each held event, and without it a pane would stay as it is.
            if !is_held && client.waiting.load(Ordering::Relaxed) >= MAX_WAITING {
                continue;
            }
            client.waiting.fetch_add(1, Ordering::Relaxed);
            let _ = client.outgoing.send(Envelope::Event {
                seq: client.seq,
                body: event.clone(),
            });
        }
    }

    /// Whether the sessions go on without a GUI for as long as there are any.
    fn keeps_sessions(&self) -> bool {
        self.settings.keep_alive && !(self.panes.is_empty() && self.chats.is_empty())
    }

    fn has_gui(&self) -> bool {
        self.clients
            .values()
            .any(|client| client.role == ClientRole::Gui)
    }
}

struct NewPane {
    target: SpawnTarget,
    run: Run,
    cwd: Option<PathBuf>,
    host: Option<String>,
    env: Vec<(String, String)>,
    size: GridSize,
}

enum Run {
    Shell,
    Command(Vec<String>),
    /// A command line for the shell. Its pane stays to show the output.
    Script(String),
}

/// Events for a client that does not read. More of them are left out.
const MAX_WAITING: usize = 10_000;

struct Client {
    role: ClientRole,
    outgoing: Sender<Envelope>,
    seq: u64,
    /// How many events the client has not taken yet.
    waiting: Arc<AtomicUsize>,
    panes: PaneFilter,
    events: Vec<EventKind>,
    /// Events held back until the client asks for the pane's next frame.
    held: HashSet<(PaneId, Held)>,
}

impl Client {
    fn hears(&self, event: &Event) -> bool {
        let pane = match (&self.panes, event.pane()) {
            (PaneFilter::Only(panes), Some(pane)) => panes.contains(&pane),
            _ => true,
        };
        pane && self.events.contains(&event.kind())
    }
}

#[derive(PartialEq, Eq, Hash)]
enum Held {
    Dirty,
    Bell,
}

/// Serves clients until a GUI asks for shutdown or none has been attached for `grace`, unless the
/// settings keep the sessions.
pub fn serve(listener: Listener, socket: PathBuf, grace: Duration) {
    run_mux(listener, socket, State::default(), grace, |_| {});
}

/// Calls `start` before the first client.
fn run_mux(
    listener: Listener,
    socket: PathBuf,
    state: State,
    grace: Duration,
    start: impl FnOnce(&Arc<Mux>),
) {
    let scripts = std::path::absolute(socket.with_extension("shell")).and_then(|dir| {
        pty::integration::install(&dir)?;
        Ok(dir)
    });
    let scripts = scripts
        .inspect_err(|error| eprintln!("could not write the shell scripts: {error}"))
        .ok();
    let mux = Arc::new(Mux {
        listener,
        audit: audit::Log::new(socket.with_extension("audit.log")),
        pairs: pairs::Pairs::new(socket.with_extension("pairs.json")),
        sessions: Mutex::new(sessions::Sessions::new(socket.with_extension("sessions"))),
        socket,
        scripts,
        state: Mutex::new(state),
        changed: Condvar::new(),
    });
    start(&mux);
    let saving = mux.clone();
    thread::spawn(move || saving.keep_saving());
    let accepting = mux.clone();
    thread::spawn(move || {
        loop {
            match accepting.listener.accept() {
                Ok(stream) => {
                    let mux = accepting.clone();
                    thread::spawn(move || mux.serve_client(stream));
                }
                Err(error) => {
                    eprintln!("accept failed: {error}");
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    });

    let mut state = mux.state.lock().unwrap();
    while !state.stopping {
        // An expected GUI that does not come still has to be replaced.
        if state.has_gui() || state.fallback.is_none() && state.keeps_sessions() {
            state = mux.changed.wait(state).unwrap();
            continue;
        }
        let limit = match state.fallback {
            Some(_) => grace.min(TAKEOVER_LIMIT),
            None => grace,
        };
        let (next, wait) = mux
            .changed
            .wait_timeout_while(state, limit, |state| !state.stopping && !state.has_gui())
            .unwrap();
        state = next;
        if wait.timed_out() {
            // The GUI that it starts gets the whole grace period.
            match state.fallback.take() {
                Some(command) => run(&command),
                None => break,
            }
        }
    }
    for pane in state.panes.values() {
        pane.kill();
    }
    let chats = std::mem::take(&mut state.chats);
    drop(state);
    // Whoever ends the mux, or closes the last pane, wants the sessions gone.
    mux.sessions.lock().unwrap().end();
    chats.end();
}

fn run(command: &[String]) {
    let Some((program, args)) = command.split_first() else {
        return;
    };
    let child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match child {
        Ok(mut child) => {
            thread::spawn(move || child.wait());
        }
        Err(error) => eprintln!("could not run {program}: {error}"),
    }
}

impl Mux {
    fn serve_client(self: Arc<Self>, stream: Stream) {
        let stream = Arc::new(stream);
        let writer = stream.clone();
        let (outgoing, messages) = mpsc::channel::<Envelope>();
        let waiting = Arc::new(AtomicUsize::new(0));
        let left = waiting.clone();
        let sending = thread::spawn(move || {
            for message in messages {
                if write_message(&mut &*writer, &message).is_err() {
                    break;
                }
                if matches!(message, Envelope::Event { .. }) {
                    left.fetch_sub(1, Ordering::Relaxed);
                }
            }
        });
        let mut reader = BufReader::new(&*stream);

        let Ok(Envelope::Request {
            id,
            body: Request::Hello { protocol, role, .. },
        }) = read_message(&mut reader)
        else {
            return;
        };
        if !(MIN_PROTOCOL..=PROTOCOL).contains(&protocol) {
            let _ = outgoing.send(Envelope::Response {
                id,
                body: Err(MuxError::ProtocolMismatch {
                    mux: PROTOCOL,
                    min: MIN_PROTOCOL,
                }),
            });
            return;
        }
        let hello = Response::Hello {
            protocol: PROTOCOL,
            min_protocol: MIN_PROTOCOL,
            app_version: env!("CARGO_PKG_VERSION").into(),
        };
        if role == ClientRole::McpBridge {
            // It never becomes a client, so it can make none of their requests.
            let _ = outgoing.send(Envelope::Response {
                id,
                body: Ok(hello),
            });
            let Ok(Envelope::Request { id, body }) = read_message(&mut reader) else {
                return;
            };
            let opened = self.open_mcp(body);
            let body = opened.as_ref().map(|_| Response::Ok).map_err(Clone::clone);
            let _ = outgoing.send(Envelope::Response { id, body });
            drop(outgoing);
            let _ = sending.join();
            if let Ok((subject, revoked)) = opened {
                mcp::serve(self, subject, revoked, stream.clone());
            }
            return;
        }
        let client = {
            let mut state = self.state.lock().unwrap();
            if role == ClientRole::Gui {
                state.fallback = None;
                state.broadcast(Event::GuiAttached);
            }
            let client = state.next_id();
            state.clients.insert(
                client,
                Client {
                    role,
                    outgoing: outgoing.clone(),
                    seq: 0,
                    waiting,
                    panes: PaneFilter::All,
                    events: Vec::new(),
                    held: HashSet::new(),
                },
            );
            client
        };
        self.changed.notify_all();
        let _ = outgoing.send(Envelope::Response {
            id,
            body: Ok(hello),
        });

        let left = CancellationToken::new();
        let _guard = left.clone().drop_guard();
        while let Ok(Envelope::Request { id, body }) = read_message(&mut reader) {
            if body == Request::Detach {
                break;
            }
            if matches!(body, Request::Search { .. }) {
                // Takes a while, and frames must not wait for it.
                let (mux, outgoing) = (self.clone(), outgoing.clone());
                thread::spawn(move || {
                    let body = mux.handle(client, body);
                    let _ = outgoing.send(Envelope::Response { id, body });
                });
                continue;
            }
            let body = match body {
                Request::Files(request) if role == ClientRole::Gui => {
                    let outgoing = outgoing.clone();
                    self.handle_files(client, request, move |body| {
                        let _ = outgoing.send(Envelope::Response { id, body });
                    });
                    continue;
                }
                Request::Acp(
                    request @ (AcpRequest::Suggest { .. } | AcpRequest::Sessions { .. }),
                ) if role == ClientRole::Gui => {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build();
                    match runtime {
                        Ok(runtime) => {
                            let (mux, outgoing) = (self.clone(), outgoing.clone());
                            let left = left.clone();
                            // Waits for the agent, and for nobody once the client is gone.
                            thread::spawn(move || {
                                let asking = left.run_until_cancelled(mux.ask_agent(request));
                                if let Some(body) = runtime.block_on(asking) {
                                    let _ = outgoing.send(Envelope::Response { id, body });
                                }
                            });
                            continue;
                        }
                        Err(error) => Err(io_error(error)),
                    }
                }
                Request::PairMcp { name, config } => {
                    let runtime = self.state.lock().unwrap().files.runtime();
                    match runtime {
                        Ok(runtime) => {
                            let (mux, outgoing) = (self.clone(), outgoing.clone());
                            let left = left.clone();
                            // Waits for the user, and for nobody once the client is gone.
                            runtime.spawn(async move {
                                let pairing = mux.pair_mcp(name, config);
                                if let Some(body) = left.run_until_cancelled(pairing).await {
                                    let _ = outgoing.send(Envelope::Response { id, body });
                                }
                            });
                            continue;
                        }
                        Err(error) => Err(error),
                    }
                }
                body => self.handle(client, body),
            };
            if outgoing.send(Envelope::Response { id, body }).is_err() {
                break;
            }
        }
        {
            let mut state = self.state.lock().unwrap();
            state.clients.remove(&client);
            state.files.client_left(client);
        }
        self.changed.notify_all();
    }

    fn handle(self: &Arc<Self>, client: u64, request: Request) -> Result<Response, MuxError> {
        match request {
            Request::UnpairMcp { name } => self.unpair_mcp(&name),
            Request::GetPairs => self.get_pairs(),
            Request::PairMcp { .. } => unreachable!("answered in `serve_client`"),
            Request::Hello { .. } | Request::Detach => Err(MuxError::InvalidArgument {
                field: "request".into(),
                reason: "only valid at the start or end of a connection".into(),
            }),
            Request::OpenMcp { .. } => Err(MuxError::Denied {
                reason: "only for MCP bridges".into(),
            }),
            Request::Files(_) => Err(MuxError::Denied {
                reason: "only for the user".into(),
            }),
            Request::Acp(request) => {
                let role = {
                    let state = self.state.lock().unwrap();
                    state.clients.get(&client).map(|client| client.role)
                };
                if role != Some(ClientRole::Gui) {
                    return Err(MuxError::Denied {
                        reason: "only for the user".into(),
                    });
                }
                self.handle_acp(request)
            }
            Request::DecidePermission {
                id,
                decision,
                source,
            } => {
                let mut state = self.state.lock().unwrap();
                let role = state.clients.get(&client).map(|client| client.role);
                if role != Some(ClientRole::Gui) {
                    return Err(MuxError::Denied {
                        reason: "only the user can decide".into(),
                    });
                }
                state.decide(id, decision, source)?;
                Ok(Response::Ok)
            }
            Request::GetState => {
                let (tabs, windows, permissions, transfers, chats, panes) = {
                    let state = self.state.lock().unwrap();
                    let panes: Vec<_> = state.panes.values().cloned().collect();
                    let permissions = state.permissions();
                    (
                        state.tabs.clone(),
                        state.windows.clone(),
                        permissions,
                        state.files.transfers(),
                        state.chats.all(),
                        panes,
                    )
                };
                Ok(Response::State {
                    tabs,
                    windows,
                    permissions,
                    transfers,
                    chats,
                    panes: panes
                        .iter()
                        .map(|pane| PaneInfo {
                            id: pane.id,
                            title: pane.title.lock().unwrap().clone(),
                            process: pane.process.lock().unwrap().clone(),
                            cwd: pane.cwd.lock().unwrap().clone(),
                            host: pane.host.clone(),
                            ssh: pane.ssh.lock().unwrap().all(),
                            encoding: pane.encoding(),
                            recording: pane.recording_file(),
                            agent: agent_status(&pane.activity.lock().unwrap()),
                            size: pane.term.lock().size(),
                        })
                        .collect(),
                })
            }
            Request::Subscribe { panes, events } => {
                if let Some(client) = self.state.lock().unwrap().clients.get_mut(&client) {
                    client.panes = panes;
                    client.events = events;
                }
                Ok(Response::Ok)
            }
            Request::Configure {
                shell,
                scrollback,
                shell_integration,
                encoding,
                mcp,
                recording,
                keep_alive,
                restore_scrollback,
                parallel_transfers,
            } => {
                let coding = find_encoding(&encoding)?;
                if scrollback > MAX_SCROLLBACK {
                    return Err(MuxError::InvalidArgument {
                        field: "scrollback".into(),
                        reason: format!("at most {MAX_SCROLLBACK} lines"),
                    });
                }
                if parallel_transfers == 0 {
                    return Err(MuxError::InvalidArgument {
                        field: "parallel_transfers".into(),
                        reason: "at least 1".into(),
                    });
                }
                let mut sessions = self.sessions.lock().unwrap();
                let (panes, restores): (Vec<_>, _) = {
                    let mut state = self.state.lock().unwrap();
                    let is_first = !std::mem::replace(&mut state.is_configured, true);
                    state.settings = Settings {
                        shell,
                        scrollback,
                        shell_integration,
                        encoding,
                        mcp,
                        recording,
                        keep_alive,
                        restore_scrollback,
                        parallel_transfers,
                    };
                    state.files.set_parallel(parallel_transfers);
                    if !mcp.enabled {
                        state.end_requests(&mcp::disabled(), |request| {
                            !matches!(request.from, Subject::Chat(_))
                        });
                    }
                    let restores = is_first && state.panes.is_empty();
                    (state.panes.values().cloned().collect(), restores)
                };
                if !keep_alive {
                    sessions.clear();
                } else if restores {
                    self.restore_sessions(&sessions);
                }
                drop(sessions);
                for pane in panes {
                    pane.term.lock().set_scrollback(scrollback);
                    pane.coding.lock().unwrap().set_default(coding);
                    self.broadcast(Event::PaneDirty { pane: pane.id });
                }
                Ok(Response::Ok)
            }
            Request::SetColors { pane, colors } => {
                if colors.indexed.len() != 256 {
                    return Err(MuxError::InvalidArgument {
                        field: "indexed".into(),
                        reason: "must have 256 colors".into(),
                    });
                }
                let mut state = self.state.lock().unwrap();
                // Under the state lock, so that the latest colors win in every pane.
                match pane {
                    Some(pane) => {
                        let pane = state.panes.get(&pane).ok_or(MuxError::NotFound { pane })?;
                        pane.term.lock().set_theme(colors);
                    }
                    None => {
                        for pane in state.panes.values() {
                            pane.term.lock().set_theme(colors.clone());
                        }
                        state.colors = Some(colors);
                    }
                }
                Ok(Response::Ok)
            }
            Request::SetEncoding { pane, encoding } => {
                let coding = encoding.as_deref().map(find_encoding).transpose()?;
                let target = self.pane(pane)?;
                target.coding.lock().unwrap().set_own(coding);
                let encoding = target.encoding();
                self.broadcast(Event::EncodingChanged { pane, encoding });
                Ok(Response::Ok)
            }
            Request::SpawnPane {
                target,
                cmd,
                cwd,
                cwd_from,
                host,
                env,
                size,
            } => {
                let run = cmd.map_or(Run::Shell, Run::Command);
                // That pane may have closed by now.
                let from = cwd_from.and_then(|pane| self.pane(pane).ok());
                let cwd = cwd.or_else(|| from?.cwd.lock().unwrap().clone());
                let pane = self.open_pane(NewPane {
                    target,
                    run,
                    cwd,
                    host,
                    env,
                    size,
                })?;
                Ok(Response::Pane(pane))
            }
            Request::ClosePanes { panes, force } => {
                let panes: Vec<_> = panes
                    .into_iter()
                    .filter_map(|pane| self.pane(pane).ok())
                    .collect();
                if !force && panes.iter().any(|pane| pane.is_busy()) {
                    return Err(MuxError::Busy {
                        reason: "a program is still running".into(),
                    });
                }
                for pane in panes {
                    pane.close();
                }
                Ok(Response::Ok)
            }
            Request::MovePane { pane, target } => {
                if let SpawnTarget::Split { ratio, .. } = target {
                    check_ratio(ratio)?;
                }
                self.state.lock().unwrap().move_pane(pane, target)?;
                Ok(Response::Ok)
            }
            Request::SetLayout { tab, layout } => {
                layout.ratios().into_iter().try_for_each(check_ratio)?;
                self.state.lock().unwrap().set_layout(tab, layout)?;
                Ok(Response::Ok)
            }
            Request::RenameTab { tab, name } => {
                self.state.lock().unwrap().rename_tab(tab, &name)?;
                Ok(Response::Ok)
            }
            Request::Resize { pane, size } => {
                check_size(size)?;
                let target = self.pane(pane)?;
                let resized = self.record(&target, |recording| {
                    let resized = target.resize(size).map_err(io_error);
                    (resized, recording.map_or(Ok(()), |to| to.resize(size)))
                });
                resized?;
                self.broadcast(Event::PaneDirty { pane });
                Ok(Response::Ok)
            }
            Request::Input { pane, data } => {
                self.input(&*self.pane(pane)?, data);
                Ok(Response::Ok)
            }
            Request::GetFrame { pane, since } => {
                let target = self.pane(pane)?;
                // Release held events before copying, so output in between is announced again.
                if let Some(client) = self.state.lock().unwrap().clients.get_mut(&client) {
                    client.held.retain(|(held, _)| *held != pane);
                }
                let frame = target.term.lock().frame(since);
                Ok(Response::Frame(frame))
            }
            Request::Scroll { pane, to } => {
                self.pane(pane)?.term.lock().scroll(to);
                self.broadcast(Event::PaneDirty { pane });
                Ok(Response::Ok)
            }
            Request::GetText { pane, range } => {
                text_response(self.pane(pane)?.term.lock().text(range))
            }
            Request::GetCommandOutput { pane } => {
                text_response(self.pane(pane)?.term.lock().command_output())
            }
            Request::GetCommand { pane } => text_response(self.pane(pane)?.term.lock().command()),
            Request::SendToAgent { from, what, to } => {
                self.send_to_agent(from, what, to)?;
                Ok(Response::Ok)
            }
            Request::GetTextForAgent { from, what } => {
                text_response(self.text_for_agent(from, what)?)
            }
            Request::ReplyToAgent { pane, text } => {
                self.reply_to_agent(pane, &text)?;
                Ok(Response::Ok)
            }
            Request::Recording(RecordingRequest::Start { pane }) => {
                let target = self.pane(pane)?;
                self.start_recording(&target)?;
                Ok(Response::Ok)
            }
            Request::Recording(RecordingRequest::Stop { pane }) => {
                let target = self.pane(pane)?;
                self.stop_recording(&target);
                Ok(Response::Ok)
            }
            Request::GetLink { pane, at } => {
                Ok(Response::Link(self.pane(pane)?.term.lock().link(at)))
            }
            Request::GetImage { pane, key, since } => {
                let term = &self.pane(pane)?.term;
                Ok(Response::Image(term.lock().picture(key, since)))
            }
            Request::Search {
                pane,
                pattern,
                regex,
                case,
                from,
                dir,
            } => {
                let pane = self.pane(pane)?;
                let regex = term::search::pattern(&pattern, regex, case).map_err(|reason| {
                    MuxError::InvalidArgument {
                        field: "pattern".into(),
                        reason,
                    }
                })?;
                let text = pane.term.lock().search_text();
                Ok(Response::Matches(text.find(&regex, from, dir)))
            }
            Request::ToggleQuick => {
                let mut state = self.state.lock().unwrap();
                if !state.has_gui() {
                    return Err(MuxError::Busy {
                        reason: "no null-term window is attached".into(),
                    });
                }
                state.broadcast(Event::QuickToggled);
                Ok(Response::Ok)
            }
            Request::SaveWindows { windows } => {
                self.state.lock().unwrap().windows = windows;
                Ok(Response::Ok)
            }
            Request::ExpectGui { fallback } => {
                self.state.lock().unwrap().fallback = Some(fallback);
                Ok(Response::Ok)
            }
            #[cfg(unix)]
            Request::Handoff { program } => Err(io_error(self.hand_off(&program))),
            #[cfg(not(unix))]
            Request::Handoff { .. } => Err(io_error("sessions cannot move to another program")),
            Request::CheckShutdown => {
                let panes: Vec<_> = {
                    let state = self.state.lock().unwrap();
                    if state.has_other_gui(client) {
                        return Ok(Response::Ok);
                    }
                    state.panes.values().cloned().collect()
                };
                if panes.iter().any(|pane| pane.is_busy()) {
                    return Err(MuxError::Busy {
                        reason: "a program is still running".into(),
                    });
                }
                Ok(Response::Ok)
            }
            Request::Shutdown => {
                let mut state = self.state.lock().unwrap();
                if !state.has_other_gui(client) {
                    state.stopping = true;
                    self.changed.notify_all();
                }
                Ok(Response::Ok)
            }
        }
    }

    fn open_pane(self: &Arc<Self>, new: NewPane) -> Result<PaneId, MuxError> {
        let NewPane {
            target,
            run,
            cwd,
            host,
            env,
            size,
        } = new;
        check_size(size)?;
        match target {
            SpawnTarget::NewTab { window } => {
                self.state.lock().unwrap().check_window(window)?;
            }
            SpawnTarget::Split { pane, ratio, .. } => {
                self.pane(pane)?;
                check_ratio(ratio)?;
            }
        }
        let id = self.state.lock().unwrap().next_id();
        let (origin, pty) = self.launch(id, run, cwd.clone(), host, env, size)?;
        let token = origin.token.clone();
        Pane::start(self, origin, pty, size, target, cwd.as_deref());
        self.end_starting(&token);
        Ok(id)
    }

    fn end_starting(&self, token: &str) {
        let mut state = self.state.lock().unwrap();
        state.starting.retain(|other| other != token);
        drop(state);
        self.changed.notify_all();
    }

    /// Starts the program of a pane. Its token stays in `starting` until the caller has put the
    /// pane into the state.
    fn launch(
        &self,
        id: PaneId,
        run: Run,
        cwd: Option<PathBuf>,
        host: Option<String>,
        mut env: Vec<(String, String)>,
        size: GridSize,
    ) -> Result<(pane::Origin, pty::Pty), MuxError> {
        let (path, integrates) = {
            let settings = &self.state.lock().unwrap().settings;
            (settings.shell.clone(), settings.shell_integration)
        };
        let token = new_token()?;
        env.push((ipc::PANE_ENV.into(), id.to_string()));
        env.push((ipc::TOKEN_ENV.into(), token.clone()));
        env.push((
            ipc::SOCKET_ENV.into(),
            self.socket.to_string_lossy().into_owned(),
        ));
        if cfg!(windows) {
            // WSL only passes on what this names, also to Windows programs started in it.
            let mut names = [ipc::PANE_ENV, ipc::TOKEN_ENV, ipc::SOCKET_ENV].join(":");
            if let Ok(old) = std::env::var("WSLENV") {
                names = format!("{names}:{old}");
            }
            env.push(("WSLENV".into(), names));
        }
        let origin = pane::Origin {
            id,
            token: token.clone(),
            is_shell: matches!(run, Run::Shell),
            host,
            stays: matches!(run, Run::Script(_)),
        };
        let program = match run {
            Run::Command(argv) => Program::Command(argv),
            Run::Script(script) => Program::Script { path, script },
            Run::Shell => Program::Shell {
                path,
                scripts: self.scripts.as_deref().filter(|_| integrates),
            },
        };
        self.state.lock().unwrap().starting.push(token.clone());
        match pty::spawn(program, cwd, &env, size) {
            Ok(pty) => Ok((origin, pty)),
            Err(error) => {
                self.end_starting(&token);
                Err(io_error(error))
            }
        }
    }

    /// Who an MCP bridge proves to speak for, and what is cancelled when that ends.
    fn open_mcp(&self, request: Request) -> Result<(Subject, CancellationToken), MuxError> {
        let Request::OpenMcp { token } = request else {
            return Err(MuxError::Denied {
                reason: "MCP bridges can only open MCP".into(),
            });
        };
        let state = self.state.lock().unwrap();
        // A program can get here before its pane is in the state.
        let is_starting = |state: &mut State| state.starting.contains(&token);
        let mut state = self.changed.wait_while(state, is_starting).unwrap();
        if !state.settings.mcp.enabled {
            return Err(mcp::disabled());
        }
        if let Some(pane) = state.panes.values().find(|pane| pane.token == token) {
            return Ok((Subject::Pane(pane.id), CancellationToken::new()));
        }
        // Under the state lock, so that it cannot be taken back in between.
        let name = self.pairs.open(&token, jiff::Timestamp::now());
        let name = name.map_err(io_error)?.ok_or_else(|| MuxError::Denied {
            reason: "the token belongs to no open pane and no paired client".into(),
        })?;
        let revoked = state.paired.entry(name.clone()).or_default().clone();
        Ok((Subject::Client(name), revoked))
    }

    fn pane(&self, id: PaneId) -> Result<Arc<Pane>, MuxError> {
        let state = self.state.lock().unwrap();
        state
            .panes
            .get(&id)
            .cloned()
            .ok_or(MuxError::NotFound { pane: id })
    }

    fn broadcast(&self, event: Event) {
        self.state.lock().unwrap().broadcast(event);
    }

    /// Publishes which program has a pane's terminal, if that is another one than before.
    /// `known` is the program that the last call has seen.
    fn check_process(&self, pane: &Pane, known: &mut Option<(u32, String)>) {
        let Some(name) = pane.foreground_name() else {
            return;
        };
        // The name changes too when a shell becomes the program that it starts.
        let program = pane.foreground().map(|pid| (pid, name.clone()));
        if *known != program {
            *known = program;
            let args = pane.foreground_args().unwrap_or_default();
            let agent = agent::Rules::find(&args).map(|rules| pane::Agent {
                rules,
                guess: agent::Guess::new(Instant::now()),
            });
            let is_agent = agent.is_some();
            self.update_activity(pane, |activity| activity.agent = agent);
            if is_agent {
                self.record_unasked(pane, |settings| settings.agents);
            }
        }
        // One `ssh` may directly follow another.
        let ssh = (name == "ssh").then(|| pane.foreground_args()).flatten();
        let has_hops = pane.ssh.lock().unwrap().has_hops();
        let line = has_hops.then(|| pane.term.lock().line_to_cursor());
        self.update_ssh(pane, |old| {
            old.set_args(ssh);
            if let Some(line) = line {
                old.check_prompt(&line);
            }
        });
        let old = std::mem::replace(&mut *pane.process.lock().unwrap(), name.clone());
        if old != name {
            self.broadcast(Event::ProcessChanged {
                pane: pane.id,
                name,
            });
            // Not every shell marks its prompt.
            if !pane.is_busy() {
                self.update_records(pane, agent::Records::program_ended);
            }
        }
    }

    /// Publishes where `ssh` leads from a pane, if `change` makes a difference to that.
    fn update_ssh(&self, pane: &Pane, change: impl FnOnce(&mut pane::Ssh)) {
        // Held until the event is out, so that events come in the order of the changes.
        let mut ssh = pane.ssh.lock().unwrap();
        let old = ssh.all();
        change(&mut ssh);
        let ssh = ssh.all();
        if old != ssh {
            self.broadcast(Event::SshChanged { pane: pane.id, ssh });
        }
    }

    /// Looks at the screen of the agent in a pane. Returns when to do so again without output.
    fn check_agent(&self, pane: &Pane, now: Instant) -> Option<Instant> {
        let rules = pane.activity.lock().unwrap().guessed()?.rules;
        let sign = rules.sign(&pane.term.lock().screen());
        let mut next = None;
        self.update_activity(pane, |activity| {
            if let Some(agent) = activity.guessed() {
                agent.guess.check(sign, now);
                next = agent.guess.check_at();
            }
        });
        next
    }

    fn update_records(&self, pane: &Pane, change: impl FnOnce(&mut agent::Records)) {
        self.update_activity(pane, |activity| change(&mut activity.records));
    }

    /// Types what the user entered.
    fn input(&self, pane: &Pane, data: Vec<u8>) {
        let is_busy = pane.is_busy();
        self.update_activity(pane, |activity| {
            if is_busy {
                activity.records.seen();
            } else {
                // Otherwise the results of the last program would hide the next one.
                activity.records = agent::Records::default();
            }
            if let Some(agent) = activity.guessed() {
                agent.guess.input(&data, Instant::now());
            }
        });
        pane.term.lock().note_input(&data);
        pane.write(data);
    }

    /// Publishes what the agent in a pane does, if `change` makes a difference to that.
    fn update_activity(&self, pane: &Pane, change: impl FnOnce(&mut pane::Activity)) {
        // Held until the event is out, so that events come in the order of the changes.
        let mut activity = pane.activity.lock().unwrap();
        let old = agent_status(&activity);
        change(&mut activity);
        let agent = agent_status(&activity);
        if old != agent {
            let pane = pane.id;
            self.broadcast(Event::AgentChanged { pane, agent });
        }
    }

    /// Publishes what a pane's terminal did after parsing output.
    fn pane_changed(&self, pane: &Pane, events: Vec<TermEvent>) {
        let id = pane.id;
        for event in events {
            match event {
                TermEvent::Reply(text) => pane.write(text.into_bytes()),
                TermEvent::Title(title) => {
                    let old = std::mem::replace(&mut *pane.title.lock().unwrap(), title.clone());
                    if old != title {
                        self.broadcast(Event::TitleChanged { pane: id, title });
                    }
                }
                TermEvent::Cwd(cwd) => {
                    let old = pane.cwd.lock().unwrap().replace(cwd.clone());
                    if old.as_ref() != Some(&cwd) {
                        // Not within the folder, where the user may have stopped it.
                        self.record_unasked(pane, |settings| {
                            recording::enters(settings, old.as_deref(), &cwd)
                        });
                        self.broadcast(Event::CwdChanged { pane: id, cwd });
                    }
                }
                TermEvent::Prompt => self.update_records(pane, agent::Records::program_ended),
                TermEvent::Entered { prompt, text } => {
                    self.update_ssh(pane, |ssh| ssh.enter(prompt, &text));
                }
                TermEvent::Status(report) => {
                    self.update_records(pane, |records| records.apply(report));
                }
                TermEvent::Bell => self.broadcast(Event::Bell { pane: id }),
                TermEvent::ClipboardStore(text) => {
                    self.broadcast(Event::ClipboardStore { pane: id, text });
                }
                TermEvent::CopyAsked(direction, path) => {
                    let pane = id;
                    self.broadcast(Event::CopyAsked {
                        pane,
                        direction,
                        path,
                    });
                }
                TermEvent::Notify { title, body } => {
                    let pane = id;
                    self.broadcast(Event::Notify { pane, title, body });
                }
                TermEvent::CommandFinished {
                    command,
                    exit_code,
                    duration,
                } => {
                    self.record(pane, |recording| {
                        let marked = recording.map_or(Ok(()), |to| to.command_ended(&command));
                        ((), marked)
                    });
                    self.broadcast(Event::CommandFinished {
                        pane: id,
                        command,
                        exit_code,
                        duration_ms: duration.as_millis() as u64,
                    });
                }
            }
        }
        self.broadcast(Event::PaneDirty { pane: id });
    }
}

fn agent_status(activity: &pane::Activity) -> Option<AgentStatus> {
    let status = activity.status()?;
    let state = match status.state {
        agent::State::Idle => AgentState::Idle,
        agent::State::Working => AgentState::Running,
        agent::State::Done => AgentState::Done,
        agent::State::Blocked(Some(agent::Blocked::Permission)) => AgentState::WaitingApproval,
        agent::State::Blocked(_) => AgentState::WaitingInput,
        agent::State::Error => AgentState::Error,
    };
    Some(AgentStatus {
        state,
        app: status.app,
        message: status.message,
    })
}

fn text_response(text: String) -> Result<Response, MuxError> {
    // Leaves room for the rest of the message.
    if text.len() > mux_protocol::MAX_FRAME_BYTES - 64 {
        return Err(MuxError::InvalidArgument {
            field: "range".into(),
            reason: "the text is too large to send".into(),
        });
    }
    Ok(Response::Text(text))
}

fn find_encoding(name: &str) -> Result<&'static encoding_rs::Encoding, MuxError> {
    coding::find(name).ok_or_else(|| MuxError::InvalidArgument {
        field: "encoding".into(),
        reason: format!("\"{name}\" is not one for terminals"),
    })
}

fn check_ratio(ratio: f32) -> Result<(), MuxError> {
    if ratio > 0. && ratio < 1. {
        return Ok(());
    }
    Err(MuxError::InvalidArgument {
        field: "ratio".into(),
        reason: "must be between 0 and 1".into(),
    })
}

fn check_size(size: GridSize) -> Result<(), MuxError> {
    if size.cols.max(size.rows) > MAX_GRID_SIDE {
        return Err(MuxError::InvalidArgument {
            field: "size".into(),
            reason: format!("at most {MAX_GRID_SIDE} columns and rows"),
        });
    }
    Ok(())
}

/// Nobody can guess it.
fn new_token() -> Result<String, MuxError> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(io_error)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn io_error(error: impl std::fmt::Display) -> MuxError {
    MuxError::Io {
        // The alternate form includes the causes of an anyhow error.
        message: format!("{error:#}"),
    }
}
