use mux_protocol::{
    ChatChange, ClientRole, Envelope, Event, EventKind, MuxError, PROTOCOL, PaneId, PaneInfo,
    PermissionRequest, Request, Response, Tab, Transfer, read_message, write_message,
};
use std::{
    collections::HashMap,
    io::{self, BufReader, Read, Write},
    path::Path,
    sync::{
        Arc, Mutex,
        mpsc::{self, Sender},
    },
    thread,
};

type Reply = Box<dyn FnOnce(Result<Response, MuxError>) + Send>;

struct Pending {
    next_id: u64,
    outgoing: Sender<Envelope>,
    /// `None` once the connection is gone.
    replies: Option<HashMap<u64, Reply>>,
}

impl Pending {
    fn send(&mut self, body: Request, reply: Option<Reply>) -> u64 {
        self.next_id += 1;
        let id = self.next_id;
        if let Some(replies) = &mut self.replies {
            if let Some(reply) = reply {
                replies.insert(id, reply);
            }
            // `&mut self` means the lock is held, which keeps ids and messages in the same order.
            let _ = self.outgoing.send(Envelope::Request { id, body });
        }
        id
    }
}

/// A request for the state after missed events.
struct Resync {
    id: u64,
    /// What arrived since the request. The state may be older than these.
    heard: Vec<(EventKind, Option<PaneId>)>,
    /// Those of `heard` about conversations. They build on each other, so they are repeated on top
    /// of the state.
    chats: Vec<Event>,
}

/// The events that would have led to this state.
fn events_for(
    tabs: Vec<Tab>,
    panes: Vec<PaneInfo>,
    permissions: Vec<PermissionRequest>,
    transfers: Vec<Transfer>,
) -> Vec<Event> {
    let dirty: Vec<_> = panes
        .iter()
        .map(|pane| Event::PaneDirty { pane: pane.id })
        .collect();
    let programs = panes.into_iter().flat_map(|info| {
        let (pane, title, name) = (info.id, info.title, info.process);
        let cwd = info.cwd.map(|cwd| Event::CwdChanged { pane, cwd });
        let host = info.host.map(|host| Event::HostChanged { pane, host });
        let (encoding, agent, ssh) = (info.encoding, info.agent, info.ssh);
        let file = info.recording;
        [
            Event::TitleChanged { pane, title },
            Event::ProcessChanged { pane, name },
            Event::EncodingChanged { pane, encoding },
            Event::RecordingChanged { pane, file },
            Event::AgentChanged { pane, agent },
            Event::SshChanged { pane, ssh },
        ]
        .into_iter()
        .chain(cwd)
        .chain(host)
    });
    programs
        .chain([Event::LayoutChanged { tabs }])
        .chain(dirty)
        .chain(permissions.into_iter().map(Event::PermissionRequested))
        .chain(transfers.into_iter().map(Event::TransferChanged))
        .collect()
}

/// Reads and writes the same stream from two threads.
#[derive(Clone)]
struct Shared(Arc<crate::Stream>);

impl Read for Shared {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        (&*self.0).read(buffer)
    }
}

impl Write for Shared {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        (&*self.0).write(data)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&*self.0).flush()
    }
}

pub struct Client {
    pending: Arc<Mutex<Pending>>,
}

impl Client {
    /// Connects and says hello. `on_event` runs on the reader thread and gets `None` once, when
    /// the connection ends. If events went missing, it also gets the titles, programs, layout and
    /// dirty panes of the current state as events, whatever the subscription.
    pub fn connect(
        path: &Path,
        role: ClientRole,
        on_event: impl FnMut(Option<Event>) + Send + 'static,
    ) -> io::Result<Self> {
        let stream = Shared(Arc::new(crate::connect(path)?));
        Self::over(stream.clone(), stream, role, on_event)
    }

