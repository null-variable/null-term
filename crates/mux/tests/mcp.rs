#![cfg(unix)]

use ipc::{Client, Listener, Stream, open_mcp};
use mux_protocol::{
    AgentState, ClientRole, Envelope, Event, EventKind, GridSize, MuxError, PROTOCOL, PaneFilter,
    PaneId, Request, Response, SpawnTarget, read_message, write_message,
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

const PATIENCE: Duration = Duration::from_secs(10);

fn start(name: &str) -> (PathBuf, Client, Receiver<Option<Event>>) {
    let socket = std::env::temp_dir().join(format!("nt-mcp-{name}-{}.sock", std::process::id()));
    let listener = Listener::bind(&socket).unwrap();
    let path = socket.clone();
    thread::spawn(move || mux::serve(listener, path, Duration::from_secs(60)));
    let (tx, events) = mpsc::channel();
    let client = Client::connect(&socket, ClientRole::Gui, move |event| {
        let _ = tx.send(event);
    })
    .unwrap();
    client
        .call(Request::Subscribe {
            panes: PaneFilter::All,
            events: EventKind::ALL.to_vec(),
        })
        .unwrap();
    (socket, client, events)
}

/// Runs a script in a new pane that first leaves its token in a file.
fn spawn(client: &Client, socket: &Path, script: &str) -> (PaneId, String) {
    let file = socket.with_extension("token");
    let _ = std::fs::remove_file(&file);
    let script = format!(
        "printf %s \"$NULL_TERM_PANE_TOKEN\" > '{0}.new'; mv '{0}.new' '{0}'; {script}",
        file.display()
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
    let Response::Pane(pane) = client.call(request).unwrap() else {
        panic!("expected a pane");
    };
    let start = Instant::now();
    loop {
        if let Ok(token) = std::fs::read_to_string(&file) {
            let _ = std::fs::remove_file(&file);
            return (pane, token);
        }
        assert!(start.elapsed() < PATIENCE, "the pane left no token");
        thread::sleep(Duration::from_millis(10));
    }
}

struct Agent {
    stream: BufReader<Stream>,
    next_id: u64,
}

impl Agent {
    fn connect(socket: &Path, token: &str) -> Self {
        let stream = BufReader::new(open_mcp(socket, token.into()).unwrap());
        let mut agent = Self { stream, next_id: 0 };
        let hello = agent.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" },
            }),
        );
        assert_eq!(hello["result"]["serverInfo"]["name"], "null-term");
        agent.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        agent
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stream.get_mut(), "{message}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let mut line = String::new();
        self.stream.read_line(&mut line).unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(answer["id"], id);
        answer
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Result<Value, String> {
        let params = json!({ "name": tool, "arguments": arguments });
        let result = self.request("tools/call", params)["result"].take();
        match result["isError"].as_bool() {
            Some(true) => Err(result["content"][0]["text"].as_str().unwrap().into()),
            _ => Ok(result["structuredContent"].clone()),
        }
    }

    fn wait_for_text(&mut self, wanted: &str) -> String {
        let start = Instant::now();
        loop {
            let text = self.call("read_pane", json!({})).unwrap()["text"].to_string();
            if text.contains(wanted) {
                return text;
            }
            assert!(start.elapsed() < PATIENCE, "no {wanted:?} in {text:?}");
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn wait_for(events: &Receiver<Option<Event>>, wanted: impl Fn(&Event) -> bool) {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = events.recv_timeout(left).expect("the event did not come");
        if wanted(&event.expect("the connection ended")) {
            return;
        }
    }
}

#[test]
fn only_the_token_of_an_open_pane_opens_mcp() {
    let (socket, client, events) = start("token");
    let (pane, token) = spawn(&client, &socket, "exec cat");
    for wrong in ["", "0", &token[1..]] {
        let error = open_mcp(&socket, wrong.into()).unwrap_err();
        assert!(error.to_string().contains("denied"), "{error}");
    }

    let mut agent = Agent::connect(&socket, &token);
    let panes = vec![pane];
    client
        .call(Request::ClosePanes { panes, force: true })
        .unwrap();
    wait_for(
        &events,
        |event| matches!(event, Event::Exited { pane: ended, .. } if *ended == pane),
    );
    assert!(open_mcp(&socket, token).is_err());
    assert!(agent.call("list_panes", json!({})).is_err());
}

#[test]
fn bridges_can_make_no_other_requests() {
    let (socket, client, _events) = start("bridge");
    let mut stream = UnixStream::connect(&socket).unwrap();
    stream.set_read_timeout(Some(PATIENCE)).unwrap();
    let hello = Request::Hello {
        protocol: PROTOCOL,
        app_version: "0".into(),
        role: ClientRole::McpBridge,
    };
    for (id, body) in [(1, hello), (2, Request::GetState)] {
        write_message(&mut stream, &Envelope::Request { id, body }).unwrap();
    }
    read_message(&mut stream).unwrap();
    assert!(matches!(
        read_message(&mut stream).unwrap(),
        Envelope::Response {
            body: Err(MuxError::Denied { .. }),
            ..
        }
    ));
    assert!(read_message(&mut stream).is_err());

    let token = String::new();
    assert!(client.call(Request::OpenMcp { token }).is_err());
}

#[test]
fn agents_read_only_their_own_pane() {
    let (socket, client, _events) = start("read");
    let (other, _) = spawn(&client, &socket, "exec cat");
    let script = "seq 1 20; echo API_TOKEN=hunter2; echo ready; exec cat";
    let (own, token) = spawn(&client, &socket, script);
    let mut agent = Agent::connect(&socket, &token);

    let tools = agent.request("tools/list", json!({}));
    let names: Vec<_> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["list_panes", "read_pane", "set_status", "notify"]);

    let text = agent.wait_for_text("ready");
    assert!(text.contains("API_TOKEN=[masked]"), "{text}");
    let lines = json!({ "start_line": 1, "line_count": 2 });
    assert_eq!(agent.call("read_pane", lines).unwrap()["text"], "2\n3");

    let error = agent.call("read_pane", json!({ "pane": other }));
    assert!(error.unwrap_err().contains("denied"));
    for wrong in [json!({ "line_count": 0 }), json!({ "unknown": 1 })] {
        assert!(agent.call("read_pane", wrong).is_err());
    }

    let panes = agent.call("list_panes", json!({})).unwrap();
    let panes = panes["panes"].as_array().unwrap();
    let owned: Vec<_> = panes
        .iter()
        .map(|pane| (&pane["pane"], &pane["own"]))
        .collect();
    assert_eq!(
        owned,
        [(&json!(other), &json!(false)), (&json!(own), &json!(true))]
    );
}

#[test]
fn passwords_being_typed_keep_the_pane_closed() {
    let (socket, client, _events) = start("password");
    let (_, token) = spawn(&client, &socket, "stty -echo; exec cat");
    let mut agent = Agent::connect(&socket, &token);
    let start = Instant::now();
    loop {
        match agent.call("read_pane", json!({})) {
            Err(error) => {
                assert!(error.contains("password"), "{error}");
                return;
            }
            Ok(_) => assert!(start.elapsed() < PATIENCE, "the pane stays open"),
        }
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn agents_tell_the_user_what_they_do() {
    let (socket, client, events) = start("tell");
    let (own, token) = spawn(&client, &socket, "exec cat");
    let mut agent = Agent::connect(&socket, &token);

    let status = json!({ "state": "waiting_input", "message": "Which\n\u{202e}one?" });
    agent.call("set_status", status).unwrap();
    wait_for(&events, |event| {
        matches!(event, Event::AgentChanged { pane, agent: Some(status) }
            if *pane == own
                && status.state == AgentState::WaitingInput
                && status.message == "Which one?")
    });
    agent
        .call("set_status", json!({ "state": "clear" }))
        .unwrap();
    wait_for(&events, |event| {
        matches!(event, Event::AgentChanged { agent: None, .. })
    });

    let message = json!({ "title": "Build", "body": "It is\x1b done" });
    agent.call("notify", message).unwrap();
    wait_for(&events, |event| {
        matches!(event, Event::Notify { pane, title, body }
            if *pane == own && title == "Build" && body == "It is done")
    });
    assert!(
        agent
            .call("set_status", json!({ "state": "asleep" }))
            .is_err()
    );
    assert!(agent.call("run_everything", json!({})).is_err());
}
