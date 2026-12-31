#![cfg(unix)]

use ipc::{Client, Listener, Stream, open_mcp};
use mux_protocol::{
    AgentState, ClientRole, Decision, DecisionSource, Envelope, Event, EventKind, GridSize,
    McpPolicies, McpSettings, MuxError, PROTOCOL, PaneFilter, PaneId, PermissionRequest, Policy,
    Request, Response, SpawnTarget, Subject, read_message, write_message,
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
fn agents_read_their_own_pane_unasked() {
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
    assert_eq!(
        names,
        [
            "list_panes",
            "read_pane",
            "get_command_blocks",
            "wait_for",
            "run_command",
            "create_pane",
            "create_worktree",
            "send_input",
            "close_pane",
            "set_status",
            "notify"
        ]
    );

    let text = agent.wait_for_text("ready");
    assert!(text.contains("API_TOKEN=[masked]"), "{text}");
    let lines = json!({ "start_line": 1, "line_count": 2 });
    assert_eq!(agent.call("read_pane", lines).unwrap()["text"], "2\n3");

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
fn resources_are_read_like_with_the_tools() {
    let (socket, client, events) = start("resources");
    let script = r#"printf '\033]133;A\007$ x\n\033]133;C\007API_TOKEN=hunter2\n\033]133;D;3\007'; exec cat"#;
    let (own, token) = spawn(&client, &socket, script);
    let (other, _) = spawn(&client, &socket, "echo other; exec cat");
    let mut agent = Agent::connect(&socket, &token);
    agent.wait_for_text("API_TOKEN");
    let screen = |pane| format!("null-term://pane/{pane}/screen");

    let list = agent.request("resources/list", json!({}));
    let uris: Vec<_> = list["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .map(|resource| resource["uri"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(uris, [screen(own), screen(other)]);

    let read = agent.request("resources/read", json!({ "uri": screen(own) }));
    let text = read["result"]["contents"][0]["text"].as_str().unwrap();
    assert!(text.contains("API_TOKEN=[masked]"), "{text}");
    let block = format!("null-term://pane/{own}/blocks/1");
    let read = agent.request("resources/read", json!({ "uri": block }));
    let text = read["result"]["contents"][0]["text"].as_str().unwrap();
    let block: Value = serde_json::from_str(text).unwrap();
    assert_eq!(block["exit_code"], 3);
    assert_eq!(block["output"], "API_TOKEN=[masked]");

    for wrong in [
        screen(999),
        format!("null-term://pane/{own}/blocks/99"),
        format!("null-term://pane/{own}/other"),
        "file:///etc/passwd".into(),
    ] {
        let read = agent.request("resources/read", json!({ "uri": wrong }));
        assert!(read["error"].is_object(), "{wrong}");
        let watch = agent.request("resources/subscribe", json!({ "uri": wrong }));
        assert!(wrong.contains("/blocks/") || watch["error"].is_object());
    }

    // The user is asked for other panes.
    agent.next_id += 1;
    let (id, params) = (agent.next_id, json!({ "uri": screen(other) }));
    let read = json!({ "jsonrpc": "2.0", "id": id, "method": "resources/read", "params": params });
    agent.send(read);
    let request = next_request(&events);
    assert_eq!(request.pane, Some(other));
    let (id, decision) = (request.id, Decision::Deny);
    client
        .call(Request::DecidePermission {
            id,
            decision,
            source: DecisionSource::App,
        })
        .unwrap();
    let mut line = String::new();
    agent.stream.read_line(&mut line).unwrap();
    assert!(line.contains("did not allow"), "{line}");

    let watch = agent.request("resources/subscribe", json!({ "uri": screen(other) }));
    assert!(watch["error"].is_null(), "{watch}");
    let (pane, data) = (other, "typed".into());
    client.call(Request::Input { pane, data }).unwrap();
    line.clear();
    agent.stream.read_line(&mut line).unwrap();
    let changed: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(changed["method"], "notifications/resources/updated");
    assert_eq!(changed["params"]["uri"], screen(other));
}

#[test]
fn agents_get_worktrees_once_the_user_allows_it() {
    let dir = std::env::temp_dir().join(format!("nt-mcp-tree-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("repo")).unwrap();
    let dir = dir.canonicalize().unwrap();
    let repo = dir.join("repo");
    let commit = "-c user.name=a -c user.email=a@b -c commit.gpgsign=false \
                  commit -q --allow-empty -m first";
    for arguments in ["init -q", commit] {
        let mut git = std::process::Command::new("git");
        git.current_dir(&repo).args(arguments.split_whitespace());
        assert!(git.status().unwrap().success());
    }
    let (socket, client, events) = start("tree");
    let (own, token) = spawn(&client, &socket, "exec cat");
    let mut agent = Agent::connect(&socket, &token);
    let decide = |id, decision| {
        client.call(Request::DecidePermission {
            id,
            decision,
            source: DecisionSource::App,
        })
    };

    for wrong in [
        json!({ "branch": "a b", "cwd": repo }),
        json!({ "branch": "a", "cwd": "/" }),
        json!({ "branch": "a", "cwd": repo, "command": "" }),
    ] {
        let result = agent.call("create_worktree", wrong.clone());
        assert!(result.is_err(), "{wrong}");
    }
    assert!(waiting(&client).is_empty());

    let path = dir.join("repo-worktrees/feat-x");
    let wanted = json!({ "branch": "feat/x", "cwd": repo, "command": "git branch; exec cat" });
    agent.start("create_worktree", wanted.clone());
    let request = next_request(&events);
    assert_eq!(request.pane, Some(own));
    let detail = format!(
        "Create the branch feat/x from {}\nIn {}\nThen run:\ngit branch; exec cat",
        repo.display(),
        path.display()
    );
    assert_eq!(request.detail, detail);
    decide(request.id, Decision::Deny).unwrap();
    assert!(agent.result().is_err());
    assert!(!path.exists());

    agent.start("create_worktree", wanted);
    decide(next_request(&events).id, Decision::AllowOnce).unwrap();
    let result = agent.result().unwrap();
    assert_eq!(result["path"], json!(path));
    assert_eq!(result["branch"], "feat/x");
    assert!(path.join(".git").exists());
    let pane = result["pane"].as_u64().unwrap();
    let wait = json!({ "pane": pane, "output": r"\* feat/x" });
    agent.start("wait_for", wait);
    decide(next_request(&events).id, Decision::AllowOnce).unwrap();
    agent.result().unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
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

fn configure(client: &Client, mcp: McpSettings) {
    client
        .call(Request::Configure {
            shell: None,
            scrollback: 100,
            shell_integration: false,
            encoding: "UTF-8".into(),
            mcp,
            recording: Default::default(),
            keep_alive: false,
            restore_scrollback: true,
            parallel_transfers: 3,
        })
        .unwrap();
}

fn next_request(events: &Receiver<Option<Event>>) -> PermissionRequest {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = events.recv_timeout(left).expect("nobody asked");
        if let Some(Event::PermissionRequested(request)) = event {
            return request;
        }
    }
}

fn wait_for_end(events: &Receiver<Option<Event>>, request: &PermissionRequest) {
    wait_for(
        events,
        |event| matches!(event, Event::PermissionResolved { id, .. } if *id == request.id),
    );
}

fn waiting(client: &Client) -> Vec<PermissionRequest> {
    match client.call(Request::GetState).unwrap() {
        Response::State { permissions, .. } => permissions,
        other => panic!("{other:?}"),
    }
}

impl Agent {
    /// Asks for text without waiting for it.
    fn start_reading(&mut self, arguments: Value) {
        self.start("read_pane", arguments);
    }

    fn start(&mut self, tool: &str, arguments: Value) {
        self.next_id += 1;
        let params = json!({ "name": tool, "arguments": arguments });
        self.send(json!({
            "jsonrpc": "2.0", "id": self.next_id, "method": "tools/call", "params": params,
        }));
    }

    /// The text of the next answer, whichever call it is for.
    fn answer(&mut self) -> Result<String, String> {
        let result = self.result()?;
        Ok(result["text"].as_str().unwrap().into())
    }

    fn result(&mut self) -> Result<Value, String> {
        let mut line = String::new();
        self.stream.read_line(&mut line).unwrap();
        let answer: Value = serde_json::from_str(&line).unwrap();
        let result = &answer["result"];
        match result["isError"].as_bool() {
            Some(true) => Err(result["content"][0]["text"].as_str().unwrap().into()),
            _ => Ok(result["structuredContent"].clone()),
        }
    }
}

#[test]
fn the_user_decides_who_reads_other_panes() {
    let (socket, client, events) = start("decide");
    let (other, token) = spawn(&client, &socket, "echo hello; exec cat");
    Agent::connect(&socket, &token).wait_for_text("hello");
    let (own, token) = spawn(&client, &socket, "exec cat");
    let mut agent = Agent::connect(&socket, &token);
    let decide = |id, decision| {
        client.call(Request::DecidePermission {
            id,
            decision,
            source: DecisionSource::App,
        })
    };

    agent.start_reading(json!({ "pane": other }));
    let request = next_request(&events);
    assert_eq!(
        (request.pane, &request.from),
        (Some(other), &Subject::Pane(own))
    );
    assert_eq!(request.tool, "read_pane");
    assert!((1..=600_000).contains(&request.remaining_ms));
    let ids: Vec<_> = waiting(&client).iter().map(|request| request.id).collect();
    assert_eq!(ids, [request.id]);

    let cli = Client::connect(&socket, ClientRole::Cli, |_| {}).unwrap();
    let (id, decision) = (request.id, Decision::AllowOnce);
    assert!(
        cli.call(Request::DecidePermission {
            id,
            decision,
            source: DecisionSource::App
        })
        .is_err()
    );

    decide(id, Decision::Deny).unwrap();
    assert!(agent.answer().unwrap_err().contains("denied"));
    wait_for_end(&events, &request);
    assert!(decide(id, Decision::AllowOnce).is_err());

    for decision in [Decision::AllowOnce, Decision::AllowSession] {
        agent.start_reading(json!({ "pane": other }));
        decide(next_request(&events).id, decision).unwrap();
        assert!(agent.answer().unwrap().contains("hello"));
    }
    assert!(agent.call("read_pane", json!({ "pane": other })).is_ok());

    // It was for that connection only.
    let mut agent = Agent::connect(&socket, &token);
    agent.start_reading(json!({ "pane": other }));
    next_request(&events);
}

#[test]
fn requests_end_with_whoever_they_are_about() {
    let (socket, client, events) = start("end");
    let (other, _) = spawn(&client, &socket, "exec cat");
    let (_, token) = spawn(&client, &socket, "exec cat");

    let mut agent = Agent::connect(&socket, &token);
    agent.start_reading(json!({ "pane": other }));
    let request = next_request(&events);
    let start = Instant::now();
    drop(agent);
    wait_for_end(&events, &request);
    assert!(start.elapsed() < Duration::from_secs(3), "the card stays");
    assert!(waiting(&client).is_empty());

    let mut agent = Agent::connect(&socket, &token);
    agent.start_reading(json!({ "pane": other }));
    let request = next_request(&events);
    let panes = vec![other];
    client
        .call(Request::ClosePanes { panes, force: true })
        .unwrap();
    wait_for_end(&events, &request);
    assert!(agent.answer().unwrap_err().contains("not found"));
}

#[test]
fn the_same_request_is_asked_once_and_floods_are_refused() {
    let (socket, client, events) = start("flood");
    let (other, _) = spawn(&client, &socket, "exec cat");
    let (_, token) = spawn(&client, &socket, "exec cat");
    let mut agent = Agent::connect(&socket, &token);

    for _ in 0..2 {
        agent.start_reading(json!({ "pane": other, "line_count": 1 }));
    }
    for count in 2..=9 {
        agent.start_reading(json!({ "pane": other, "line_count": count }));
    }
    assert!(agent.answer().unwrap_err().contains("busy"));
    let requests = waiting(&client);
    assert_eq!(requests.len(), 8);
    let shared = requests
        .iter()
        .find(|request| request.detail.contains(" 1 "));
    let (id, decision) = (shared.unwrap().id, Decision::AllowOnce);
    client
        .call(Request::DecidePermission {
            id,
            decision,
            source: DecisionSource::App,
        })
        .unwrap();
    for _ in 0..2 {
        agent.answer().unwrap();
    }
    assert_eq!(waiting(&client).len(), 7);
    drop(events);
}

#[test]
fn settings_decide_without_the_user() {
    let (socket, client, events) = start("policy");
    let (other, _) = spawn(&client, &socket, "exec cat");
    let (_, token) = spawn(&client, &socket, "exec cat");
    let mut agent = Agent::connect(&socket, &token);
    let settings = McpSettings::default();
    let read = json!({ "pane": other });

    let set = |policies| {
        configure(
            &client,
            McpSettings {
                policies,
                ..settings
            },
        );
    };
    // Each kind only follows its own policy.
    let mut policies = McpPolicies::all(Policy::Deny);
    policies.read = Policy::Allow;
    set(policies);
    agent.call("read_pane", read.clone()).unwrap();
    let command = json!({ "command": "true", "cwd": "/" });
    let input = json!({ "pane": other, "text": "a" });
    for (tool, arguments) in [
        ("run_command", command.clone()),
        ("send_input", input.clone()),
        ("create_pane", json!({ "cwd": "/" })),
    ] {
        let error = agent.call(tool, arguments).unwrap_err();
        assert!(error.contains("settings"), "{tool}: {error}");
    }
    let mut policies = McpPolicies::all(Policy::Allow);
    policies.read = Policy::Deny;
    set(policies);
    assert!(agent.call("read_pane", read.clone()).is_err());
    agent.call("read_pane", json!({})).unwrap();
    agent.call("send_input", input.clone()).unwrap();
    agent.call("get_command_blocks", read.clone()).unwrap();
    agent.call("run_command", command.clone()).unwrap();

    let refused = |agent: &mut Agent, tool: &str, arguments| {
        let error = agent.call(tool, arguments).unwrap_err();
        assert!(error.contains("settings"), "{tool}: {error}");
    };
    // Reading commands, opening and closing are apart from their neighbours.
    let mut policies = McpPolicies::all(Policy::Allow);
    policies.history = Policy::Deny;
    policies.run_in_panes = Policy::Deny;
    policies.close = Policy::Deny;
    policies.harmful = Policy::Deny;
    set(policies);
    agent.call("read_pane", read.clone()).unwrap();
    refused(&mut agent, "get_command_blocks", read.clone());
    let opened = agent.call("create_pane", json!({ "cwd": "/" })).unwrap();
    let opened = json!({ "pane": opened["pane"] });
    refused(&mut agent, "close_pane", opened.clone());
    // Harmful commands never run, although others do.
    agent.call("run_command", command).unwrap();
    let harmful = json!({ "command": "rm -rf /nt-nothing", "cwd": "/" });
    refused(&mut agent, "run_command", harmful);
    let harmful = json!({ "pane": other, "text": "sudo true" });
    refused(&mut agent, "send_input", harmful);
    policies.open = Policy::Deny;
    policies.close = Policy::Allow;
    set(policies);
    refused(&mut agent, "create_pane", json!({ "cwd": "/" }));
    agent.call("close_pane", opened).unwrap();

    let approval_timeout_s = 1;
    configure(
        &client,
        McpSettings {
            approval_timeout_s,
            ..settings
        },
    );
    let error = agent.call("read_pane", read.clone()).unwrap_err();
    assert!(error.contains("timed out"), "{error}");
    wait_for_end(&events, &next_request(&events));

    configure(&client, settings);
    agent.start_reading(read);
    let request = next_request(&events);
    let enabled = false;
    configure(
        &client,
        McpSettings {
            enabled,
            ..settings
        },
    );
    wait_for_end(&events, &request);
    assert!(agent.answer().unwrap_err().contains("turned off"));
    assert!(agent.call("list_panes", json!({})).is_err());
    assert!(open_mcp(&socket, token).is_err());
}

#[test]
fn agents_control_the_panes_they_open() {
    let (socket, client, events) = start("control");
    let configure = |policy| {
        let mcp = McpSettings {
            policies: McpPolicies::all(policy),
            ..McpSettings::default()
        };
        client
            .call(Request::Configure {
                shell: Some("/bin/sh".into()),
                scrollback: 100,
                shell_integration: false,
                encoding: "UTF-8".into(),
                mcp,
                recording: Default::default(),
                keep_alive: false,
                restore_scrollback: true,
                parallel_transfers: 3,
            })
            .unwrap();
    };
    configure(Policy::Ask);
    let (other, _) = spawn(&client, &socket, "exec cat");
    let (own, token) = spawn(&client, &socket, "exec cat");
    let mut agent = Agent::connect(&socket, &token);
    let decide = |id, decision| {
        client.call(Request::DecidePermission {
            id,
            decision,
            source: DecisionSource::App,
        })
    };

    agent.start("create_pane", json!({ "place": "right", "cwd": "/" }));
    let request = next_request(&events);
    assert_eq!(
        (request.pane, &request.from),
        (Some(own), &Subject::Pane(own))
    );
    assert_eq!(request.detail, "Open a shell to the right\nIn /");
    decide(request.id, Decision::AllowOnce).unwrap();
    let pane = agent.result().unwrap()["pane"].as_u64().unwrap();
    let panes = agent.call("list_panes", json!({})).unwrap();
    let tab = |id: PaneId| {
        let mut panes = panes["panes"].as_array().unwrap().iter();
        panes.find(|pane| pane["pane"] == id).unwrap()["tab"].clone()
    };
    assert_eq!(tab(pane), tab(own));
    assert_ne!(tab(pane), tab(other));

    for wrong in [
        json!({ "pane": pane }),
        json!({ "pane": pane, "text": "a\u{1b}b" }),
        json!({ "pane": pane, "keys": ["f99"] }),
        json!({ "pane": 999, "text": "a" }),
    ] {
        assert!(agent.call("send_input", wrong.clone()).is_err(), "{wrong}");
    }
    assert!(agent.call("close_pane", json!({ "pane": other })).is_err());
    assert!(waiting(&client).is_empty());

    let input = json!({ "pane": pane, "text": "echo a$((1+1))b; pwd", "keys": ["enter"] });
    agent.start("send_input", input);
    let request = next_request(&events);
    assert_eq!(request.pane, Some(pane));
    assert_eq!(
        request.detail,
        "Press enter after typing:\necho a$((1+1))b; pwd"
    );
    decide(request.id, Decision::AllowSession).unwrap();
    agent.result().unwrap();
    // The session does not cover what can do much harm.
    let risky = json!({ "pane": pane, "text": "rm -rf /nonexistent/x" });
    agent.start("send_input", risky);
    let request = next_request(&events);
    assert!(!request.can_remember);
    decide(request.id, Decision::Deny).unwrap();
    assert!(agent.result().is_err());

    configure(Policy::Allow);
    let mut wait_for_text = |wanted: &str| {
        let start = Instant::now();
        loop {
            let read = agent.call("read_pane", json!({ "pane": pane })).unwrap();
            if read["text"].as_str().unwrap().contains(wanted) {
                return;
            }
            assert!(start.elapsed() < PATIENCE, "no {wanted:?} in {read}");
            thread::sleep(Duration::from_millis(10));
        }
    };
    wait_for_text("a2b\n/\n");
    let secret = json!({
        "pane": pane, "text": "stty -echo; echo hid$((1+1))den; read x", "keys": ["enter"],
    });
    agent.call("send_input", secret).unwrap();
    let start = Instant::now();
    while agent
        .call("send_input", json!({ "pane": pane, "keys": ["up"] }))
        .is_ok()
    {
        assert!(start.elapsed() < PATIENCE, "typed into a password");
        thread::sleep(Duration::from_millis(10));
    }

    agent.call("close_pane", json!({ "pane": pane })).unwrap();
    wait_for(
        &events,
        |event| matches!(event, Event::Exited { pane: ended, .. } if *ended == pane),
    );
}

#[test]
fn agents_follow_what_happens_in_panes() {
    let (socket, client, events) = start("watch");
    // Marks a command like a shell with integration, which ends once a line is typed.
    let script = r"printf '\033]133;A\007$ make\n\033]133;C;cmdline_url=make\007API_TOKEN=hunter2\n'; \
        read x; printf '\033]133;D;2\007\033]133;A\007$ '; exec cat";
    let (own, token) = spawn(&client, &socket, script);
    let script = r"printf '\033]133;A\007$ x\n\033]133;C;cmdline_url=private\007ready\n\033]133;D;5\007'; \
        exec cat";
    let (other, _) = spawn(&client, &socket, script);
    let mut agent = Agent::connect(&socket, &token);
    agent.wait_for_text("API_TOKEN");

    for wrong in [
        json!({ "output": "(" }),
        json!({ "output": "" }),
        json!({ "output": "a", "command_after": 0 }),
        json!({ "agent_states": ["asleep"] }),
        json!({ "agent_states": [] }),
        json!({ "timeout_ms": 0 }),
        json!({ "pane": 999 }),
    ] {
        assert!(agent.call("wait_for", wrong.clone()).is_err(), "{wrong}");
    }

    let list = agent.call("get_command_blocks", json!({})).unwrap();
    let command = &list["commands"][0];
    assert_eq!(command["text"], "make");
    assert_eq!(command["running"], true);
    let number = command["command"].as_u64().unwrap();
    let short = json!({ "command_after": number - 1, "timeout_ms": 200 });
    assert_eq!(agent.call("wait_for", short).unwrap()["reason"], "timeout");

    agent.start("wait_for", json!({ "command_after": number - 1 }));
    let data = b"\r".to_vec();
    client.call(Request::Input { pane: own, data }).unwrap();
    let result = agent.result().unwrap();
    assert_eq!(result["reason"], "command");
    assert_eq!(result["exit_code"], 2);
    let block = agent
        .call("get_command_blocks", json!({ "command": number }))
        .unwrap();
    let output = block["output"].as_str().unwrap();
    assert!(output.starts_with("API_TOKEN="), "{output}");
    assert!(!output.contains("hunter2"), "{output}");
    let unknown = json!({ "command": number + 9 });
    assert!(agent.call("get_command_blocks", unknown).is_err());

    // A pattern cannot find out a secret.
    let secret = json!({ "output": "hunter", "timeout_ms": 200 });
    assert_eq!(agent.call("wait_for", secret).unwrap()["reason"], "timeout");
    agent.start("wait_for", json!({ "output": "la+ter" }));
    let data = b"laater\r".to_vec();
    client.call(Request::Input { pane: own, data }).unwrap();
    assert_eq!(agent.result().unwrap()["match"], "laater");

    agent
        .call("set_status", json!({ "state": "done" }))
        .unwrap();
    let done = json!({ "agent_states": ["error", "done"] });
    assert_eq!(agent.call("wait_for", done).unwrap()["state"], "done");
    assert!(waiting(&client).is_empty());

    // Tells that a command of another pane ended, but not which.
    let ended = json!({ "pane": other, "command_after": 0 });
    let result = agent.call("wait_for", ended).unwrap();
    assert_eq!(result["exit_code"], 5);
    assert!(!result.to_string().contains("private"), "{result}");
    assert!(waiting(&client).is_empty());

    // Other panes are up to the user.
    for (tool, arguments) in [
        ("get_command_blocks", json!({ "pane": other })),
        ("wait_for", json!({ "pane": other, "output": "ready" })),
    ] {
        agent.start(tool, arguments);
        let request = next_request(&events);
        assert_eq!(
            (request.pane, &request.from),
            (Some(other), &Subject::Pane(own))
        );
        let (id, decision) = (request.id, Decision::Deny);
        client
            .call(Request::DecidePermission {
                id,
                decision,
                source: DecisionSource::App,
            })
            .unwrap();
        assert!(agent.result().unwrap_err().contains("denied"), "{tool}");
    }
}

#[test]
fn an_agent_waits_for_the_first_of_several() {
    let (socket, client, events) = start("several");
    let (_, token) = spawn(&client, &socket, "exec cat");
    let (first, first_token) = spawn(&client, &socket, "exec cat");
    let (second, second_token) = spawn(&client, &socket, "exec cat");
    let mut parent = Agent::connect(&socket, &token);
    let mut children = [first_token, second_token].map(|token| Agent::connect(&socket, &token));
    for child in &mut children {
        child
            .call("set_status", json!({ "state": "running" }))
            .unwrap();
    }

    let both = json!([first, second]);
    for wrong in [
        json!({ "panes": [] }),
        json!({ "panes": [first, 999] }),
        json!({ "panes": both, "pane": first }),
        json!({ "panes": both, "output": "a" }),
        json!({ "panes": both, "command_after": 0 }),
    ] {
        assert!(parent.call("wait_for", wrong.clone()).is_err(), "{wrong}");
    }

    let done = json!({ "panes": both, "agent_states": ["done"], "timeout_ms": 200 });
    let result = parent.call("wait_for", done).unwrap();
    assert_eq!(result, json!({ "panes": both, "reason": "timeout" }));

    let done = json!({ "panes": both, "agent_states": ["done"] });
    parent.start("wait_for", done);
    children[1]
        .call("set_status", json!({ "state": "done" }))
        .unwrap();
    let result = parent.result().unwrap();
    assert_eq!(
        result,
        json!({ "pane": second, "reason": "agent_state", "state": "done" })
    );

    // Only states were told, so there was nothing to ask the user.
    assert!(waiting(&client).is_empty());
    drop(events);
}

#[test]
fn commands_run_in_an_open_shell() {
    let (socket, client, events) = start("open");
    let shell = r#"code=0; while :; do printf '\033]133;D;%s\007\033]133;A\007$ ' $code; \
        IFS= read -r line || exit; printf '\033]133;C\007'; (eval "$line"); code=$?; done"#
        .replace("\\\n", "");
    let (shell, _) = spawn(&client, &socket, &shell);
    let (own, token) = spawn(&client, &socket, "exec cat");
    let mut agent = Agent::connect(&socket, &token);
    let press = |keys: &str| {
        let (pane, data) = (shell, keys.into());
        client.call(Request::Input { pane, data }).unwrap();
    };
    let decide = |id, decision| {
        client.call(Request::DecidePermission {
            id,
            decision,
            source: DecisionSource::App,
        })
    };
    let run = |command: &str| json!({ "command": command, "pane": shell });
    // The first call may come before the prompt.
    let begin = |agent: &mut Agent| {
        let start = Instant::now();
        loop {
            agent.start("run_command", run("echo hi; exit 3"));
            thread::sleep(Duration::from_millis(50));
            if let Some(request) = waiting(&client).pop() {
                return request;
            }
            assert!(agent.result().unwrap_err().contains("busy"));
            assert!(start.elapsed() < PATIENCE, "the prompt did not come");
        }
    };

    let request = begin(&mut agent);
    assert_eq!(request.pane, Some(shell));
    assert!(request.detail.ends_with("\necho hi; exit 3"));
    decide(request.id, Decision::AllowSession).unwrap();
    let result = agent.result().unwrap();
    assert_eq!(result["completion"], "osc133");
    assert_eq!(result["exit_code"], 3);
    assert_eq!(result["running"], false);
    assert_eq!(result["output"], "hi");

    // Would change the command, or go to another program.
    press("echo ");
    let error = agent.call("run_command", run("true")).unwrap_err();
    assert!(error.contains("busy"), "{error}");
    press("\r");
    let wrong = json!({ "command": "true", "pane": own });
    let error = agent.call("run_command", wrong).unwrap_err();
    assert!(error.contains("busy"), "{error}");
    for wrong in ["true\ntrue", "echo !!", "^a^b"] {
        let error = agent.call("run_command", run(wrong)).unwrap_err();
        assert!(error.contains("invalid command"), "{error}");
    }

    let start = Instant::now();
    let slow = json!({ "command": "echo a; sleep 1; exit 4", "pane": shell, "timeout_ms": 300 });
    let result = loop {
        match agent.call("run_command", slow.clone()) {
            Ok(result) => break result,
            Err(error) => assert!(start.elapsed() < PATIENCE, "{error}"),
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(result["completion"], "timeout");
    assert_eq!(result["running"], true);
    assert_eq!(result["output"], "a");
    let after = result["command"].as_u64().unwrap() - 1;
    let end = json!({ "pane": shell, "command_after": after });
    assert_eq!(agent.call("wait_for", end).unwrap()["exit_code"], 4);
    drop(events);
}

#[test]
fn calls_leave_a_record() {
    use std::os::unix::fs::PermissionsExt;

    let (socket, client, events) = start("audit");
    let log = socket.with_extension("audit.log");
    let _ = std::fs::remove_file(&log);
    let (own, token) = spawn(&client, &socket, "exec cat");
    let mut agent = Agent::connect(&socket, &token);
    agent.call("list_panes", json!({})).unwrap();
    let command = json!({ "command": "API_TOKEN=hunter2 true", "cwd": "/" });
    agent.start("run_command", command.clone());
    let (id, decision) = (next_request(&events).id, Decision::Deny);
    client
        .call(Request::DecidePermission {
            id,
            decision,
            source: DecisionSource::Notification,
        })
        .unwrap();
    agent.result().unwrap_err();
    agent.start("run_command", command);
    next_request(&events);
    drop(agent);

    let start = Instant::now();
    let text = loop {
        let text = std::fs::read_to_string(&log).unwrap();
        if text.lines().count() == 3 {
            break text;
        }
        assert!(start.elapsed() < PATIENCE, "{text}");
        thread::sleep(Duration::from_millis(10));
    };
    assert!(!text.contains("hunter2"), "{text}");
    let entries: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let expected = [
        ("list_panes", "allow", "default"),
        ("run_command", "deny", "notification"),
        ("run_command", "deny", "cancelled"),
    ];
    for (entry, (tool, decision, source)) in entries.iter().zip(expected) {
        assert_eq!(entry["from"], own);
        assert_eq!(entry["tool"], tool);
        assert_eq!(entry["decision"], decision);
        assert_eq!(entry["source"], source);
    }
    let mode = std::fs::metadata(&log).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    std::fs::remove_file(log).unwrap();
}

#[test]
fn commands_run_in_a_shell_without_integration() {
    let (socket, client, events) = start("marker");
    client
        .call(Request::Configure {
            shell: Some("/bin/sh".into()),
            scrollback: 100,
            shell_integration: false,
            encoding: "UTF-8".into(),
            mcp: McpSettings::default(),
            recording: Default::default(),
            keep_alive: false,
            restore_scrollback: true,
            parallel_transfers: 3,
        })
        .unwrap();
    let request = Request::SpawnPane {
        target: SpawnTarget::NewTab { window: None },
        cmd: None,
        cwd: None,
        cwd_from: None,
        host: None,
        env: vec![],
        size: GridSize {
            cols: 80,
            rows: 24,
            cell_px: (8, 16),
        },
    };
    let Response::Pane(shell) = client.call(request).unwrap() else {
        panic!("expected a pane");
    };
    let (_, token) = spawn(&client, &socket, "exec cat");
    let mut agent = Agent::connect(&socket, &token);
    let press = |keys: &str| {
        let (pane, data) = (shell, keys.into());
        client.call(Request::Input { pane, data }).unwrap();
    };
    // The prompt may still be to come.
    let run = |agent: &mut Agent, command: &str, timeout: u64| {
        let start = Instant::now();
        loop {
            let arguments = json!({ "command": command, "pane": shell, "timeout_ms": timeout });
            match agent.call("run_command", arguments) {
                Err(error) if error.contains("busy") && start.elapsed() < PATIENCE => {
                    thread::sleep(Duration::from_millis(50));
                }
                result => return result.unwrap(),
            }
        }
    };

    let start = Instant::now();
    let request = loop {
        let arguments = json!({ "command": "echo hi; (exit 3)", "pane": shell });
        agent.start("run_command", arguments);
        thread::sleep(Duration::from_millis(50));
        if let Some(request) = waiting(&client).pop() {
            break request;
        }
        assert!(agent.result().unwrap_err().contains("busy"));
        assert!(start.elapsed() < PATIENCE, "the prompt did not come");
    };
    // The user sees the command, and not what is typed around it.
    assert!(request.detail.ends_with("\necho hi; (exit 3)"));
    let (id, decision) = (request.id, Decision::AllowSession);
    client
        .call(Request::DecidePermission {
            id,
            decision,
            source: DecisionSource::App,
        })
        .unwrap();
    let result = agent.result().unwrap();
    assert_eq!(result["completion"], "marker");
    assert_eq!(result["exit_code"], 3);
    assert_eq!(result["output"], "hi");

    let result = run(&mut agent, "echo 'it''s' # done", 5000);
    assert_eq!(
        (&result["exit_code"], &result["output"]),
        (&json!(0), &json!("its"))
    );

    // What the user runs in between is not taken for output.
    press("echo mine\r");
    let result = run(&mut agent, "echo again", 5000);
    assert_eq!(result["completion"], "marker");
    assert_eq!(result["output"], "again");

    let result = run(&mut agent, "sleep 60", 500);
    assert_eq!(result["completion"], "timeout");
    assert_eq!(result["running"], true);
    let arguments = json!({ "command": "true", "pane": shell });
    let error = agent.call("run_command", arguments).unwrap_err();
    assert!(error.contains("busy"), "{error}");
    press("\x03");
    let result = run(&mut agent, "echo after", 5000);
    assert_eq!(result["completion"], "marker");
    assert_eq!(result["output"], "after");
    drop(events);
}

#[test]
fn silence_ends_commands_of_unknown_programs() {
    let (socket, client, events) = start("idle");
    // Like a host: nothing tells what reads the lines.
    let script = r#"while :; do printf 'db> '; IFS= read -r line || exit; eval "$line"; done"#;
    let (shell, _) = spawn(&client, &socket, script);
    let (_, token) = spawn(&client, &socket, "exec cat");
    let mut agent = Agent::connect(&socket, &token);
    let run = |agent: &mut Agent, command: &str| {
        let start = Instant::now();
        let request = loop {
            let arguments = json!({ "command": command, "pane": shell, "idle_ms": 700 });
            agent.start("run_command", arguments);
            thread::sleep(Duration::from_millis(50));
            if let Some(request) = waiting(&client).pop() {
                break request;
            }
            assert!(agent.result().unwrap_err().contains("busy"));
            assert!(start.elapsed() < PATIENCE, "the prompt did not come");
        };
        // The user has to allow each one.
        assert!(!request.can_remember);
        assert!(request.detail.ends_with(&format!("\n{command}")));
        let (id, decision) = (request.id, Decision::AllowOnce);
        client
            .call(Request::DecidePermission {
                id,
                decision,
                source: DecisionSource::App,
            })
            .unwrap();
        agent.result().unwrap()
    };

    let result = run(&mut agent, "echo one; echo two; false");
    assert_eq!(result["completion"], "idle");
    assert_eq!(result["exit_code"], json!(null));
    assert_eq!(result["running"], json!(null));
    assert_eq!(result["output"], "one\ntwo");
    assert_eq!(result["prompt"], "db>");

    // Nothing is behind the cursor while it sleeps, so this is not the end.
    let result = run(&mut agent, "echo a; sleep 2; echo b");
    assert_eq!(result["completion"], "idle");
    assert_eq!(result["output"], "a\nb");

    let result = run(&mut agent, "printf 'Password: '; read -r x");
    assert_eq!(result["completion"], "needs_input");
    assert_eq!(result["prompt"], "Password:");
    thread::sleep(Duration::from_millis(700));
    let arguments = json!({ "command": "true", "pane": shell });
    let error = agent.call("run_command", arguments).unwrap_err();
    assert!(error.contains("password"), "{error}");
    drop(events);
}

#[test]
fn commands_run_in_a_tab_that_stays() {
    let (socket, client, events) = start("run");
    client
        .call(Request::Configure {
            shell: Some("/bin/sh".into()),
            scrollback: 100,
            shell_integration: false,
            encoding: "UTF-8".into(),
            mcp: McpSettings::default(),
            recording: Default::default(),
            keep_alive: false,
            restore_scrollback: true,
            parallel_transfers: 3,
        })
        .unwrap();
    let (own, token) = spawn(&client, &socket, "exec cat");
    let mut agent = Agent::connect(&socket, &token);
    let decide = |id, decision| {
        client.call(Request::DecidePermission {
            id,
            decision,
            source: DecisionSource::App,
        })
    };

    for wrong in [
        json!({ "command": "true" }),
        json!({ "command": "true", "cwd": "tmp" }),
        json!({ "command": "true", "cwd": "/nonexistent" }),
        json!({ "command": " ", "cwd": "/" }),
        json!({ "command": "true\u{202e}", "cwd": "/" }),
        json!({ "command": "true", "cwd": "/", "timeout_ms": 0 }),
    ] {
        assert!(agent.call("run_command", wrong.clone()).is_err(), "{wrong}");
    }
    assert!(waiting(&client).is_empty());

    let command = "pwd; echo one; exit 3";
    agent.start("run_command", json!({ "command": command, "cwd": "/" }));
    let request = next_request(&events);
    assert_eq!(
        (request.pane, &request.from),
        (Some(own), &Subject::Pane(own))
    );
    assert_eq!(request.detail, format!("In /\n{command}"));
    decide(request.id, Decision::Deny).unwrap();
    assert!(agent.result().unwrap_err().contains("denied"));

    agent.start("run_command", json!({ "command": command, "cwd": "/" }));
    decide(next_request(&events).id, Decision::AllowSession).unwrap();
    let result = agent.result().unwrap();
    assert_eq!(result["completion"], "process_exit");
    assert_eq!(result["exit_code"], 3);
    assert_eq!(result["running"], false);
    assert_eq!(result["output"], "/\none");
    let pane = result["pane"].as_u64().unwrap();
    let panes = agent.call("list_panes", json!({})).unwrap();
    let windows: Vec<_> = panes["panes"].as_array().unwrap().iter().collect();
    assert_eq!(windows.len(), 2);
    assert_eq!(windows[0]["window"], windows[1]["window"]);
    let data = b"x".to_vec();
    client.call(Request::Input { pane, data }).unwrap();
    wait_for(
        &events,
        |event| matches!(event, Event::Exited { pane: ended, code: 3 } if *ended == pane),
    );

    // Allowed for the session.
    let slow = json!({ "command": "echo begin; sleep 60", "cwd": "/", "timeout_ms": 1500 });
    let result = agent.call("run_command", slow).unwrap();
    assert_eq!(result["completion"], "timeout");
    assert_eq!(result["running"], true);
    assert_eq!(result["exit_code"], Value::Null);
    assert_eq!(result["output"], "begin");

    let brief = json!({ "command": "sleep 1; exit 4", "cwd": "/", "timeout_ms": 100 });
    let result = agent.call("run_command", brief).unwrap();
    assert_eq!(result["completion"], "timeout");
    let end = agent
        .call("wait_for", json!({ "pane": result["pane"] }))
        .unwrap();
    assert_eq!(end["reason"], "process_exit");
    assert_eq!(end["exit_code"], 4);

    let secret = json!({ "command": "printf 'Code: '; stty -echo; read x", "cwd": "/" });
    let result = agent.call("run_command", secret).unwrap();
    assert_eq!(result["completion"], "needs_input");
    assert_eq!(result["prompt"], "Code:");

    // That does not cover what can do much harm.
    let risky = json!({ "command": "rm -rf /nonexistent/x", "cwd": "/" });
    agent.start("run_command", risky);
    let (id, can_remember) = {
        let request = next_request(&events);
        (request.id, request.can_remember)
    };
    assert!(!can_remember);
    assert!(decide(id, Decision::AllowSession).is_err());
    decide(id, Decision::AllowOnce).unwrap();
    assert_eq!(agent.result().unwrap()["exit_code"], 0);
}

/// Asks for a pairing as the command line does. The thread ends with the answer.
fn pair(socket: &Path, name: &str) -> thread::JoinHandle<Result<Response, String>> {
    let cli = Client::connect(socket, ClientRole::Cli, |_| {}).unwrap();
    let (name, config) = (name.into(), "/some/mcp.json".into());
    thread::spawn(move || {
        cli.call(Request::PairMcp { name, config })
            .map_err(|error| error.to_string())
    })
}

fn paired(client: &Client) -> Vec<(String, bool)> {
    match client.call(Request::GetPairs).unwrap() {
        Response::Pairs(pairs) => pairs
            .into_iter()
            .map(|pair| (pair.name, pair.used.is_some()))
            .collect(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn paired_clients_need_the_user_and_have_no_pane() {
    let (socket, client, events) = start("pair");
    let _ = std::fs::remove_file(socket.with_extension("pairs.json"));
    let (pane, _) = spawn(&client, &socket, "echo hello; exec cat");
    let decide = |id, decision| {
        client.call(Request::DecidePermission {
            id,
            decision,
            source: DecisionSource::App,
        })
    };

    assert!(pair(&socket, "a b").join().unwrap().is_err());

    let answer = pair(&socket, "editor");
    let request = next_request(&events);
    assert_eq!(request.pane, None);
    assert_eq!(request.from, Subject::Client("editor".into()));
    assert!(request.detail.contains("/some/mcp.json"));
    assert!(!request.can_remember);
    decide(request.id, Decision::Deny).unwrap();
    assert!(answer.join().unwrap().is_err());
    assert_eq!(paired(&client), []);

    let answer = pair(&socket, "editor");
    decide(next_request(&events).id, Decision::AllowOnce).unwrap();
    let Response::Text(token) = answer.join().unwrap().unwrap() else {
        panic!("expected a token");
    };
    assert_eq!(paired(&client), [("editor".into(), false)]);

    let mut agent = Agent::connect(&socket, &token);
    assert_eq!(paired(&client), [("editor".into(), true)]);
    let panes = agent.call("list_panes", json!({})).unwrap();
    assert_eq!(panes["panes"][0]["own"], false);
    for (tool, arguments) in [
        ("read_pane", json!({})),
        ("get_command_blocks", json!({})),
        ("set_status", json!({ "state": "running" })),
        ("notify", json!({ "body": "hi" })),
        ("create_pane", json!({ "place": "right" })),
        ("run_command", json!({ "command": "true" })),
    ] {
        assert!(agent.call(tool, arguments).is_err(), "{tool}");
    }

    // Every pane is one of the user's.
    agent.start_reading(json!({ "pane": pane }));
    let request = next_request(&events);
    assert_eq!(request.pane, Some(pane));
    assert_eq!(request.from, Subject::Client("editor".into()));
    decide(request.id, Decision::AllowSession).unwrap();
    assert!(agent.answer().is_ok());

    agent.start(
        "run_command",
        json!({ "command": "echo a$((1+1))", "cwd": "/" }),
    );
    let request = next_request(&events);
    assert_eq!(request.pane, None);
    decide(request.id, Decision::AllowOnce).unwrap();
    let result = agent.result().unwrap();
    assert_eq!(result["exit_code"], 0);
    assert!(result["output"].as_str().unwrap().contains("a2"));

    // Works at once, also against what was allowed for the session.
    let name = "editor".to_string();
    client
        .call(Request::UnpairMcp { name: name.clone() })
        .unwrap();
    assert!(agent.call("read_pane", json!({ "pane": pane })).is_err());
    assert!(open_mcp(&socket, token).is_err());
    assert_eq!(paired(&client), []);
    assert!(client.call(Request::UnpairMcp { name }).is_err());
}

#[test]
fn a_pairing_request_ends_with_whoever_asked() {
    let (socket, client, events) = start("pair-gone");
    let _ = std::fs::remove_file(socket.with_extension("pairs.json"));
    let mut stream = UnixStream::connect(&socket).unwrap();
    let hello = Request::Hello {
        protocol: PROTOCOL,
        app_version: "0".into(),
        role: ClientRole::Cli,
    };
    let (name, config) = ("editor".into(), "/some/mcp.json".into());
    for (id, body) in [(1, hello), (2, Request::PairMcp { name, config })] {
        write_message(&mut stream, &Envelope::Request { id, body }).unwrap();
    }
    let request = next_request(&events);
    drop(stream);
    wait_for_end(&events, &request);
    assert!(waiting(&client).is_empty());
    assert_eq!(paired(&client), []);
}