    /// Works like `connect`, with a mux that something else leads to, such as `ssh`.
    pub fn over(
        reader: impl Read + Send + 'static,
        mut writer: impl Write + Send + 'static,
        role: ClientRole,
        mut on_event: impl FnMut(Option<Event>) + Send + 'static,
    ) -> io::Result<Self> {
        let (outgoing, messages) = mpsc::channel::<Envelope>();
        let pending = Arc::new(Mutex::new(Pending {
            next_id: 0,
            outgoing,
            replies: Some(HashMap::new()),
        }));
        thread::spawn(move || {
            for message in messages {
                if write_message(&mut writer, &message).is_err() {
                    break;
                }
            }
        });
        let incoming = pending.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            let mut last_seq = 0;
            let mut resync: Option<Resync> = None;
            while let Ok(message) = read_message(&mut reader) {
                match message {
                    Envelope::Response { id, body }
                        if resync.as_ref().is_some_and(|resync| resync.id == id) =>
                    {
                        let (heard, changes) = resync
                            .take()
                            .map(|resync| (resync.heard, resync.chats))
                            .unwrap_or_default();
                        if let Ok(Response::State {
                            tabs,
                            panes,
                            permissions,
                            transfers,
                            chats,
                            ..
                        }) = body
                        {
                            events_for(tabs, panes, permissions, transfers)
                                .into_iter()
                                .filter(|event| !heard.contains(&(event.kind(), event.pane())))
                                .chain(chats.into_iter().map(|chat| Event::ChatChanged {
                                    chat: chat.id,
                                    change: ChatChange::Opened(chat),
                                }))
                                .chain(changes)
                                .for_each(|event| on_event(Some(event)));
                        }
                    }
                    Envelope::Response { id, body } => {
                        let reply = incoming
                            .lock()
                            .unwrap()
                            .replies
                            .as_mut()
                            .and_then(|replies| replies.remove(&id));
                        if let Some(reply) = reply {
                            reply(body);
                        }
                    }
                    Envelope::Event { seq, body } => {
                        if seq != last_seq + 1 {
                            // An earlier request may have been answered before this gap.
                            let id = incoming.lock().unwrap().send(Request::GetState, None);
                            resync = Some(Resync {
                                id,
                                heard: Vec::new(),
                                chats: Vec::new(),
                            });
                        }
                        last_seq = seq;
                        if let Some(resync) = &mut resync {
                            let heard = (body.kind(), body.pane());
                            if !resync.heard.contains(&heard) {
                                resync.heard.push(heard);
                            }
                            if matches!(body, Event::ChatChanged { .. }) {
                                resync.chats.push(body.clone());
                            }
                        }
                        on_event(Some(body));
                    }
                    Envelope::Request { .. } => break,
                }
            }
            incoming.lock().unwrap().replies = None;
            on_event(None);
        });

        let client = Self { pending };
        client.call(Request::Hello {
            protocol: PROTOCOL,
            app_version: env!("CARGO_PKG_VERSION").into(),
            role,
        })?;
        Ok(client)
    }

    /// `reply` runs on the reader thread. It is dropped uncalled if the connection ends first.
    pub fn request(
        &self,
        body: Request,
        reply: impl FnOnce(Result<Response, MuxError>) + Send + 'static,
    ) {
        self.pending
            .lock()
            .unwrap()
            .send(body, Some(Box::new(reply)));
    }

    /// Blocks until the mux answers, so not for [`Request::Detach`]. Must not be called from a reply or event callback.
    pub fn call(&self, body: Request) -> io::Result<Response> {
        let (tx, rx) = mpsc::channel();
        self.request(body, move |result| {
            let _ = tx.send(result);
        });
        rx.recv()
            .map_err(|_| io::Error::from(io::ErrorKind::ConnectionAborted))?
            .map_err(io::Error::other)
    }
}

