use crate::Mux;
use mux_protocol::{Event, GridSize, PaneId};
use pty::{Child, ChildKiller, MasterPty, Pty};
use std::{
    fmt::Display,
    io::{ErrorKind, Read, Write},
    sync::{
        Arc, Mutex, Weak,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::Instant,
};
use term::{FairMutex, Terminal};

const READ_BUFFER: usize = 64 * 1024;

pub struct Pane {
    pub id: PaneId,
    pub term: FairMutex<Terminal>,
    pub title: Mutex<String>,
    input: Sender<Vec<u8>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

impl Pane {
    pub fn start(mux: &Arc<Mux>, id: PaneId, pty: Pty, size: GridSize) {
        let (input, queued) = mpsc::channel();
        let pane = Arc::new(Self {
            id,
            term: FairMutex::new(Terminal::new(size)),
            title: Mutex::default(),
            input,
            master: Mutex::new(pty.master),
            killer: Mutex::new(pty.child.clone_killer()),
        });
        mux.state.lock().unwrap().panes.insert(id, pane.clone());

        // Threads hold weak references: the mux state alone decides how long a pane lives.
        let weak = Arc::downgrade(&pane);
        let (reader, writer, child) = (pty.reader, pty.writer, pty.child);
        thread::spawn(move || write_loop(writer, queued));
        thread::spawn({
            let mux = mux.clone();
            move || read_loop(&mux, &weak, reader)
        });
        thread::spawn({
            let mux = mux.clone();
            move || wait_for_exit(&mux, id, child)
        });
    }

    pub fn write(&self, data: Vec<u8>) {
        let _ = self.input.send(data);
    }

    pub fn resize(&self, size: GridSize) -> Result<(), impl Display> {
        self.term.lock().resize(size);
        pty::resize(&**self.master.lock().unwrap(), size)
    }

    pub fn kill(&self) {
        // Fails only when the program has already exited.
        let _ = self.killer.lock().unwrap().kill();
    }
}

fn write_loop(mut writer: Box<dyn Write + Send>, queued: Receiver<Vec<u8>>) {
    for data in queued {
        if writer
            .write_all(&data)
            .and_then(|()| writer.flush())
            .is_err()
        {
            break;
        }
    }
}

fn read_loop(mux: &Arc<Mux>, pane: &Weak<Pane>, mut reader: Box<dyn Read + Send>) {
    let mut buffer = vec![0; READ_BUFFER];
    let mut sync_timer: Option<thread::JoinHandle<()>> = None;
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let Some(pane) = pane.upgrade() else { break };
        let (events, deadline) = {
            let mut term = pane.term.lock();
            (term.advance(&buffer[..read]), term.sync_deadline())
        };
        mux.pane_changed(&pane, events);
        if let Some(deadline) = deadline
            && sync_timer.as_ref().is_none_or(|timer| timer.is_finished())
        {
            let (mux, pane) = (mux.clone(), Arc::downgrade(&pane));
            sync_timer = Some(thread::spawn(move || end_sync_at(&mux, &pane, deadline)));
        }
    }
}

/// Shows a synchronized update whose end never came. The deadline moves when a new update starts.
fn end_sync_at(mux: &Mux, pane: &Weak<Pane>, mut deadline: Instant) {
    loop {
        thread::sleep(deadline.saturating_duration_since(Instant::now()));
        let Some(pane) = pane.upgrade() else { return };
        let events = {
            let mut term = pane.term.lock();
            match term.sync_deadline() {
                None => return,
                Some(next) if next > Instant::now() => {
                    deadline = next;
                    continue;
                }
                Some(_) => term.end_sync(),
            }
        };
        mux.pane_changed(&pane, events);
        return;
    }
}

fn wait_for_exit(mux: &Mux, id: PaneId, mut child: Box<dyn Child + Send + Sync>) {
    let code = child.wait().map_or(1, |status| status.exit_code());
    let pane = mux.state.lock().unwrap().panes.remove(&id);
    drop(pane);
    mux.broadcast(Event::Exited { pane: id, code });
}
