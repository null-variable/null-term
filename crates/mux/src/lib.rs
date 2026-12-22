//! The process that owns every session. Clients attach over a local socket.
//!
//! Lock order: never take the state lock while holding a pane's terminal lock.

mod pane;

use ipc::{Listener, Stream};
use mux_protocol::{
    ClientRole, Envelope, Event, GridSize, MIN_PROTOCOL, MuxError, PROTOCOL, PaneId, PaneInfo,
    Request, Response, read_message, write_message,
};
use pane::Pane;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::BufReader,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        mpsc::{self, Sender},
    },
    thread,
    time::Duration,
};
use term::TermEvent;

/// How long sessions survive without a GUI.
pub const REATTACH_GRACE: Duration = Duration::from_secs(60);
const MAX_GRID_SIDE: u16 = 4096;

struct Mux {
    socket: PathBuf,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    next_id: u64,
    panes: BTreeMap<PaneId, Arc<Pane>>,
    clients: HashMap<u64, Client>,
    stopping: bool,
}

impl State {
    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn has_gui(&self) -> bool {
        self.clients
            .values()
            .any(|client| client.role == ClientRole::Gui)
    }
}

struct Client {
    role: ClientRole,
    // shortcut: unbounded, so a stuck client that never reads can pile up title changes.
    // Upgrade to a bounded queue when clients other than the local GUI subscribe to events.
    outgoing: Sender<Envelope>,
    seq: u64,
    /// Events held back until the client asks for the pane's next frame.
    held: HashSet<(PaneId, Held)>,
}

#[derive(PartialEq, Eq, Hash)]
enum Held {
    Dirty,
    Bell,
}

/// Serves clients until a GUI asks for shutdown or none has been attached for `grace`.
pub fn serve(listener: Listener, socket: PathBuf, grace: Duration) {
    let mux = Arc::new(Mux {
        socket,
        state: Mutex::default(),
        changed: Condvar::new(),
    });
    let accepting = mux.clone();
    thread::spawn(move || {
        loop {
            match listener.accept() {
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
        if state.has_gui() {
            state = mux.changed.wait(state).unwrap();
            continue;
        }
        let (next, wait) = mux
            .changed
            .wait_timeout_while(state, grace, |state| !state.stopping && !state.has_gui())
            .unwrap();
        state = next;
        if wait.timed_out() {
            break;
        }
    }
    for pane in state.panes.values() {
        pane.kill();
    }
}

impl Mux {
    fn serve_client(self: Arc<Self>, stream: Stream) {
        let stream = Arc::new(stream);
        let writer = stream.clone();
        let (outgoing, messages) = mpsc::channel::<Envelope>();
        thread::spawn(move || {
            for message in messages {
                if write_message(&mut &*writer, &message).is_err() {
                    break;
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
        let client = {
            let mut state = self.state.lock().unwrap();
            let client = state.next_id();
            state.clients.insert(
                client,
                Client {
                    role,
                    outgoing: outgoing.clone(),
                    seq: 0,
                    held: HashSet::new(),
                },
            );
            client
        };
        self.changed.notify_all();
        let _ = outgoing.send(Envelope::Response {
            id,
            body: Ok(Response::Hello {
                protocol: PROTOCOL,
                min_protocol: MIN_PROTOCOL,
                app_version: env!("CARGO_PKG_VERSION").into(),
            }),
        });

        while let Ok(Envelope::Request { id, body }) = read_message(&mut reader) {
            if body == Request::Detach {
                break;
            }
            let body = self.handle(client, body);
            if outgoing.send(Envelope::Response { id, body }).is_err() {
                break;
            }
        }
        self.state.lock().unwrap().clients.remove(&client);
        self.changed.notify_all();
    }

    fn handle(self: &Arc<Self>, client: u64, request: Request) -> Result<Response, MuxError> {
        match request {
            Request::Hello { .. } | Request::Detach => Err(MuxError::InvalidArgument {
                field: "request".into(),
                reason: "only valid at the start or end of a connection".into(),
            }),
            Request::GetState => {
                let panes: Vec<_> = self.state.lock().unwrap().panes.values().cloned().collect();
                Ok(Response::State {
                    panes: panes
                        .iter()
                        .map(|pane| PaneInfo {
                            id: pane.id,
                            title: pane.title.lock().unwrap().clone(),
                            size: pane.term.lock().size(),
                        })
                        .collect(),
                })
            }
            Request::SpawnPane {
                cmd,
                cwd,
                mut env,
                size,
            } => {
                check_size(size)?;
                let id = self.state.lock().unwrap().next_id();
                env.push(("NULL_TERM_PANE_ID".into(), id.to_string()));
                env.push((
                    ipc::SOCKET_ENV.into(),
                    self.socket.to_string_lossy().into_owned(),
                ));
                let pty = pty::spawn(cmd, cwd, &env, size).map_err(io_error)?;
                Pane::start(self, id, pty, size);
                Ok(Response::Pane(id))
            }
            Request::ClosePane { pane } => {
                self.pane(pane)?.kill();
                Ok(Response::Ok)
            }
            Request::Resize { pane, size } => {
                check_size(size)?;
                self.pane(pane)?.resize(size).map_err(io_error)?;
                self.broadcast(Event::PaneDirty { pane });
                Ok(Response::Ok)
            }
            Request::Input { pane, data } => {
                self.pane(pane)?.write(data);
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
                let text = self.pane(pane)?.term.lock().text(range);
                // Leaves room for the rest of the message.
                if text.len() > mux_protocol::MAX_FRAME_BYTES - 64 {
                    return Err(MuxError::InvalidArgument {
                        field: "range".into(),
                        reason: "the text is too large to send".into(),
                    });
                }
                Ok(Response::Text(text))
            }
            Request::Shutdown => {
                let mut state = self.state.lock().unwrap();
                let other_gui = state
                    .clients
                    .iter()
                    .any(|(id, other)| *id != client && other.role == ClientRole::Gui);
                if !other_gui {
                    state.stopping = true;
                    self.changed.notify_all();
                }
                Ok(Response::Ok)
            }
        }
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
        let mut state = self.state.lock().unwrap();
        for client in state.clients.values_mut() {
            if client.role != ClientRole::Gui {
                continue;
            }
            let held = match event {
                Event::PaneDirty { pane } => Some((pane, Held::Dirty)),
                Event::Bell { pane } => Some((pane, Held::Bell)),
                _ => None,
            };
            if held.is_some_and(|held| !client.held.insert(held)) {
                continue;
            }
            client.seq += 1;
            let _ = client.outgoing.send(Envelope::Event {
                seq: client.seq,
                body: event.clone(),
            });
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
                TermEvent::Bell => self.broadcast(Event::Bell { pane: id }),
                TermEvent::ClipboardStore(text) => {
                    self.broadcast(Event::ClipboardStore { pane: id, text });
                }
            }
        }
        self.broadcast(Event::PaneDirty { pane: id });
    }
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

fn io_error(error: impl std::fmt::Display) -> MuxError {
    MuxError::Io {
        // The alternate form includes the causes of an anyhow error.
        message: format!("{error:#}"),
    }
}