impl Drop for Client {
    /// The reader thread keeps the stream open until the mux closes its end.
    fn drop(&mut self) {
        self.request(Request::Detach, |_| {});
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Listener;
    use mux_protocol::{Chat, ChatEntry, ChatState, GridSize, SplitTree};
    use std::time::Duration;

    fn title(pane: PaneId, title: &str) -> Event {
        let title = title.into();
        Event::TitleChanged { pane, title }
    }

    #[test]
    fn missed_events_are_made_up_from_the_state() {
        let path = std::env::temp_dir().join(format!("nt-resync-{}.sock", std::process::id()));
        let listener = Listener::bind(&path).unwrap();
        let tabs = vec![Tab {
            id: 3,
            window: 4,
            layout: SplitTree::Pane(1),
            name: None,
        }];
        // The state already has the change that is heard before it.
        let chat = Chat {
            id: 7,
            name: "Test".into(),
            root: "/".into(),
            state: ChatState::Running,
            entries: vec![ChatEntry::Agent("Hello".into())],
            plan: Vec::new(),
            usage: None,
            session: None,
        };
        let change = ChatChange::Text {
            index: 0,
            start: 3,
            more: "lo".into(),
        };
        let mut repeated = chat.clone();
        repeated.apply(change.clone());
        assert_eq!(repeated, chat);
        let said = Event::ChatChanged { chat: 7, change };
        let heard = said.clone();
        let state = Response::State {
            tabs: tabs.clone(),
            windows: Vec::new(),
            permissions: Vec::new(),
            transfers: Vec::new(),
            chats: vec![chat.clone()],
            panes: [(1, "stale"), (2, "two")]
                .map(|(id, title)| PaneInfo {
                    id,
                    title: title.into(),
                    process: "sh".into(),
                    host: None,
                    ssh: Vec::new(),
                    encoding: None,
                    recording: None,
                    agent: None,
                    cwd: (id == 2).then(|| "/two".into()),
                    size: GridSize {
                        cols: 80,
                        rows: 24,
                        cell_px: (8, 16),
                    },
                })
                .into(),
        };
        let mux = thread::spawn(move || {
            let stream = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut request = || match read_message(&mut reader).unwrap() {
                Envelope::Request { id, body } => (id, body),
                other => panic!("{other:?}"),
            };
            let send = |message| write_message(&mut &stream, &message).unwrap();
            let (id, _) = request();
            let body = Ok(Response::Ok);
            send(Envelope::Response { id, body });
            for (seq, body) in [(1, title(1, "first")), (3, Event::Bell { pane: 1 })] {
                send(Envelope::Event { seq, body });
            }
            let (id, body) = request();
            assert_eq!(body, Request::GetState);
            let body = title(1, "newer");
            send(Envelope::Event { seq: 4, body });
            let body = heard;
            send(Envelope::Event { seq: 5, body });
            let body = Ok(state);
            send(Envelope::Response { id, body });
            // One gap asks once.
            assert_eq!(request().1, Request::Detach);
        });

        let (tx, events) = mpsc::channel();
        let client = Client::connect(&path, ClientRole::Gui, move |event| {
            let _ = tx.send(event);
        })
        .unwrap();
        let encoding = |pane| Event::EncodingChanged {
            pane,
            encoding: None,
        };
        let recording = |pane| Event::RecordingChanged { pane, file: None };
        let agent = |pane| Event::AgentChanged { pane, agent: None };
        let ssh = |pane| Event::SshChanged {
            pane,
            ssh: Vec::new(),
        };
        let process = |pane| Event::ProcessChanged {
            pane,
            name: "sh".into(),
        };
        for expected in [
            title(1, "first"),
            Event::Bell { pane: 1 },
            title(1, "newer"),
            said.clone(),
            process(1),
            encoding(1),
            recording(1),
            agent(1),
            ssh(1),
            title(2, "two"),
            process(2),
            encoding(2),
            recording(2),
            agent(2),
            ssh(2),
            Event::CwdChanged {
                pane: 2,
                cwd: "/two".into(),
            },
            Event::LayoutChanged { tabs },
            Event::PaneDirty { pane: 1 },
            Event::PaneDirty { pane: 2 },
            Event::ChatChanged {
                chat: 7,
                change: ChatChange::Opened(chat),
            },
            said,
        ] {
            let event = events.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(event, Some(expected));
        }
        drop(client);
        mux.join().unwrap();
    }
}
