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

#[test]
fn a_script_in_a_pane_calls_tools() {
    let dir = std::env::temp_dir().join(format!("nt-cli-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let socket = dir.join("mux.sock");
    let listener = Listener::bind(&socket).unwrap();
    let path = socket.clone();
    thread::spawn(move || mux::serve(listener, path, Duration::from_secs(60)));
    let client = Client::connect(&socket, ClientRole::Gui, |_| {}).unwrap();

    let script = format!(
        "cd '{}'; nt='{}'
        \"$nt\" cli > tools; echo $? >> codes
        \"$nt\" cli list_panes > panes; echo $? >> codes
        \"$nt\" cli read_pane '{{\"line_count\":0}}' 2> refused; echo $? >> codes
        \"$nt\" cli list_panes '[]' 2> wrong; echo $? >> codes
        env -u {} \"$nt\" cli list_panes 2> outside; echo $? >> codes
        touch over; exec cat",
        dir.display(),
        env!("CARGO_BIN_EXE_null-term"),
        ipc::TOKEN_ENV,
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
    while !dir.join("over").exists() {
        assert!(start.elapsed() < PATIENCE, "it takes too long");
        thread::sleep(Duration::from_millis(10));
    }
    let read = |name: &str| fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(read("codes"), "0\n0\n1\n1\n1\n");
    assert!(read("tools").contains("run_command"), "{}", read("tools"));
    let panes: serde_json::Value = serde_json::from_str(&read("panes")).unwrap();
    assert_eq!(panes["panes"][0]["own"], true);
    assert!(
        read("refused").contains("line_count"),
        "{}",
        read("refused")
    );
    assert!(read("wrong").contains("JSON object"), "{}", read("wrong"));
    assert!(read("outside").contains("not in a null-term pane"));
    // It may be gone before it has answered.
    let _ = client.call(Request::Shutdown);
    fs::remove_dir_all(&dir).unwrap();
}
