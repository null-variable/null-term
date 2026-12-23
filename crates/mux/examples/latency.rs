//! Measures what the mux adds between a key and the frame showing it (part of T2 and T4).
//! Drawing is not included. Unix only: `cargo run --release -p mux --example latency`

use ipc::{Client, Listener};
use mux_protocol::{
    ClientRole, Event, EventKind, GridSize, PaneFilter, PaneId, Request, Response, SpawnTarget,
};
use std::{
    io::{Read, Write},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

const KEYS: usize = 1000;
const TIMEOUT: Duration = Duration::from_secs(10);
/// Lets every thread go back to sleep, as between real key presses.
const PAUSE: Duration = Duration::from_millis(5);
const SIZE: GridSize = GridSize {
    cols: 119,
    rows: 38,
    cell_px: (8, 16),
};
const ECHO: &str = "stty raw -echo; exec cat";
/// One process writes both, because output of two would mix inside the echoed sequence.
const ECHO_IN_FLOOD: &str = r#"stty raw -echo; exec perl -e '
    sub put { my $n = 0; while ($n < length $_[0]) { $n += syswrite(STDOUT, $_[0], 4096, $n) || exit } }
    while (1) {
        my $ready = "";
        vec($ready, 0, 1) = 1;
        if (select($ready, undef, undef, 0) > 0) { sysread(STDIN, $keys, 4096) || exit; put($keys) }
        put("y\r\n" x 340);
    }'"#;

fn main() {
    direct();

    let socket = std::env::temp_dir().join(format!("nt-latency-{}.sock", std::process::id()));
    let listener = Listener::bind(&socket).unwrap();
    let path = socket.clone();
    let mux = thread::spawn(move || mux::serve(listener, path, TIMEOUT));
    let (sender, events) = mpsc::channel();
    let client = Client::connect(&socket, ClientRole::Gui, move |event| {
        let _ = sender.send(event);
    })
    .unwrap();
    client
        .call(Request::Subscribe {
            panes: PaneFilter::All,
            events: EventKind::ALL.to_vec(),
        })
        .unwrap();
    through_mux(&client, &events);
    in_flood(&client, &events);
    client.call(Request::Shutdown).unwrap();
    mux.join().unwrap();
}

fn shell(script: &str) -> Vec<String> {
    ["/bin/sh", "-c", script].map(String::from).to_vec()
}

fn direct() {
    let mut pty = pty::spawn(pty::Program::Command(shell(ECHO)), None, &[], SIZE).unwrap();
    thread::sleep(Duration::from_secs(1));
    report("pty only", || {
        pty.writer.write_all(b"x").unwrap();
        pty.writer.flush().unwrap();
        pty.reader.read_exact(&mut [0]).unwrap();
    });
    let _ = pty.child.kill();
}

fn through_mux(client: &Client, events: &Receiver<Option<Event>>) {
    let pane = spawn(client, ECHO);
    let (mut version, _) = frame(client, pane, 0);
    report("mux, idle", || {
        input(client, pane, b"x".to_vec());
        loop {
            wait_for(events, |event| *event == Event::PaneDirty { pane });
            let (next, changed) = frame(client, pane, version);
            version = next;
            if changed {
                break;
            }
        }
    });
    let panes = vec![pane];
    client
        .call(Request::ClosePanes { panes, force: true })
        .unwrap();
}

/// The echo is a title change, because text would be lost among the other output.
fn in_flood(client: &Client, events: &Receiver<Option<Event>>) {
    let pane = spawn(client, ECHO_IN_FLOOD);
    let (mut version, _) = frame(client, pane, 0);
    let mut key = 0;
    report("mux, output flood", || {
        key += 1;
        let title = format!("key {key}");
        input(client, pane, format!("\x1b]0;{title}\x07").into_bytes());
        wait_for(
            events,
            |event| matches!(event, Event::TitleChanged { title: seen, .. } if *seen == title),
        );
        (version, _) = frame(client, pane, version);
    });
    let panes = vec![pane];
    client
        .call(Request::ClosePanes { panes, force: true })
        .unwrap();
}

fn spawn(client: &Client, script: &str) -> PaneId {
    let request = Request::SpawnPane {
        target: SpawnTarget::NewTab { window: None },
        cmd: Some(shell(script)),
        cwd: None,
        cwd_from: None,
        host: None,
        env: Vec::new(),
        size: SIZE,
    };
    let Response::Pane(pane) = client.call(request).unwrap() else {
        panic!("expected a pane");
    };
    thread::sleep(Duration::from_secs(1));
    pane
}

fn input(client: &Client, pane: PaneId, data: Vec<u8>) {
    client.request(Request::Input { pane, data }, |_| {});
}

fn frame(client: &Client, pane: PaneId, since: u64) -> (u64, bool) {
    match client.call(Request::GetFrame { pane, since }).unwrap() {
        Response::Frame(frame) => (frame.version, !frame.changed.is_empty()),
        other => panic!("expected a frame, got {other:?}"),
    }
}

fn wait_for(events: &Receiver<Option<Event>>, wanted: impl Fn(&Event) -> bool) {
    loop {
        let event = events.recv_timeout(TIMEOUT).expect("no event arrived");
        if wanted(&event.expect("the mux closed the connection")) {
            return;
        }
    }
}

fn report(name: &str, mut key: impl FnMut()) {
    let mut times: Vec<_> = (0..KEYS)
        .map(|_| {
            thread::sleep(PAUSE);
            let start = Instant::now();
            key();
            start.elapsed()
        })
        .collect();
    times.sort();
    let at = |percent: usize| times[KEYS * percent / 100].as_secs_f64() * 1000.;
    println!("{name:<18} p50 {:.3} ms  p99 {:.3} ms", at(50), at(99));
}
