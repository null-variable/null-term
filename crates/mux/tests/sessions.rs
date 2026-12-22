#![cfg(unix)]

use ipc::{Client, Listener};
use mux_protocol::{
    ClientRole, Event, Frame, GridSize, PaneId, Request, Response, ScrollTo, TextPoint, TextRange,
};
use std::{
    io,
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const SIZE: GridSize = GridSize {
    cols: 40,
    rows: 5,
    cell_px: (8, 16),
};
const PATIENCE: Duration = Duration::from_secs(10);

fn start(name: &str, grace: Duration) -> (PathBuf, JoinHandle<()>) {
    let socket = std::env::temp_dir().join(format!("nt-{name}-{}.sock", std::process::id()));
    let listener = Listener::bind(&socket).unwrap();
    let path = socket.clone();
    (
        socket,
        thread::spawn(move || mux::serve(listener, path, grace)),
    )
}

fn attach(socket: &std::path::Path) -> (Client, Receiver<Option<Event>>) {
    let (tx, rx) = mpsc::channel();
    let client = Client::connect(socket, ClientRole::Gui, move |event| {
        let _ = tx.send(event);
    })
    .unwrap();
    (client, rx)
}

fn spawn(client: &Client, argv: &[&str]) -> PaneId {
    let request = Request::SpawnPane {
        cmd: Some(argv.iter().map(|arg| arg.to_string()).collect()),
        cwd: None,
        env: vec![],
        size: SIZE,
    };
    match client.call(request).unwrap() {
        Response::Pane(id) => id,
        other => panic!("{other:?}"),
    }
}

fn frame(client: &Client, pane: PaneId) -> Frame {
    match client.call(Request::GetFrame { pane, since: 0 }).unwrap() {
        Response::Frame(frame) => frame,
        other => panic!("{other:?}"),
    }
}

fn wait_for_text(client: &Client, pane: PaneId, wanted: &str) {
    let start = Instant::now();
    loop {
        let text: String = frame(client, pane)
            .changed
            .iter()
            .flat_map(|(_, row)| &row.runs)
            .map(|run| run.text.as_str())
            .collect();
        if text.contains(wanted) {
            return;
        }
        assert!(start.elapsed() < PATIENCE, "no {wanted:?} in {text:?}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_end(mux: JoinHandle<()>) {
    let start = Instant::now();
    while !mux.is_finished() {
        assert!(start.elapsed() < PATIENCE, "mux is still running");
        thread::sleep(Duration::from_millis(10));
    }
    mux.join().unwrap();
}

#[test]
fn session_survives_a_lost_gui_and_ends_on_shutdown() {
    let (socket, mux) = start("reattach", Duration::from_secs(60));
    let (client, _) = attach(&socket);
    let pane = spawn(&client, &["/bin/cat"]);
    client
        .call(Request::Input {
            pane,
            data: "안녕\r".into(),
        })
        .unwrap();
    wait_for_text(&client, pane, "안녕");
    drop(client);

    let (client, events) = attach(&socket);
    let Response::State { panes } = client.call(Request::GetState).unwrap() else {
        panic!("expected state");
    };
    assert_eq!(panes.iter().map(|pane| pane.id).collect::<Vec<_>>(), [pane]);
    wait_for_text(&client, pane, "안녕");

    client.call(Request::Shutdown).unwrap();
    wait_for_end(mux);
    drop(events);
}

#[test]
fn dirty_is_announced_once_until_the_next_frame() {
    let (socket, _mux) = start("dirty", Duration::from_secs(60));
    let (client, events) = attach(&socket);
    let pane = spawn(&client, &["/bin/cat"]);
    let scroll = || {
        let to = ScrollTo::Bottom;
        client.call(Request::Scroll { pane, to }).unwrap();
    };
    let dirty = || {
        events
            .try_iter()
            .filter(|event| *event == Some(Event::PaneDirty { pane }))
            .count()
    };
    scroll();
    scroll();
    assert_eq!(dirty(), 1);
    frame(&client, pane);
    scroll();
    scroll();
    assert_eq!(dirty(), 1);
}

#[test]
fn text_can_be_read_back_from_the_scrollback() {
    let (socket, _mux) = start("text", Duration::from_secs(60));
    let (client, _events) = attach(&socket);
    let script = "printf '한글 one\\n2\\n3\\n4\\n5\\n6\\nend'; exec cat";
    let pane = spawn(&client, &["/bin/sh", "-c", script]);
    wait_for_text(&client, pane, "end");
    assert_eq!(frame(&client, pane).scroll.history, 2);
    let range = TextRange {
        start: TextPoint { line: 0, col: 0 },
        end: TextPoint { line: 2, col: 0 },
        block: false,
    };
    let response = client.call(Request::GetText { pane, range }).unwrap();
    assert_eq!(response, Response::Text("한글 one\n2\n3".into()));
}

#[test]
fn exit_code_is_reported_and_the_pane_is_gone() {
    let (socket, _mux) = start("exit", Duration::from_secs(60));
    let (client, events) = attach(&socket);
    let pane = spawn(&client, &["/bin/sh", "-c", "exit 7"]);
    loop {
        if let Some(Event::Exited { pane: id, code }) = events.recv_timeout(PATIENCE).unwrap() {
            assert_eq!((id, code), (pane, 7));
            break;
        }
    }
    assert!(client.call(Request::GetFrame { pane, since: 0 }).is_err());
}

#[test]
fn abandoned_mux_stops_and_only_one_owns_a_socket() {
    let (socket, mux) = start("grace", Duration::from_millis(300));
    let second = Listener::bind(&socket).err().map(|error| error.kind());
    assert_eq!(second, Some(io::ErrorKind::AddrInUse));
    let (client, _events) = attach(&socket);
    thread::sleep(Duration::from_millis(600));
    assert!(!mux.is_finished());
    drop(client);
    wait_for_end(mux);
}
