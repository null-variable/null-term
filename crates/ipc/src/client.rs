use mux_protocol::{
    ClientRole, Envelope, Event, MuxError, PROTOCOL, Request, Response, read_message, write_message,
};
use std::{
    collections::HashMap,
    io::{self, BufReader},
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
    /// `None` once the connection is gone.
    replies: Option<HashMap<u64, Reply>>,
}

pub struct Client {
    outgoing: Sender<Envelope>,
    pending: Arc<Mutex<Pending>>,
}

impl Client {
    /// Connects and says hello. `on_event` runs on the reader thread and gets `None` once, when
    /// the connection ends.
    pub fn connect(
        path: &Path,
        role: ClientRole,
        mut on_event: impl FnMut(Option<Event>) + Send + 'static,
    ) -> io::Result<Self> {
        let stream = Arc::new(crate::connect(path)?);
        let writer = stream.clone();
        let (outgoing, messages) = mpsc::channel::<Envelope>();
        let pending = Arc::new(Mutex::new(Pending {
            next_id: 0,
            replies: Some(HashMap::new()),
        }));
        thread::spawn(move || {
            for message in messages {
                if write_message(&mut &*writer, &message).is_err() {
                    break;
                }
            }
        });
        let incoming = pending.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(&*stream);
            while let Ok(message) = read_message(&mut reader) {
                match message {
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
                    Envelope::Event { body, .. } => on_event(Some(body)),
                    Envelope::Request { .. } => break,
                }
            }
            incoming.lock().unwrap().replies = None;
            on_event(None);
        });

        let client = Self { outgoing, pending };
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
        let mut pending = self.pending.lock().unwrap();
        pending.next_id += 1;
        let id = pending.next_id;
        if let Some(replies) = &mut pending.replies {
            replies.insert(id, Box::new(reply));
            // Sending under the lock keeps ids and messages in the same order.
            let _ = self.outgoing.send(Envelope::Request { id, body });
        }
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
