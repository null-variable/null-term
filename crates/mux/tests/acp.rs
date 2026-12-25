//! Conversations with a small agent that does what its prompts say.
#![cfg(unix)]

use ipc::{Client, Listener};
use mux_protocol::{
    AcpRequest, Chat, ChatChange, ChatEntry, ChatId, ChatState, ClientRole, Decision,
    DecisionSource, Event, EventKind, PaneFilter, PlanState, Request, Response, Subject, ToolState,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

const PATIENCE: Duration = Duration::from_secs(20);

const AGENT: &str = r#"
import json, sys

def send(**message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)

def receive():
    line = sys.stdin.readline()
    if not line:
        sys.exit()
    return json.loads(line)

def update(kind, **fields):
    params = {"sessionId": "s", "update": {"sessionUpdate": kind, **fields}}
    send(method="session/update", params=params)

def say(text):
    update("agent_message_chunk", content={"type": "text", "text": text})

def ask(method, **params):
    send(id="ask", method=method, params={"sessionId": "s", **params})
    while True:
        message = receive()
        if message.get("id") == "ask" and "method" not in message:
            return message

while True:
    message = receive()
    method, reason = message.get("method"), "end_turn"
    if method == "initialize":
        send(id=message["id"], result={"protocolVersion": 1, "agentCapabilities": {}})
        continue
    if method == "session/new":
        send(id=message["id"], result={"sessionId": "s"})
        continue
    if method != "session/prompt":
        continue
    word, _, rest = message["params"]["prompt"][0]["text"].partition(" ")
    if word == "work":
        say("Hel")
        say("lo")
        update("tool_call", toolCallId="t", title="Look", status="pending")
        update("tool_call_update", toolCallId="t", status="completed")
        update("plan", entries=[{"content": "Rest", "priority": "low", "status": "in_progress"}])
    elif word == "read":
        answer = ask("fs/read_text_file", path=rest)
        say(answer["result"]["content"] if "result" in answer else "refused")
    elif word == "write":
        answer = ask("fs/write_text_file", path=rest, content="new")
        say("written" if "result" in answer else "refused")
    elif word == "permit":
        options = [
            {"optionId": "yes", "name": "Yes", "kind": "allow_once"},
            {"optionId": "no", "name": "No", "kind": "reject_once"},
        ]
        tool = {"toolCallId": "p", "title": "Run " + rest}
        answer = ask("session/request_permission", toolCall=tool, options=options)
        say(answer["result"]["outcome"].get("optionId", "cancelled"))
    elif word == "wait":
        while receive().get("method") != "session/cancel":
            pass
        reason = "cancelled"
    elif word == "quit":
        sys.exit()
    send(id=message["id"], result={"stopReason": reason})
"#;

struct Panel {
    client: Client,
    events: Receiver<Event>,
    chat: Chat,
}

fn start(name: &str) -> (PathBuf, PathBuf) {
    let name = format!("nt-acp-{name}-{}", std::process::id());
    let socket = std::env::temp_dir().join(format!("{name}.sock"));
    let listener = Listener::bind(&socket).unwrap();
    let path = socket.clone();
    thread::spawn(move || mux::serve(listener, path, PATIENCE));
    let root = std::env::temp_dir().join(name);
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    (socket, root)
}

fn attach(socket: &Path) -> (Client, Receiver<Event>) {
    let (sender, events) = mpsc::channel();
    let client = Client::connect(socket, ClientRole::Gui, move |event| {
        if let Some(event) = event {
            let _ = sender.send(event);
        }
    })
    .unwrap();
    let kinds = vec![EventKind::ChatChanged, EventKind::PermissionRequested];
    client
        .call(Request::Subscribe {
            panes: PaneFilter::All,
            events: kinds,
        })
        .unwrap();
    (client, events)
}

fn open(client: &Client, root: &Path, cmd: &[&str]) -> io::Result<ChatId> {
    let request = AcpRequest::Start {
        name: "Test".into(),
        cmd: cmd.iter().map(|arg| arg.to_string()).collect(),
        root: root.into(),
    };
    client
        .call(Request::Acp(request))
        .map(|answer| match answer {
            Response::Chat(chat) => chat,
            other => panic!("{other:?}"),
        })
}

fn chats(client: &Client) -> Vec<Chat> {
    match client.call(Request::GetState).unwrap() {
        Response::State { chats, .. } => chats,
        other => panic!("{other:?}"),
    }
}

impl Panel {
    fn open(socket: &Path, root: &Path, cmd: &[&str]) -> Self {
        let (client, events) = attach(socket);
        let id = open(&client, root, cmd).unwrap();
        let first = events.recv_timeout(PATIENCE).unwrap();
        let Event::ChatChanged {
            chat,
            change: ChatChange::Opened(opened),
        } = first
        else {
            panic!("{first:?}");
        };
        assert_eq!((chat, opened.id), (id, id));
        Self {
            client,
            events,
            chat: opened,
        }
    }

    fn event(&self, deadline: Instant) -> Event {
        let left = deadline.saturating_duration_since(Instant::now());
        let event = self.events.recv_timeout(left);
        event.unwrap_or_else(|_| panic!("nothing new in {:?}", self.chat))
    }

    /// Follows the conversation until its state is like that.
    fn wait_for(&mut self, wanted: impl Fn(&ChatState) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !wanted(&self.chat.state) {
            if let Event::ChatChanged { change, .. } = self.event(deadline) {
                self.chat.apply(change);
            }
        }
    }

    fn call(&self, request: AcpRequest) -> io::Result<Response> {
        self.client.call(Request::Acp(request))
    }

    fn prompt(&mut self, text: &str) {
        let (chat, text) = (self.chat.id, text.into());
        self.call(AcpRequest::Prompt { chat, text }).unwrap();
        self.wait_for(|state| *state == ChatState::Running);
    }

    /// The last entry once the turn is over.
    fn answer(&mut self, text: &str) -> ChatEntry {
        self.prompt(text);
        self.wait_for(|state| *state == ChatState::Ready);
        self.chat.entries.last().unwrap().clone()
    }

    fn decide(&mut self, decision: Decision) {
        let deadline = Instant::now() + PATIENCE;
        let request = loop {
            match self.event(deadline) {
                Event::PermissionRequested(request) => break request,
                Event::ChatChanged { change, .. } => self.chat.apply(change),
                _ => {}
            }
        };
        assert_eq!(request.from, Subject::Chat(self.chat.id));
        assert!(request.detail.contains("Run tests"), "{request:?}");
        assert!(!request.can_remember);
        self.client
            .call(Request::DecidePermission {
                id: request.id,
                decision,
                source: DecisionSource::App,
            })
            .unwrap();
    }
}

fn said(text: &str) -> ChatEntry {
    ChatEntry::Agent(text.into())
}

#[test]
fn a_turn_is_shown_alike_to_every_client() {
    let (socket, root) = start("turn");
    let mut panel = Panel::open(&socket, &root, &["python3", "-c", AGENT]);
    panel.wait_for(|state| *state == ChatState::Ready);
    panel.answer("work");
    let [user, text, ChatEntry::Tool(tool)] = &panel.chat.entries[..] else {
        panic!("{:?}", panel.chat);
    };
    assert_eq!(*user, ChatEntry::User("work".into()));
    assert_eq!(*text, said("Hello"));
    assert_eq!((&*tool.title, tool.state), ("Look", ToolState::Done));
    assert_eq!(panel.chat.plan[0].state, PlanState::Running);

    let (other, _events) = attach(&socket);
    assert_eq!(chats(&other), [panel.chat.clone()]);
    let chat = panel.chat.id;
    panel.call(AcpRequest::Close { chat }).unwrap();
    assert!(chats(&other).is_empty());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn files_outside_of_the_root_stay_closed() {
    let (socket, dir) = start("files");
    let root = dir.join("root");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("in"), "inside").unwrap();
    fs::write(dir.join("out"), "outside").unwrap();
    std::os::unix::fs::symlink(dir.join("out"), root.join("link")).unwrap();
    let mut panel = Panel::open(&socket, &root, &["python3", "-c", AGENT]);
    panel.wait_for(|state| *state == ChatState::Ready);

    let mut ask = |verb: &str, path: PathBuf| panel.answer(&format!("{verb} {}", path.display()));
    assert_eq!(ask("read", root.join("in")), said("inside"));
    assert_eq!(ask("write", root.join("sub/new")), said("written"));
    for path in [dir.join("out"), root.join("link"), root.join("../out")] {
        assert_eq!(ask("read", path.clone()), said("refused"));
        assert_eq!(ask("write", path), said("refused"));
    }
    assert_eq!(fs::read_to_string(root.join("sub/new")).unwrap(), "new");
    assert_eq!(fs::read_to_string(dir.join("out")).unwrap(), "outside");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_user_decides_about_tools_and_can_stop_a_turn() {
    let (socket, root) = start("permit");
    let mut panel = Panel::open(&socket, &root, &["python3", "-c", AGENT]);
    panel.wait_for(|state| *state == ChatState::Ready);
    for (decision, answer) in [(Decision::AllowOnce, "yes"), (Decision::Deny, "no")] {
        panel.prompt("permit tests");
        panel.decide(decision);
        panel.wait_for(|state| *state == ChatState::Ready);
        assert_eq!(panel.chat.entries.last(), Some(&said(answer)));
    }

    panel.prompt("wait");
    let chat = panel.chat.id;
    let text = "work".into();
    assert!(panel.call(AcpRequest::Prompt { chat, text }).is_err());
    panel.call(AcpRequest::Cancel { chat }).unwrap();
    panel.wait_for(|state| *state == ChatState::Ready);
    let stopped = ChatEntry::Notice("Stopped.".into());
    assert_eq!(panel.chat.entries.last(), Some(&stopped));
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_agent_that_ends_is_told_about() {
    let (socket, root) = start("end");
    let failed = |state: &ChatState| matches!(state, ChatState::Failed(_));
    let mut panel = Panel::open(&socket, &root, &["python3", "-c", AGENT]);
    panel.wait_for(|state| *state == ChatState::Ready);
    panel.prompt("quit");
    panel.wait_for(failed);

    let script = "echo no such login >&2; exit 3";
    let mut panel = Panel::open(&socket, &root, &["sh", "-c", script]);
    panel.wait_for(failed);
    let ChatState::Failed(reason) = &panel.chat.state else {
        unreachable!();
    };
    assert!(reason.contains("no such login"), "{reason}");

    assert!(open(&panel.client, &root, &[]).is_err());
    assert!(open(&panel.client, Path::new("relative"), &["sh"]).is_err());
    fs::remove_dir_all(root).unwrap();
}
