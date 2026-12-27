//! Reaches a mux through `null-term mux --stdio`, as `ssh` does on a host.
#![cfg(unix)]

use ipc::Client;
use mux_protocol::{
    ClientRole, GridSize, PaneId, Request, Response, SpawnTarget, TextPoint, TextRange,
};
use std::{
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const PATIENCE: Duration = Duration::from_secs(20);

fn attach(socket: &Path) -> (Client, Child) {
    let mut relay = Command::new(env!("CARGO_BIN_EXE_null-term"))
        .args(["mux", "--stdio"])
        .env(ipc::SOCKET_ENV, socket)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let (output, input) = (relay.stdout.take().unwrap(), relay.stdin.take().unwrap());
    let client = Client::over(output, input, ClientRole::Gui, |_| {}).unwrap();
    (client, relay)
}

fn wait_for_text(client: &Client, pane: PaneId, wanted: &str) {
    let range = TextRange {
        start: TextPoint { line: 0, col: 0 },
        end: TextPoint { line: 4, col: 39 },
        block: false,
    };
    let start = Instant::now();
    loop {
        let Response::Text(text) = client.call(Request::GetText { pane, range }).unwrap() else {
            panic!("expected text");
        };
        if text.contains(wanted) {
            return;
        }
        assert!(start.elapsed() < PATIENCE, "no {wanted:?} in {text:?}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn sessions_outlive_the_connection() {
    let name = format!("nt-remote-{}.sock", std::process::id());
    let socket = std::env::temp_dir().join(name);
    // Nothing runs there yet, so this starts the mux.
    let (client, mut relay) = attach(&socket);
    let script = "echo ready; read line; echo \"got $line\"; exec cat";
    let request = Request::SpawnPane {
        target: SpawnTarget::NewTab { window: None },
        cmd: Some(vec!["/bin/sh".into(), "-c".into(), script.into()]),
        cwd: None,
        cwd_from: None,
        host: None,
        env: Vec::new(),
        size: GridSize {
            cols: 40,
            rows: 5,
            cell_px: (8, 16),
        },
    };
    let Response::Pane(pane) = client.call(request).unwrap() else {
        panic!("expected a pane");
    };
    wait_for_text(&client, pane, "ready");

    relay.kill().unwrap();
    relay.wait().unwrap();
    assert!(client.call(Request::GetState).is_err());

    let (client, mut relay) = attach(&socket);
    let data = b"again\r".to_vec();
    client.call(Request::Input { pane, data }).unwrap();
    wait_for_text(&client, pane, "got again");

    // The relay ends with the mux, which may be gone before it has answered.
    let _ = client.call(Request::Shutdown);
    assert!(relay.wait().unwrap().success());
}
