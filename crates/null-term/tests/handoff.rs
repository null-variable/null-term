//! Replaces the program of a running mux, with the real binary on both sides.
#![cfg(unix)]

use ipc::Client;
use mux_protocol::{
    ClientRole, GridSize, PaneId, RecordingRequest, Request, Response, SpawnTarget, TextPoint,
    TextRange,
};
use rustix::process::{Pid, test_kill_process};
use std::{
    fs,
    io::ErrorKind,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

const PROGRAM: &str = env!("CARGO_BIN_EXE_null-term");
const PATIENCE: Duration = Duration::from_secs(20);
const LINES: usize = 6000;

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

/// Everything in the scrollback and on the screen.
fn text(client: &Client, pane: PaneId) -> String {
    let history = match client.call(Request::GetFrame { pane, since: 0 }).unwrap() {
        Response::Frame(frame) => frame.scroll.history,
        other => panic!("{other:?}"),
    };
    let range = TextRange {
        start: TextPoint { line: 0, col: 0 },
        end: TextPoint {
            line: history + 4,
            col: 39,
        },
        block: false,
    };
    match client.call(Request::GetText { pane, range }).unwrap() {
        Response::Text(text) => text,
        other => panic!("{other:?}"),
    }
}

fn wait_for(client: &Client, pane: PaneId, wanted: &str) -> String {
    let start = Instant::now();
    loop {
        let text = text(client, pane);
        if text.contains(wanted) {
            return text;
        }
        assert!(start.elapsed() < PATIENCE, "no {wanted:?}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn hand_off(client: &Client, program: &str) -> ErrorKind {
    let program = program.into();
    let result = client.call(Request::Handoff { program });
    result.unwrap_err().kind()
}

#[test]
fn sessions_go_on_in_another_program() {
    let socket = std::env::temp_dir().join(format!("nt-handoff-{}.sock", std::process::id()));
    let mux = Command::new(PROGRAM)
        .arg("mux")
        .env(ipc::SOCKET_ENV, &socket)
        .spawn()
        .unwrap();
    let mut mux = KillOnDrop(mux);
    let mut client = connect(&socket);

    // Pauses now and then, so that it is still printing during the handoffs.
    let script = format!(
        "trap '' HUP; printf '\\033]7501;state=working:app=demo\\007'; echo pid-$$-; i=0; while [ $i -lt {LINES} ]; do i=$((i+1)); echo line-$i-; \
         [ $((i%50)) = 0 ] && sleep 0.02; done; echo printed; \
         read x; echo got-$x-$$-; stty -echo -icanon; printf '\\033]11;?\\007'; \
         head -c 24 | tr '\\033\\007' 'E.'; stty sane; exec cat"
    );
    let request = Request::SpawnPane {
        target: SpawnTarget::NewTab { window: None },
        cmd: Some(vec!["/bin/sh".into(), "-c".into(), script]),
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
    wait_for(&client, pane, "line-100-");
    let colors = mux_protocol::ThemeColors {
        indexed: vec![[0; 3]; 256],
        foreground: [0xff; 3],
        background: [0x11, 0x22, 0x33],
        cursor: [0xff; 3],
    };
    client
        .call(Request::SetColors { pane: None, colors })
        .unwrap();
    let start = RecordingRequest::Start { pane };
    client.call(Request::Recording(start)).unwrap();

    // The mux stays as it is, on the same connection, if the program is missing or refuses.
    assert_eq!(
        hand_off(&client, "/nonexistent/null-term"),
        ErrorKind::Other
    );
    assert_eq!(hand_off(&client, "false"), ErrorKind::Other);

    // Like an AppImage, whose mount is served by a process that inherits what is open.
    let wrapper = socket.with_extension("sh");
    let script =
        format!("#!/bin/sh\nsleep 60 < /dev/null > /dev/null 2>&1 &\nexec '{PROGRAM}' \"$@\"\n");
    fs::write(&wrapper, script).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o700)).unwrap();

    // The second one checks that what was taken over can be handed on.
    for _ in 0..2 {
        let program = wrapper.to_str().unwrap();
        assert_eq!(hand_off(&client, program), ErrorKind::ConnectionAborted);
        client = connect(&socket);
        assert!(!text(&client, pane).contains("printed"), "was too slow");
    }

    let Response::State { panes, .. } = client.call(Request::GetState).unwrap() else {
        panic!("expected the state");
    };
    let agent = panes[0].agent.as_ref().expect("the status is lost");
    assert_eq!(agent.app.as_deref(), Some("demo"));
    let printed = wait_for(&client, pane, "printed");
    let mut lines = printed.lines();
    let pid = lines.next().unwrap().strip_prefix("pid-").unwrap();
    let expected: Vec<_> = (1..=LINES).map(|i| format!("line-{i}-")).collect();
    let found: Vec<_> = lines.take(LINES).collect();
    assert!(found == expected, "output was lost or repeated");

    let file = panes[0].recording.as_ref().expect("the recording ended");
    let recording = fs::read_to_string(file).unwrap();
    let recorded: String = recording
        .lines()
        .skip(1)
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|entry| entry[1] == "o")
        .map(|entry| entry[2].as_str().unwrap().to_owned())
        .collect();
    // The first ones may be cut where the recording started.
    let numbers: Vec<usize> = recorded
        .split("line-")
        .skip(10)
        .map(|rest| rest.split('-').next().unwrap().parse().unwrap())
        .collect();
    let expected: Vec<_> = (numbers[0]..=LINES).collect();
    assert!(numbers == expected, "the recording lost or repeated output");
    fs::remove_dir_all(file.parent().unwrap()).unwrap();

    let data = b"hello\r".to_vec();
    client.call(Request::Input { pane, data }).unwrap();
    wait_for(&client, pane, &format!("got-hello-{pid}"));
    wait_for(&client, pane, "rgb:1111/2222/3333");

    // Still the same process, and it still ends when asked to.
    assert!(mux.0.try_wait().unwrap().is_none());
    // It may be gone before it has answered.
    let _ = client.call(Request::Shutdown);
    let start = Instant::now();
    while mux.0.try_wait().unwrap().is_none() {
        assert!(start.elapsed() < PATIENCE, "the mux did not end");
        thread::sleep(Duration::from_millis(10));
    }
    fs::remove_file(&wrapper).unwrap();

    // It ignores the hangup, so it ends only once nobody has its terminal open.
    let pid = Pid::from_raw(pid.trim_end_matches('-').parse().unwrap()).unwrap();
    while test_kill_process(pid).is_ok() {
        assert!(start.elapsed() < PATIENCE, "the terminal is still open");
        thread::sleep(Duration::from_millis(10));
    }
}
