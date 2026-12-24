//! Plays a recording with the real binary, in a pane of a real mux.
#![cfg(unix)]

use ipc::Client;
use mux_protocol::{ClientRole, GridSize, PaneId, Request, Response, SpawnTarget};
use mux_protocol::{TextPoint, TextRange};
use std::{
    fs,
    path::Path,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

const PROGRAM: &str = env!("CARGO_BIN_EXE_null-term");
const PATIENCE: Duration = Duration::from_secs(20);

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn connect(socket: &Path) -> Client {
    let start = Instant::now();
    loop {
        match Client::connect(socket, ClientRole::Gui, |_| {}) {
            Ok(client) => return client,
            Err(error) => assert!(start.elapsed() < PATIENCE, "{error}"),
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_until(what: &str, mut is_done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !is_done() {
        assert!(start.elapsed() < PATIENCE, "{what}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn screen(client: &Client, pane: PaneId) -> String {
    let range = TextRange {
        start: TextPoint { line: 0, col: 0 },
        end: TextPoint { line: 4, col: 39 },
        block: false,
    };
    match client.call(Request::GetText { pane, range }).unwrap() {
        Response::Text(text) => text,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_recording_plays_in_a_pane() {
    let name = format!("nt-play-{}", std::process::id());
    let socket = std::env::temp_dir().join(format!("{name}.sock"));
    let file = std::env::temp_dir().join(format!("{name}.cast"));
    let recording = r#"{"version":2,"width":40,"height":5}
[0.0,"o","first\r\n"]
[0.1,"m","one"]
[0.2,"o","second\r\n"]
"#;
    fs::write(&file, recording).unwrap();
    let mux = Command::new(PROGRAM)
        .arg("mux")
        .env(ipc::SOCKET_ENV, &socket)
        .spawn()
        .unwrap();
    let _mux = KillOnDrop(mux);
    let client = connect(&socket);
    let request = Request::SpawnPane {
        target: SpawnTarget::NewTab { window: None },
        cmd: Some(vec![
            PROGRAM.into(),
            "play".into(),
            file.to_str().unwrap().into(),
        ]),
        cwd: None,
        cwd_from: None,
        host: None,
        env: vec![],
        size: GridSize {
            cols: 40,
            rows: 5,
            cell_px: (8, 16),
        },
    };
    let pane = match client.call(request).unwrap() {
        Response::Pane(pane) => pane,
        other => panic!("{other:?}"),
    };
    let press = |keys: &str| {
        let data = keys.as_bytes().to_vec();
        client.call(Request::Input { pane, data }).unwrap();
    };

    wait_until("it does not play to the end", || {
        screen(&client, pane).contains("second")
    });
    press("[");
    wait_until("it does not go back to the command", || {
        let screen = screen(&client, pane);
        screen.contains("first") && !screen.contains("second")
    });
    press("/SECOND\r");
    wait_until("it does not find the text", || {
        screen(&client, pane).contains("second")
    });
    press("q");
    wait_until("it does not quit", || {
        client.call(Request::GetFrame { pane, since: 0 }).is_err()
    });
    fs::remove_file(file).unwrap();
}
