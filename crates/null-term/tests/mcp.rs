#![cfg(unix)]

use ipc::{Client, Listener};
use mux_protocol::{ClientRole, GridSize, Request, SpawnTarget};
use std::{
    fs, thread,
    time::{Duration, Instant},
};

const PATIENCE: Duration = Duration::from_secs(10);

#[test]
fn a_program_in_a_pane_reaches_the_server() {
    let dir = std::env::temp_dir().join(format!("nt-relay-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("mux.sock");
    let listener = Listener::bind(&socket).unwrap();
    let path = socket.clone();
    thread::spawn(move || mux::serve(listener, path, Duration::from_secs(60)));
    let client = Client::connect(&socket, ClientRole::Gui, |_| {}).unwrap();

    let requests = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"list_panes","arguments":{}}}"#,
    ];
    fs::write(dir.join("requests"), requests.join("\n") + "\n").unwrap();
    // Its input stays open until the test ends, as an agent would keep it.
    let script = format!(
        "cd '{}' && {{ cat requests; exec sleep 30; }} | '{}' mcp > answers",
        dir.display(),
        env!("CARGO_BIN_EXE_null-term")
    );
    let request = Request::SpawnPane {
        target: SpawnTarget::NewTab { window: None },
        cmd: Some(vec!["/bin/sh".into(), "-c".into(), script]),
        cwd: None,
        cwd_from: None,
        host: None,
        env: vec![],
        size: GridSize {
            cols: 80,
            rows: 5,
            cell_px: (8, 16),
        },
    };
    client.call(request).unwrap();

    let start = Instant::now();
    loop {
        let answers = fs::read_to_string(dir.join("answers")).unwrap_or_default();
        if answers.lines().count() == 2 && answers.ends_with('\n') {
            assert!(answers.contains(r#""own":true"#), "{answers}");
            break;
        }
        assert!(start.elapsed() < PATIENCE, "only got {answers:?}");
        thread::sleep(Duration::from_millis(10));
    }
    // It may be gone before it has answered.
    let _ = client.call(Request::Shutdown);
    fs::remove_dir_all(&dir).unwrap();
}
