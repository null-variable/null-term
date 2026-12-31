#![cfg(unix)]

use ipc::{Client, Listener};
use mux_protocol::{
    AgentState, AgentStatus, ClientRole, Color, Envelope, Event, EventKind, Excerpt, Frame,
    GridSize, MIN_PROTOCOL, MuxError, PROTOCOL, PaneFilter, PaneId, PictureStep, RecordingRequest,
    Request, Response, ScrollTo, SearchDir, SpawnTarget, SplitDir, SplitTree, Tab, TextPoint,
    TextRange, WindowMode, WindowState, read_message, write_message,
};
use std::{
    io,
    os::unix::net::UnixStream,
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

fn connect(socket: &std::path::Path, role: ClientRole) -> (Client, Receiver<Option<Event>>) {
    let (tx, rx) = mpsc::channel();
    let client = Client::connect(socket, role, move |event| {
        let _ = tx.send(event);
    })
    .unwrap();
    (client, rx)
}

fn attach(socket: &std::path::Path) -> (Client, Receiver<Option<Event>>) {
    let (client, events) = connect(socket, ClientRole::Gui);
    subscribe(&client, PaneFilter::All, &EventKind::ALL);
    (client, events)
}

fn subscribe(client: &Client, panes: PaneFilter, events: &[EventKind]) {
    let events = events.to_vec();
    client.call(Request::Subscribe { panes, events }).unwrap();
}

fn spawn(client: &Client, argv: &[&str]) -> PaneId {
    match client
        .call(spawn_request(SpawnTarget::NewTab { window: None }, argv))
        .unwrap()
    {
        Response::Pane(id) => id,
        other => panic!("{other:?}"),
    }
}

fn spawn_request(target: SpawnTarget, argv: &[&str]) -> Request {
    Request::SpawnPane {
        target,
        cmd: Some(argv.iter().map(|arg| arg.to_string()).collect()),
        cwd: None,
        cwd_from: None,
        host: None,
        env: vec![],
        size: SIZE,
    }
}

fn tabs(client: &Client) -> Vec<Tab> {
    match client.call(Request::GetState).unwrap() {
        Response::State { tabs, .. } => tabs,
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

/// Waits until PowerShell shows a typed line in its own colors. Before it reads keys, the tty echoes
/// them without any, and turns Enter into a line break.
fn wait_for_colored(client: &Client, pane: PaneId, line: &str) {
    // Blanks at the end of a row are left out.
    let wanted = line.replace(' ', "");
    let start = Instant::now();
    loop {
        let rows = frame(client, pane).changed;
        let runs: Vec<_> = rows.iter().flat_map(|(_, row)| &row.runs).collect();
        let shown = (0..runs.len()).any(|first| {
            let text: String = runs[first..].iter().map(|run| run.text.as_str()).collect();
            runs[first].style.fg != Color::Foreground && text.replace(' ', "") == wanted
        });
        if shown {
            return;
        }
        assert!(start.elapsed() < PATIENCE, "no {line:?} in {runs:?}");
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
    let (client, events) = attach(&socket);
    let pane = spawn(&client, &["/bin/cat"]);
    client
        .call(Request::Input {
            pane,
            data: "안녕\r".into(),
        })
        .unwrap();
    wait_for_text(&client, pane, "안녕");
    let saved = vec![WindowState {
        id: tabs(&client)[0].window,
        display: Some(2),
        mode: WindowMode::Maximized,
        bounds: [10., 20., 800., 600.],
        focused: vec![pane],
    }];
    client
        .call(Request::SaveWindows {
            windows: saved.clone(),
        })
        .unwrap();
    drop(client);
    // The mux ends only for its last GUI, so it has to know that this one is gone.
    while events.recv_timeout(PATIENCE).unwrap().is_some() {}

    let (client, events) = attach(&socket);
    let Response::State { panes, windows, .. } = client.call(Request::GetState).unwrap() else {
        panic!("expected state");
    };
    assert_eq!(windows, saved);
    assert_eq!(panes.iter().map(|pane| pane.id).collect::<Vec<_>>(), [pane]);
    wait_for_text(&client, pane, "안녕");

    client.call(Request::Shutdown).unwrap();
    wait_for_end(mux);
    drop(events);
}

#[test]
fn the_fallback_runs_only_when_no_gui_takes_over() {
    for takes_over in [false, true] {
        let (socket, mux) = start(
            &format!("fallback-{takes_over}"),
            Duration::from_millis(500),
        );
        let ran = socket.with_extension("ran");
        let _ = std::fs::remove_file(&ran);
        let (client, _events) = attach(&socket);
        spawn(&client, &["/bin/cat"]);
        let fallback = vec!["/usr/bin/touch".into(), ran.to_str().unwrap().into()];
        client.call(Request::ExpectGui { fallback }).unwrap();
        if takes_over {
            drop(attach(&socket));
        }
        drop(client);
        wait_for_end(mux);
        assert_eq!(ran.exists(), !takes_over);
        let _ = std::fs::remove_file(&ran);
    }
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
fn other_protocol_versions_are_told_which_ones_work() {
    let (socket, _mux) = start("versions", Duration::from_secs(60));
    for protocol in [MIN_PROTOCOL - 1, PROTOCOL + 1] {
        let mut stream = UnixStream::connect(&socket).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        let body = Request::Hello {
            protocol,
            app_version: "other".into(),
            role: ClientRole::Gui,
        };
        write_message(&mut stream, &Envelope::Request { id: 1, body }).unwrap();
        let mismatch = MuxError::ProtocolMismatch {
            mux: PROTOCOL,
            min: MIN_PROTOCOL,
        };
        assert_eq!(
            read_message(&mut stream).unwrap(),
            Envelope::Response {
                id: 1,
                body: Err(mismatch)
            }
        );
        assert_eq!(
            read_message(&mut stream).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}

#[test]
fn clients_hear_only_what_they_subscribed_to() {
    let (socket, _mux) = start("subscribe", Duration::from_secs(60));
    let (client, events) = connect(&socket, ClientRole::Cli);
    let first = spawn(&client, &["/bin/cat"]);
    let second = spawn(&client, &["/bin/cat"]);
    let scroll = |pane| {
        let to = ScrollTo::Bottom;
        client.call(Request::Scroll { pane, to }).unwrap();
    };
    // Events of a request arrive before its response.
    let heard = || -> Vec<Event> { events.try_iter().flatten().collect() };
    scroll(first);
    assert!(heard().is_empty());

    let only_first = PaneFilter::Only(vec![first]);
    subscribe(&client, only_first.clone(), &[EventKind::PaneDirty]);
    scroll(second);
    scroll(first);
    assert_eq!(heard(), [Event::PaneDirty { pane: first }]);

    subscribe(&client, only_first, &[EventKind::LayoutChanged]);
    frame(&client, first);
    scroll(first);
    spawn(&client, &["/bin/cat"]);
    let tabs = tabs(&client);
    assert_eq!(heard(), [Event::LayoutChanged { tabs }]);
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
fn pictures_of_programs_can_be_fetched() {
    let (socket, _mux) = start("pictures", Duration::from_secs(60));
    let (client, _events) = attach(&socket);
    // One pixel, as "abc" in base64.
    let script = r"printf '\033_Ga=T,f=24,s=1,v=1,i=1,q=2;YWJj\033\\\033_Ga=f,f=24,s=1,v=1,i=1,q=2;YWJj\033\\end'; exec cat";
    let pane = spawn(&client, &["/bin/sh", "-c", script]);
    wait_for_text(&client, pane, "end");
    let frame = frame(&client, pane);
    let mut slices = frame.changed.iter().flat_map(|(_, row)| &row.images);
    let key = slices.next().expect("no picture in the rows").key;
    let request = |key, since| Request::GetImage { pane, key, since };
    let get = |key, since| match client.call(request(key, since)).unwrap() {
        Response::Image(image) => image,
        other => panic!("{other:?}"),
    };
    let picture = get(key, 0).unwrap();
    assert_eq!((picture.width, picture.height), (1, 1));
    assert_eq!(picture.steps.len(), 2);
    let PictureStep::Draw { image, .. } = &picture.steps[0] else {
        panic!("{picture:?}");
    };
    assert_eq!(image.data, b"abc");
    assert_eq!(get(key, 1).unwrap().steps, picture.steps[1..]);
    assert!(get(key + 1, 0).is_none());
}

#[test]
fn the_scrollback_can_be_searched() {
    let (socket, _mux) = start("search", Duration::from_secs(60));
    let (client, _events) = attach(&socket);
    let script = "printf 'One\\n2\\n3\\n4\\n5\\none\\nend'; exec cat";
    let pane = spawn(&client, &["/bin/sh", "-c", script]);
    wait_for_text(&client, pane, "end");
    let search = |pane, pattern: &str, regex| {
        client.call(Request::Search {
            pane,
            pattern: pattern.into(),
            regex,
            case: false,
            from: None,
            dir: mux_protocol::SearchDir::Backward,
        })
    };
    let found = |line| TextRange {
        start: TextPoint { line, col: 0 },
        end: TextPoint { line, col: 2 },
        block: false,
    };
    let both = Response::Matches(vec![found(5), found(0)]);
    assert_eq!(search(pane, "o.e", true).unwrap(), both);
    assert_eq!(
        search(pane, "o.e", false).unwrap(),
        Response::Matches(vec![])
    );
    assert!(search(pane, "(", true).is_err());
    assert!(search(999, "one", false).is_err());
}

#[test]
fn tabs_and_splits_follow_their_panes() {
    let (socket, _mux) = start("tabs", Duration::from_secs(60));
    let (client, events) = attach(&socket);
    let split = |pane, ratio| {
        let dir = SplitDir::Right;
        let target = SpawnTarget::Split { pane, dir, ratio };
        client.call(spawn_request(target, &["/bin/cat"]))
    };
    let first = spawn(&client, &["/bin/cat"]);
    let Response::Pane(second) = split(first, 0.5).unwrap() else {
        panic!("expected a pane");
    };
    let third = spawn(&client, &["/bin/cat"]);
    assert!(split(999, 0.5).is_err());
    assert!(split(first, f32::NAN).is_err());
    let before = tabs(&client);
    let panes: Vec<_> = before.iter().map(|tab| tab.layout.panes()).collect();
    assert_eq!(panes, [vec![first, second], vec![third]]);

    // Closes one side of a split, then a whole tab.
    for (closed, left) in [
        (first, vec![(before[0].id, vec![second])]),
        (third, vec![(before[0].id, vec![second])]),
    ] {
        let panes = vec![closed];
        client
            .call(Request::ClosePanes { panes, force: true })
            .unwrap();
        while !matches!(
            events.recv_timeout(PATIENCE).unwrap(),
            Some(Event::Exited { pane, .. }) if pane == closed
        ) {}
        let announced = loop {
            if let Some(Event::LayoutChanged { tabs }) = events.recv_timeout(PATIENCE).unwrap() {
                break tabs;
            }
        };
        assert_eq!(announced, tabs(&client));
        let announced: Vec<_> = announced
            .iter()
            .map(|tab| (tab.id, tab.layout.panes()))
            .filter(|(_, panes)| *panes != [third])
            .collect();
        assert_eq!(announced, left);
    }
    assert_eq!(tabs(&client).len(), 1);
}

#[test]
fn only_a_waiting_shell_closes_without_force() {
    let (socket, _mux) = start("busy", Duration::from_secs(60));
    let (client, _events) = attach(&socket);
    let mut request = spawn_request(SpawnTarget::NewTab { window: None }, &[]);
    if let Request::SpawnPane { cmd, env, .. } = &mut request {
        *cmd = None;
        *env = vec![("SHELL".into(), "/bin/sh".into())];
    }
    let Response::Pane(shell) = client.call(request).unwrap() else {
        panic!("expected a pane");
    };
    let input = |data: &str| {
        let data = data.into();
        client.call(Request::Input { pane: shell, data }).unwrap();
    };
    let close = |panes: &[PaneId]| {
        let request = Request::ClosePanes {
            panes: panes.to_vec(),
            force: false,
        };
        client.call(request).map(drop).map_err(|error| {
            let error = error.get_ref().and_then(|error| error.downcast_ref());
            matches!(error, Some(MuxError::Busy { .. }))
        })
    };
    // The quotes keep the echoed command from matching.
    input("/bin/sh -c 'echo rea\"\"dy; exec cat'\r");
    wait_for_text(&client, shell, "ready");
    assert_eq!(close(&[shell]), Err(true));
    assert!(client.call(Request::CheckShutdown).is_err());
    // Another GUI would keep the sessions.
    let (other, _other_events) = attach(&socket);
    client.call(Request::CheckShutdown).unwrap();
    drop(other);

    let program = spawn(&client, &["/bin/cat"]);
    input("\x04");
    // Nothing closes while one of the panes is busy.
    assert_eq!(close(&[shell, program]), Err(true));
    assert_eq!(tabs(&client).len(), 2);

    let start = Instant::now();
    while close(&[shell]).is_err() {
        assert!(start.elapsed() < PATIENCE, "the shell is still busy");
        thread::sleep(Duration::from_millis(10));
    }
    while tabs(&client).len() != 1 {
        assert!(start.elapsed() < PATIENCE, "the shell is still open");
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(tabs(&client)[0].layout, SplitTree::Pane(program));
}

#[test]
fn settings_apply_to_open_and_new_panes() {
    let (socket, _mux) = start("configure", Duration::from_secs(60));
    let (client, _events) = attach(&socket);
    let configure = |scrollback| {
        client.call(Request::Configure {
            shell: Some("/bin/sh".into()),
            scrollback,
            shell_integration: true,
            encoding: "UTF-8".into(),
            mcp: Default::default(),
            recording: Default::default(),
            keep_alive: false,
            restore_scrollback: true,
            parallel_transfers: 3,
        })
    };
    let script = "seq 1 50; printf end; exec cat";
    let open = spawn(&client, &["/bin/sh", "-c", script]);
    wait_for_text(&client, open, "end");
    assert!(frame(&client, open).scroll.history > 7);
    assert!(configure(1_000_001).is_err());
    configure(7).unwrap();
    assert_eq!(frame(&client, open).scroll.history, 7);
    let new = spawn(&client, &["/bin/sh", "-c", script]);
    wait_for_text(&client, new, "end");
    assert_eq!(frame(&client, new).scroll.history, 7);

    let mut request = spawn_request(SpawnTarget::NewTab { window: None }, &[]);
    if let Request::SpawnPane { cmd, .. } = &mut request {
        *cmd = None;
    }
    let Response::Pane(shell) = client.call(request).unwrap() else {
        panic!("expected a pane");
    };
    let data = b"echo $SHELL $0\r".to_vec();
    client.call(Request::Input { pane: shell, data }).unwrap();
    // The dash marks a login shell.
    wait_for_text(&client, shell, "/bin/sh -");
}

#[test]
fn programs_hear_the_colors_of_the_theme() {
    let (socket, _mux) = start("colors", Duration::from_secs(60));
    let (client, _events) = attach(&socket);
    let set_in = |pane, len, background| {
        let colors = mux_protocol::ThemeColors {
            indexed: vec![[0; 3]; len],
            foreground: [0xff; 3],
            background,
            cursor: [0xff; 3],
        };
        client.call(Request::SetColors { pane, colors })
    };
    let set = |len, background| set_in(None, len, background);
    let script = "stty -echo -icanon; echo ready; while head -c 1 > /dev/null; do \
                  printf '\\033]11;?\\007'; head -c 24 | tr '\\033\\007' 'E.'; echo; done";
    let open = spawn(&client, &["/bin/sh", "-c", script]);
    wait_for_text(&client, open, "ready");
    let ask = |pane| {
        let data = b"x".to_vec();
        client.call(Request::Input { pane, data }).unwrap();
    };
    assert!(set(16, [0; 3]).is_err());
    set(256, [0x11, 0x22, 0x33]).unwrap();
    ask(open);
    wait_for_text(&client, open, "E]11;rgb:1111/2222/3333.");
    let new = spawn(&client, &["/bin/sh", "-c", script]);
    wait_for_text(&client, new, "ready");
    ask(new);
    wait_for_text(&client, new, "E]11;rgb:1111/2222/3333.");
    set(256, [0xee; 3]).unwrap();
    ask(open);
    wait_for_text(&client, open, "E]11;rgb:eeee/eeee/eeee.");

    // One pane can look different.
    set_in(Some(open), 256, [0x44; 3]).unwrap();
    ask(open);
    wait_for_text(&client, open, "E]11;rgb:4444/4444/4444.");
    client
        .call(Request::Input {
            pane: new,
            data: b"x".to_vec(),
        })
        .unwrap();
    wait_for_text(&client, new, "E]11;rgb:eeee/eeee/eeee.");
    assert!(set_in(Some(999), 256, [0; 3]).is_err());
}

#[test]
fn a_client_that_does_not_read_misses_events() {
    let (socket, _mux) = start("stuck", Duration::from_secs(60));
    let (client, _events) = attach(&socket);
    let mut stuck = UnixStream::connect(&socket).unwrap();
    stuck.set_read_timeout(Some(PATIENCE)).unwrap();
    let hello = Request::Hello {
        protocol: PROTOCOL,
        app_version: "test".into(),
        role: ClientRole::Cli,
    };
    let subscribe = Request::Subscribe {
        panes: PaneFilter::All,
        events: vec![EventKind::TitleChanged],
    };
    for (id, body) in [(1, hello), (2, subscribe)] {
        write_message(&mut stuck, &Envelope::Request { id, body }).unwrap();
        let answer = read_message(&mut stuck).unwrap();
        assert!(
            matches!(answer, Envelope::Response { body: Ok(_), .. }),
            "{answer:?}"
        );
    }
    let script = "read x; i=0; while [ $i -lt 30000 ]; do i=$((i+1)); \
                  printf '\\033]2;t%s\\007' $i; done; echo all; read x; \
                  printf '\\033]2;last\\007'; exec cat";
    let pane = spawn(&client, &["/bin/sh", "-c", script]);
    let enter = || {
        let data = b"\r".to_vec();
        client.call(Request::Input { pane, data }).unwrap();
    };
    enter();
    wait_for_text(&client, pane, "all");
    let (mut count, mut last_seq, mut has_gap) = (0, 0, false);
    let mut is_asked = false;
    loop {
        let Envelope::Event { seq, body } = read_message(&mut stuck).unwrap() else {
            panic!("not an event");
        };
        count += 1;
        has_gap |= seq != last_seq + 1;
        last_seq = seq;
        if count == 10_000 && !is_asked {
            is_asked = true;
            enter();
        }
        if matches!(&body, Event::TitleChanged { title, .. } if title == "last") {
            break;
        }
    }
    assert!(has_gap && count < 30_000, "{count}");
}

#[test]
fn programs_can_use_another_encoding() {
    let (socket, _mux) = start("encoding", Duration::from_secs(60));
    let (client, _events) = attach(&socket);
    let set = |pane, encoding: Option<&str>| {
        let encoding = encoding.map(Into::into);
        client.call(Request::SetEncoding { pane, encoding })
    };
    let script = "stty -echo; echo ready; read x; printf '\\307\\321\\n'; od -An -tx1 -N3 | tr -s ' '; exec cat";
    let pane = spawn(&client, &["/bin/sh", "-c", script]);
    wait_for_text(&client, pane, "ready");
    assert!(set(pane, Some("utf-16")).is_err());
    set(pane, Some("euc-kr")).unwrap();
    let Response::State { panes, .. } = client.call(Request::GetState).unwrap() else {
        panic!("expected the state");
    };
    assert_eq!(panes[0].encoding.as_deref(), Some("EUC-KR"));
    let input = |text: &str| {
        let data = text.into();
        client.call(Request::Input { pane, data }).unwrap();
    };
    input("\r");
    wait_for_text(&client, pane, "한");
    input("한\r");
    wait_for_text(&client, pane, "c7 d1 0a");
}

#[test]
fn recordings_keep_what_a_pane_shows_but_no_passwords() {
    let (socket, _mux) = start("recording", Duration::from_secs(60));
    let (client, events) = attach(&socket);
    let script = "echo before; read x; echo after; read x; stty -echo; echo hidden; read x; \
                  stty echo; echo shown; read x; echo late; exec cat";
    let pane = spawn(&client, &["/bin/sh", "-c", script]);
    let record = |request| client.call(Request::Recording(request)).unwrap();
    let next = || loop {
        let event = events.recv_timeout(PATIENCE).unwrap().unwrap();
        if let Event::RecordingChanged { pane: from, file } = event {
            assert_eq!(from, pane);
            return file;
        }
    };
    wait_for_text(&client, pane, "before");
    record(RecordingRequest::Start { pane });
    let file = next().expect("the recording started");
    for text in ["after", "hidden", "shown"] {
        let data = b"\r".to_vec();
        client.call(Request::Input { pane, data }).unwrap();
        wait_for_text(&client, pane, text);
    }
    let size = GridSize { cols: 50, ..SIZE };
    client.call(Request::Resize { pane, size }).unwrap();
    record(RecordingRequest::Stop { pane });
    assert_eq!(next(), None);
    let data = b"\r".to_vec();
    client.call(Request::Input { pane, data }).unwrap();
    wait_for_text(&client, pane, "late");

    let text = std::fs::read_to_string(&file).unwrap();
    for kept in ["before", "after", "shown", "50x5"] {
        assert_eq!(text.matches(kept).count(), 1, "{kept} in {text}");
    }
    for left_out in ["hidden", "late"] {
        assert!(!text.contains(left_out), "{left_out} in {text}");
    }
    std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
}

#[test]
fn chosen_hosts_agents_and_folders_are_recorded_unasked() {
    let (socket, _mux) = start("record-unasked", Duration::from_secs(60));
    let dir = std::env::temp_dir().join(format!("nt-record-agent-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("work-a/src")).unwrap();
    let (client, _events) = attach(&socket);
    let configure = Request::Configure {
        shell: None,
        scrollback: 100,
        shell_integration: false,
        encoding: "UTF-8".into(),
        mcp: Default::default(),
        recording: mux_protocol::RecordingSettings {
            agents: true,
            hosts: vec!["web".into()],
            folders: vec![dir.join("work-*").to_str().unwrap().into()],
            ..Default::default()
        },
        keep_alive: false,
        restore_scrollback: true,
        parallel_transfers: 3,
    };
    client.call(configure).unwrap();
    // Stands in for the agent: only the name of the program counts.
    let agent = dir.join("claude");
    let _ = std::fs::remove_file(&agent);
    std::os::unix::fs::symlink("/bin/sh", &agent).unwrap();

    let spawn_on = |name: Option<&str>, program: &str| {
        let target = SpawnTarget::NewTab { window: None };
        let mut request = spawn_request(target, &[program, "-c", "echo first; read x"]);
        if let Request::SpawnPane { host, .. } = &mut request {
            *host = name.map(Into::into);
        }
        let Response::Pane(pane) = client.call(request).unwrap() else {
            panic!("expected a pane");
        };
        wait_for_text(&client, pane, "first");
        pane
    };
    let on_host = spawn_on(Some("web"), "/bin/sh");
    let others = [
        spawn_on(Some("other"), "/bin/sh"),
        spawn_on(None, "/bin/sh"),
    ];
    let of_agent = spawn_on(None, agent.to_str().unwrap());
    let spawn_in = |folder: Option<PathBuf>, script: &str| {
        let target = SpawnTarget::NewTab { window: None };
        let mut request = spawn_request(target, &["/bin/sh", "-c", script]);
        if let Request::SpawnPane { cwd, .. } = &mut request {
            *cwd = folder;
        }
        let Response::Pane(pane) = client.call(request).unwrap() else {
            panic!("expected a pane");
        };
        wait_for_text(&client, pane, "first");
        pane
    };
    let in_folder = spawn_in(Some(dir.join("work-a/src")), "echo first; read x");
    let tell = |folder: &str| format!("printf '\\033]7;file://{}/{folder}\\007'", dir.display());
    let (there, below) = (tell("work-a"), tell("work-a/src"));
    let moved = spawn_in(
        None,
        &format!("{there}; echo first; read x; {below}; echo second; read x"),
    );

    let file_of = |id| {
        let Response::State { panes, .. } = client.call(Request::GetState).unwrap() else {
            panic!("expected the state");
        };
        let pane = panes.into_iter().find(|pane| pane.id == id);
        pane.expect("the pane is open").recording
    };
    let begin = std::time::Instant::now();
    for pane in [on_host, of_agent, in_folder, moved] {
        // The output comes from the start, or from the screen if it was there before.
        let is_recorded = || {
            let file = file_of(pane)?;
            let text = std::fs::read_to_string(file).unwrap();
            text.contains("first").then_some(())
        };
        while is_recorded().is_none() {
            assert!(begin.elapsed() < PATIENCE, "pane {pane} is not recorded");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    for pane in others {
        assert_eq!(file_of(pane), None);
    }
    let stop = Request::Recording(RecordingRequest::Stop { pane: moved });
    client.call(stop).unwrap();
    let data = b"\r".to_vec();
    client.call(Request::Input { pane: moved, data }).unwrap();
    wait_for_text(&client, moved, "second");
    assert_eq!(file_of(moved), None);
    let file = file_of(on_host).unwrap();
    std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn programs_report_their_status() {
    let (socket, _mux) = start("status", Duration::from_secs(60));
    let (client, events) = attach(&socket);
    let script = "stty -echo; printf '\\033]7501;state=blocked:kind=permission:app=demo:msg=R28/\\007'; \
                  read x; printf '\\033]7501;state=done:app=demo\\007'; exec cat";
    let pane = spawn(&client, &["/bin/sh", "-c", script]);
    let next = || loop {
        let event = events.recv_timeout(PATIENCE).unwrap().unwrap();
        if let Event::AgentChanged { pane: from, agent } = event {
            assert_eq!(from, pane);
            return agent;
        }
    };
    let status = |state, message: &str| {
        Some(AgentStatus {
            state,
            app: Some("demo".into()),
            message: message.into(),
        })
    };
    let input = || {
        let data = b"\r".to_vec();
        client.call(Request::Input { pane, data }).unwrap();
    };
    let waiting = status(AgentState::WaitingApproval, "Go?");
    assert_eq!(next(), waiting);
    let Response::State { panes, .. } = client.call(Request::GetState).unwrap() else {
        panic!("expected the state");
    };
    assert_eq!(panes[0].agent, waiting);
    input();
    assert_eq!(next(), status(AgentState::Done, ""));
    // The user has seen the result.
    input();
    assert_eq!(next(), status(AgentState::Idle, ""));
}

#[test]
fn agents_without_reports_are_judged_by_their_screen() {
    let (socket, _mux) = start("guess", Duration::from_secs(60));
    let (client, events) = attach(&socket);
    let dir = std::env::temp_dir().join(format!("nt-guess-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Stands in for the agent: only the name of the program counts.
    let agent = dir.join("claude");
    let _ = std::fs::remove_file(&agent);
    std::os::unix::fs::symlink("/bin/sh", &agent).unwrap();
    let script = "stty -echo; echo 'Do you want to proceed?'; read x; \
                  printf '\\033[2J\\033[Hesc to interrupt\\n'; read x; \
                  printf '\\033]7501;state=done:app=demo\\007'; read x";
    let pane = spawn(&client, &[agent.to_str().unwrap(), "-c", script]);
    let next = || loop {
        let event = events.recv_timeout(PATIENCE).unwrap().unwrap();
        if let Event::AgentChanged { pane: from, agent } = event {
            assert_eq!(from, pane);
            let agent = agent.unwrap();
            return (agent.state, agent.app.unwrap());
        }
    };
    let enter = || {
        let data = b"\r".to_vec();
        client.call(Request::Input { pane, data }).unwrap();
    };
    assert_eq!(next(), (AgentState::Running, "claude".into()));
    assert_eq!(next(), (AgentState::WaitingApproval, "claude".into()));
    enter();
    assert_eq!(next(), (AgentState::Running, "claude".into()));
    wait_for_text(&client, pane, "interrupt");
    enter();
    // Its own report wins.
    assert_eq!(next(), (AgentState::Done, "demo".into()));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_last_command_is_typed_into_an_agent() {
    let (socket, _mux) = start("send", Duration::from_secs(60));
    let (client, events) = attach(&socket);
    let script = r"printf '\033]133;A\007$ \033]133;B\007x\r\n\033]133;C;cmdline_url=make\007broken\r\n\033]133;D;2\007\033]133;A\007$ \033]133;B\007'; exec cat";
    let from = spawn(&client, &["/bin/sh", "-c", script]);
    wait_for_text(&client, from, "broken");
    let send = |to| {
        let what = Excerpt::LastCommand;
        client.call(Request::SendToAgent { from, what, to })
    };
    let plain = spawn(&client, &["/bin/cat"]);
    assert!(send(plain).is_err(), "there is no agent");

    let open = |state: &str, modes: &str| {
        let script = format!(
            "stty -echo -icanon -icrnl; printf '\\033]7501;state={state}:app=demo\\007{modes}ready'; \
             exec cat -v"
        );
        let pane = spawn(&client, &["/bin/sh", "-c", &script]);
        loop {
            let event = events.recv_timeout(PATIENCE).unwrap().unwrap();
            if matches!(event, Event::AgentChanged { pane: changed, .. } if changed == pane) {
                break;
            }
        }
        wait_for_text(&client, pane, "ready");
        pane
    };
    let unready = open("idle", "");
    assert!(send(unready).is_err(), "each line would run");
    let asking = open("blocked:kind=permission", "\\033[?2004h");
    assert!(send(asking).is_err(), "the text could answer");

    let agent = open("idle", "\\033[?2004h");
    assert_eq!(send(agent).unwrap(), Response::Ok);
    wait_for_text(&client, agent, "(exit code 2)^[[201~");
    wait_for_text(&client, agent, "^[[200~$ make");
    wait_for_text(&client, agent, "broken");

    let script = script.replacen("printf '", r"printf '\033]7;file:///\007", 1);
    let from = spawn(&client, &["/bin/sh", "-c", &script]);
    wait_for_text(&client, from, "broken");
    let agent = open("idle", "\\033[?2004h");
    let (what, to) = (Excerpt::LastCommand, agent);
    let request = Request::SendToAgent { from, what, to };
    assert_eq!(client.call(request).unwrap(), Response::Ok);
    wait_for_text(&client, agent, "^[[200~In /");
    wait_for_text(&client, agent, "(exit code 2)^[[201~");

    let script = r"for i in 1 2; do printf '\033]133;A\007$ \033]133;B\007x\r\n\033]133;C;cmdline_url=run'$i'\007out'$i'\r\n\033]133;D;'$i'\007'; done; exec cat";
    let from = spawn(&client, &["/bin/sh", "-c", script]);
    wait_for_text(&client, from, "out2");
    let request = Request::GetFrame {
        pane: from,
        since: 0,
    };
    let Response::Frame(frame) = client.call(request).unwrap() else {
        panic!("not a frame");
    };
    let mut ends = frame.changed.iter().filter_map(|(_, row)| row.command);
    let first = ends.find(|end| end.exit_code == Some(1)).unwrap().number;
    let text = |number| {
        let what = Excerpt::Command(number);
        client.call(Request::GetTextForAgent { from, what })
    };
    let expected = "$ run1\nout1\n(exit code 1)".into();
    assert_eq!(text(first).unwrap(), Response::Text(expected));
    assert!(text(first + 100).is_err(), "there is no such command");

    let reply = |pane, text: &str| {
        let text = text.into();
        client.call(Request::ReplyToAgent { pane, text })
    };
    for pane in [plain, unready, asking] {
        assert!(reply(pane, "yes").is_err());
    }
    let agent = open("idle", "\\033[?2004h");
    assert!(reply(agent, " \n").is_err(), "there is no text");
    assert_eq!(reply(agent, "yes\x1b[201~\r").unwrap(), Response::Ok);
    wait_for_text(&client, agent, "^[[200~yes[201~^[[201~^M");
}

#[test]
fn new_shells_start_where_another_one_is() {
    let (socket, _mux) = start("cwd", Duration::from_secs(60));
    let (client, _events) = attach(&socket);
    let home = std::env::temp_dir().join(format!("nt-home-{}", std::process::id()));
    let dir = home.join("a %41 한글");
    std::fs::create_dir_all(&dir).unwrap();
    // The user's own startup files still run, and see nothing of ours.
    // A long host name in the prompt would push the output off the screen.
    let startup = "PS1='$ '\necho star''ted ${ZDOTDIR-unset}\n";
    for file in [".zshrc", ".bash_profile"] {
        std::fs::write(home.join(file), startup).unwrap();
    }
    let open = |shell: &str, cwd_from| {
        let mut request = spawn_request(SpawnTarget::NewTab { window: None }, &[]);
        if let Request::SpawnPane {
            cmd,
            env,
            cwd_from: from,
            ..
        } = &mut request
        {
            *cmd = None;
            *from = cwd_from;
            let home = home.to_str().unwrap();
            *env = [
                ("SHELL", shell),
                ("HOME", home),
                // Apple's bash would push the rest off the screen.
                ("BASH_SILENCE_DEPRECATION_WARNING", "1"),
            ]
            .map(|(key, value)| (key.into(), value.into()))
            .to_vec();
        }
        match client.call(request).unwrap() {
            Response::Pane(pane) => pane,
            other => panic!("{other:?}"),
        }
    };
    let enter = |pane, line: &str| {
        let data = format!("{line}\r").into_bytes();
        client.call(Request::Input { pane, data }).unwrap();
    };

    let path = std::env::var_os("PATH").unwrap();
    let shells = ["zsh", "bash", "fish", "pwsh"]
        .into_iter()
        .filter_map(|name| {
            let shell = std::env::split_paths(&path).map(|dir| dir.join(name));
            Some((name, shell.into_iter().find(|shell| shell.is_file())?))
        });
    for (name, shell) in shells {
        for integrated in [true, false] {
            // Fish reports its directory by itself.
            if name == "fish" && !integrated {
                continue;
            }
            println!("{name}, integrated: {integrated}");
            let configure = Request::Configure {
                shell: None,
                scrollback: 100,
                shell_integration: integrated,
                encoding: "UTF-8".into(),
                mcp: Default::default(),
                recording: Default::default(),
                keep_alive: false,
                restore_scrollback: true,
                parallel_transfers: 3,
            };
            client.call(configure).unwrap();
            let shell = shell.to_str().unwrap();
            let first = open(shell, None);
            match name {
                "zsh" | "bash" => wait_for_text(&client, first, "started unset"),
                "pwsh" => wait_for_text(&client, first, "PS "),
                _ => {}
            }
            let run = |line: &str| {
                if name == "pwsh" {
                    let data = line.into();
                    client.call(Request::Input { pane: first, data }).unwrap();
                    wait_for_colored(&client, first, line);
                    enter(first, "");
                } else {
                    enter(first, line);
                }
            };
            run(&format!("cd '{}'", dir.display()));
            // Runs after the prompt that reports the directory.
            run("echo mo''ved");
            wait_for_text(&client, first, "moved");
            let second = open("/bin/sh", Some(first));
            enter(second, "echo \"<${PWD##*/}>\"");
            let there = if integrated { &dir } else { &home };
            let there = there.file_name().unwrap().to_str().unwrap();
            wait_for_text(&client, second, &format!("<{there}>"));

            // Apple's bash is too old to tell when a command starts.
            if integrated && !(name == "bash" && cfg!(target_os = "macos")) {
                run("sh -c 'exit 3'");
                let start = Instant::now();
                loop {
                    let rows = frame(&client, first).changed;
                    let failed = rows
                        .iter()
                        .filter(|(_, row)| row.command.is_some_and(|end| end.failed()));
                    let runs = failed.flat_map(|(_, row)| &row.runs);
                    let failed: String = runs.map(|run| run.text.as_str()).collect();
                    assert!(!failed.contains("ved"), "{failed:?} did not fail");
                    if failed.contains("exit 3") {
                        break;
                    }
                    assert!(start.elapsed() < PATIENCE, "no failed command");
                    thread::sleep(Duration::from_millis(10));
                }

                run("seq 1 20");
                wait_for_text(&client, first, "181920");
                let to = ScrollTo::Prompt(SearchDir::Backward);
                client.call(Request::Scroll { pane: first, to }).unwrap();
                // A long prompt may wrap the line at a blank, which is then left out.
                wait_for_text(&client, first, "seq");
                let output = client.call(Request::GetCommandOutput { pane: first });
                let lines: Vec<_> = (1..=20).map(|line| line.to_string()).collect();
                assert_eq!(output.unwrap(), Response::Text(lines.join("\n")));

                let to = ScrollTo::Bottom;
                client.call(Request::Scroll { pane: first, to }).unwrap();
                let command = "echo 'a;b %41 한글'";
                run(command);
                let start = Instant::now();
                loop {
                    let last = client.call(Request::GetCommand { pane: first }).unwrap();
                    if last == Response::Text(command.into()) {
                        break;
                    }
                    assert!(start.elapsed() < PATIENCE, "the last command is {last:?}");
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }
    std::fs::remove_dir_all(home).unwrap();
}

#[test]
fn notifications_and_finished_commands_reach_clients() {
    let (socket, _mux) = start("notify", Duration::from_secs(60));
    let (client, events) = attach(&socket);
    let script = r"printf '\033]7;file:///a%%20b\007\033]777;notify;Build;done\007\033]133;C\007\033]133;D;3\007'; exec cat";
    let pane = spawn(&client, &["/bin/sh", "-c", script]);
    let next = |kind| loop {
        let event = events.recv_timeout(PATIENCE).unwrap().unwrap();
        if event.kind() == kind {
            return event;
        }
    };
    let cwd = PathBuf::from("/a b");
    let moved = Event::CwdChanged {
        pane,
        cwd: cwd.clone(),
    };
    assert_eq!(next(EventKind::CwdChanged), moved);
    let Response::State { panes, .. } = client.call(Request::GetState).unwrap() else {
        panic!("expected the state");
    };
    assert_eq!(panes[0].cwd, Some(cwd));
    let (title, body) = ("Build".into(), "done".into());
    let notified = Event::Notify { pane, title, body };
    assert_eq!(next(EventKind::Notify), notified);
    let finished = next(EventKind::CommandFinished);
    let Event::CommandFinished { exit_code, .. } = finished else {
        panic!("{finished:?}");
    };
    assert_eq!((finished.pane(), exit_code), (Some(pane), Some(3)));
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn the_program_in_front_is_reported() {
    let (socket, _mux) = start("process", Duration::from_secs(60));
    let (client, events) = attach(&socket);
    let mut request = spawn_request(SpawnTarget::NewTab { window: None }, &[]);
    if let Request::SpawnPane { cmd, env, .. } = &mut request {
        *cmd = None;
        *env = vec![("SHELL".into(), "/bin/sh".into())];
    }
    let Response::Pane(pane) = client.call(request).unwrap() else {
        panic!("expected a pane");
    };
    let next = || loop {
        let event = events.recv_timeout(PATIENCE).unwrap().unwrap();
        if let Event::ProcessChanged { name, .. } = event {
            return name;
        }
    };
    let input = |data: &str| {
        let data = data.into();
        client.call(Request::Input { pane, data }).unwrap();
    };
    let shell = next();
    // Nothing is printed when `cat` takes over, long after the echo of this line.
    input("sleep 1; cat\r");
    // The shell may start others on its way to the prompt.
    while next() != "cat" {}
    let Response::State { panes, .. } = client.call(Request::GetState).unwrap() else {
        panic!("expected the state");
    };
    assert_eq!(panes[0].process, "cat");
    input("\x04");
    assert_eq!(next(), shell);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_typed_ssh_is_reported_until_it_ends() {
    let (socket, _mux) = start("ssh", Duration::from_secs(60));
    let (client, events) = attach(&socket);
    let mut request = spawn_request(SpawnTarget::NewTab { window: None }, &[]);
    if let Request::SpawnPane { cmd, env, .. } = &mut request {
        *cmd = None;
        *env = vec![("SHELL".into(), "/bin/sh".into())];
    }
    let Response::Pane(pane) = client.call(request).unwrap() else {
        panic!("expected a pane");
    };
    let next = || loop {
        let event = events.recv_timeout(PATIENCE).unwrap().unwrap();
        if let Event::SshChanged { ssh, .. } = event {
            return ssh;
        }
    };
    let input = |data: &str| {
        let data = data.into();
        client.call(Request::Input { pane, data }).unwrap();
    };
    // Never gets an answer, so it stays.
    input("ssh -F /dev/null -o 'ProxyCommand=sleep 60' nt-host\r");
    let args = [
        "ssh",
        "-F",
        "/dev/null",
        "-o",
        "ProxyCommand=sleep 60",
        "nt-host",
    ];
    let args = vec![args.map(str::to_owned).to_vec()];
    assert_eq!(next(), args);
    let Response::State { panes, .. } = client.call(Request::GetState).unwrap() else {
        panic!("expected the state");
    };
    assert_eq!(panes[0].ssh, args);
    input("\x03");
    assert!(next().is_empty());
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn an_ssh_typed_on_a_host_is_reported_until_its_prompt_is_back() {
    let (socket, _mux) = start("hops", Duration::from_secs(60));
    let (client, events) = attach(&socket);
    let back = std::env::temp_dir().join(format!("nt-hops-{}", std::process::id()));
    let _ = std::fs::remove_file(&back);
    let mut request = spawn_request(SpawnTarget::NewTab { window: None }, &[]);
    if let Request::SpawnPane { cmd, env, .. } = &mut request {
        *cmd = None;
        *env = vec![
            ("SHELL".into(), "/bin/sh".into()),
            ("BACK".into(), back.display().to_string()),
        ];
    }
    let Response::Pane(pane) = client.call(request).unwrap() else {
        panic!("expected a pane");
    };
    let next = || loop {
        let event = events.recv_timeout(PATIENCE).unwrap().unwrap();
        if let Event::SshChanged { ssh, .. } = event {
            return ssh;
        }
    };
    let input = |data: &str| {
        let data = data.into();
        client.call(Request::Input { pane, data }).unwrap();
    };
    let wait_for_line = |part: &str| {
        let begin = std::time::Instant::now();
        loop {
            let request = Request::GetFrame { pane, since: 0 };
            let Response::Frame(frame) = client.call(request).unwrap() else {
                panic!("expected a frame");
            };
            let mut lines = frame.changed.iter().map(|(_, row)| {
                let line: String = row.runs.iter().map(|run| run.text.as_str()).collect();
                line.trim().to_owned()
            });
            if let Some(line) = lines.find(|line| !line.is_empty() && line.contains(part)) {
                return line;
            }
            assert!(begin.elapsed() < PATIENCE, "no line with {part:?}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    // Otherwise the host's prompt ends up behind that of the shell here.
    wait_for_line("");
    // Stands in for the shell of a host: it shows a prompt, and once more when the file is there.
    let shell = r#"a=nt; printf \$a-a: >&2; until test -e \$BACK; do sleep 0.1; done"#;
    let shell = format!(r#"{shell}; printf \$a-a: >&2; sleep 60"#);
    input(&format!(
        "ssh -F /dev/null -o 'ProxyCommand=sh -c \"{shell}\"' nt-a\r"
    ));
    let first = next();
    assert_eq!(first.len(), 1);
    assert_eq!(wait_for_line("nt-a:"), "nt-a:");
    input("ssh -p 2222 'nt-b'\r");
    let hop = ["ssh", "-p", "2222", "nt-b"].map(str::to_owned).to_vec();
    assert_eq!(next(), [first[0].clone(), hop]);
    std::fs::write(&back, "").unwrap();
    assert_eq!(next(), first);
    std::fs::remove_file(&back).unwrap();
}

#[test]
fn panes_move_between_tabs() {
    let (socket, _mux) = start("move", Duration::from_secs(60));
    let (client, _events) = attach(&socket);
    let first = spawn(&client, &["/bin/cat"]);
    let second = spawn(&client, &["/bin/cat"]);
    let before = tabs(&client);
    let move_to = |pane, target| client.call(Request::MovePane { pane, target });
    let beside = |pane, ratio| SpawnTarget::Split {
        pane,
        dir: SplitDir::Down,
        ratio,
    };

    for (pane, target) in [
        (first, beside(first, 0.5)),
        (first, beside(999, 0.5)),
        (999, beside(first, 0.5)),
        (999, SpawnTarget::NewTab { window: None }),
        (first, beside(second, 1.)),
    ] {
        assert!(move_to(pane, target).is_err());
    }
    // A pane alone in its tab stays there.
    move_to(first, SpawnTarget::NewTab { window: None }).unwrap();
    assert_eq!(tabs(&client), before);

    // The emptied tab goes away.
    move_to(first, beside(second, 0.3)).unwrap();
    let joined = tabs(&client);
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0].id, before[1].id);
    assert_eq!(joined[0].layout.panes(), [second, first]);
    assert_eq!(joined[0].layout.ratios(), [0.3]);

    // Within one tab.
    move_to(second, beside(first, 0.6)).unwrap();
    assert_eq!(tabs(&client)[0].layout.panes(), [first, second]);

    move_to(first, SpawnTarget::NewTab { window: None }).unwrap();
    let panes: Vec<_> = tabs(&client).iter().map(|tab| tab.layout.panes()).collect();
    assert_eq!(panes, [[second], [first]]);
}

#[test]
fn tabs_belong_to_windows() {
    let (socket, _mux) = start("windows", Duration::from_secs(60));
    let (client, _events) = attach(&socket);
    let open = |window| {
        let target = SpawnTarget::NewTab { window };
        client.call(spawn_request(target, &["/bin/cat"]))
    };
    let first = spawn(&client, &["/bin/cat"]);
    let window = tabs(&client)[0].window;
    open(Some(window)).unwrap();
    assert!(open(Some(999)).is_err());
    open(None).unwrap();
    let windows = || -> Vec<_> { tabs(&client).iter().map(|tab| tab.window).collect() };
    let other = windows()[2];
    assert_ne!(other, window);
    assert_eq!(windows(), [window, window, other]);

    let move_to = |window| {
        let target = SpawnTarget::NewTab { window };
        client.call(Request::MovePane {
            pane: first,
            target,
        })
    };
    assert!(move_to(Some(999)).is_err());
    move_to(Some(other)).unwrap();
    assert_eq!(windows(), [window, other, other]);
    move_to(None).unwrap();
    let moved = windows();
    assert_eq!(moved[..2], [window, other]);
    assert!(![window, other].contains(&moved[2]));
    // Already alone in its window.
    move_to(None).unwrap();
    assert_eq!(windows(), moved);
}

#[test]
fn toggling_the_quick_terminal_reaches_the_gui() {
    let (socket, _mux) = start("toggle", Duration::from_secs(60));
    let (cli, _cli_events) = connect(&socket, ClientRole::Cli);
    assert!(cli.call(Request::ToggleQuick).is_err());

    let (_gui, events) = attach(&socket);
    cli.call(Request::ToggleQuick).unwrap();
    let event = events.recv_timeout(PATIENCE).unwrap();
    assert_eq!(event, Some(Event::QuickToggled));
}

#[test]
fn others_hear_that_a_gui_attached() {
    let (socket, _mux) = start("attached", Duration::from_secs(60));
    let (cli, events) = connect(&socket, ClientRole::Cli);
    cli.call(Request::Subscribe {
        panes: PaneFilter::All,
        events: vec![EventKind::GuiAttached],
    })
    .unwrap();
    let (_other, _other_events) = connect(&socket, ClientRole::Cli);
    let wait = Duration::from_millis(200);
    assert!(events.recv_timeout(wait).is_err());
    let _gui = attach(&socket);
    let event = events.recv_timeout(PATIENCE).unwrap();
    assert_eq!(event, Some(Event::GuiAttached));
}

#[test]
fn the_quick_terminal_opens_by_its_id_and_moves_to_a_window() {
    let (socket, _mux) = start("quick", Duration::from_secs(60));
    let (client, _events) = attach(&socket);
    let target = SpawnTarget::NewTab {
        window: Some(mux_protocol::QUICK_WINDOW),
    };
    let response = client.call(spawn_request(target, &["/bin/cat"])).unwrap();
    let Response::Pane(pane) = response else {
        panic!("expected a pane");
    };
    assert_eq!(tabs(&client)[0].window, mux_protocol::QUICK_WINDOW);
    let target = SpawnTarget::NewTab { window: None };
    client.call(Request::MovePane { pane, target }).unwrap();
    let tabs = tabs(&client);
    assert_eq!(tabs.len(), 1);
    assert_ne!(tabs[0].window, mux_protocol::QUICK_WINDOW);
}

#[test]
fn a_tab_is_rearranged_only_with_its_own_panes() {
    let (socket, _mux) = start("layout", Duration::from_secs(60));
    let (client, _events) = attach(&socket);
    let first = spawn(&client, &["/bin/cat"]);
    let dir = SplitDir::Right;
    let target = SpawnTarget::Split {
        pane: first,
        dir,
        ratio: 0.5,
    };
    let response = client.call(spawn_request(target, &["/bin/cat"])).unwrap();
    let Response::Pane(second) = response else {
        panic!("expected a pane");
    };
    let tab = tabs(&client)[0].id;
    let layout = |a, b, ratio| {
        let mut tree = SplitTree::Pane(a);
        assert!(tree.split(a, b, SplitDir::Down, ratio));
        tree
    };
    let set = |tab, layout| client.call(Request::SetLayout { tab, layout });

    let wanted = layout(second, first, 0.3);
    assert_eq!(set(tab, wanted.clone()).unwrap(), Response::Ok);
    for (tab, layout) in [
        (tab, layout(first, second, 1.)),
        (tab, layout(first, first, 0.5)),
        (tab, layout(first, 999, 0.5)),
        (tab, SplitTree::Pane(first)),
        (999, layout(first, second, 0.5)),
    ] {
        assert!(set(tab, layout).is_err());
    }
    assert_eq!(tabs(&client)[0].layout, wanted);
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
fn a_failed_connection_stays_until_a_key_or_closing() {
    let (socket, _mux) = start("failed", Duration::from_secs(60));
    let (client, events) = attach(&socket);
    let connect = |script: &str| {
        let target = SpawnTarget::NewTab { window: None };
        let mut request = spawn_request(target, &["/bin/sh", "-c", script]);
        if let Request::SpawnPane { host, .. } = &mut request {
            *host = Some("web".into());
        }
        match client.call(request).unwrap() {
            Response::Pane(pane) => pane,
            other => panic!("{other:?}"),
        }
    };
    let wait_for_end = |pane, wanted| loop {
        if let Some(Event::Exited { pane: id, code }) = events.recv_timeout(PATIENCE).unwrap() {
            assert_eq!((id, code), (pane, wanted));
            break;
        }
    };
    let key = |pane| Request::Input {
        pane,
        data: b"x".to_vec(),
    };
    let close = |pane| Request::ClosePanes {
        panes: vec![pane],
        force: false,
    };
    for end in [&key as &dyn Fn(PaneId) -> Request, &close] {
        let pane = connect("echo refused; exit 255");
        wait_for_text(&client, pane, "The connection failed.");
        wait_for_text(&client, pane, "refused");
        loop {
            let event = events.recv_timeout(PATIENCE).unwrap();
            if let Some(Event::Disconnected { pane: id, .. }) = event {
                assert_eq!(id, pane);
                break;
            }
        }
        client.call(end(pane)).unwrap();
        wait_for_end(pane, 255);
    }
    // The host's shell ended with the status of its last command, so there is nothing to explain.
    wait_for_end(connect("exit 1"), 1);
}

#[test]
fn kept_sessions_outlive_the_gui_until_the_last_one_ends() {
    let grace = Duration::from_millis(300);
    let (socket, mux) = start("keep-alive", grace);
    let (client, events) = attach(&socket);
    let pane = spawn(&client, &["/bin/cat"]);
    client
        .call(Request::Configure {
            shell: None,
            scrollback: 100,
            shell_integration: false,
            encoding: "UTF-8".into(),
            mcp: mux_protocol::McpSettings::default(),
            recording: mux_protocol::RecordingSettings::default(),
            keep_alive: true,
            restore_scrollback: true,
            parallel_transfers: 3,
        })
        .unwrap();
    drop((client, events));
    thread::sleep(grace * 3);
    assert!(!mux.is_finished());

    let (client, events) = attach(&socket);
    client
        .call(Request::ClosePanes {
            panes: vec![pane],
            force: true,
        })
        .unwrap();
    drop((client, events));
    wait_for_end(mux);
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

#[test]
fn saved_sessions_open_again_with_new_shells() {
    let configure = || Request::Configure {
        shell: Some("/bin/sh".into()),
        scrollback: 100,
        shell_integration: false,
        encoding: "UTF-8".into(),
        mcp: mux_protocol::McpSettings::default(),
        recording: mux_protocol::RecordingSettings::default(),
        keep_alive: true,
        restore_scrollback: true,
        parallel_transfers: 3,
    };
    let (socket, mux) = start("save", PATIENCE);
    let (client, events) = attach(&socket);
    client.call(configure()).unwrap();
    let script = "printf '\\033]7;file:///usr\\007before'; exec cat";
    let first = spawn(&client, &["/bin/sh", "-c", script]);
    wait_for_text(&client, first, "before");
    let split = SpawnTarget::Split {
        pane: first,
        dir: SplitDir::Down,
        ratio: 0.3,
    };
    client.call(spawn_request(split, &["/bin/cat"])).unwrap();
    let rename = |tab, name: &str| {
        let name = name.into();
        client.call(Request::RenameTab { tab, name })
    };
    let tab = tabs(&client)[0].id;
    assert!(rename(999, "build").is_err());
    rename(tab, " my\nbuild ").unwrap();
    assert_eq!(tabs(&client)[0].name.as_deref(), Some("mybuild"));
    let layout = tabs(&client);
    drop((client, events));

    let saved = socket.with_extension("sessions");
    let begin = Instant::now();
    while !saved.join("layout").exists() {
        assert!(begin.elapsed() < PATIENCE, "nothing was saved");
        thread::sleep(Duration::from_millis(10));
    }
    // As if the first mux had been cut off here.
    let name = format!("nt-restore-{}.sessions", std::process::id());
    let copy = std::env::temp_dir().join(name);
    let _ = std::fs::remove_dir_all(&copy);
    std::fs::create_dir(&copy).unwrap();
    for file in std::fs::read_dir(&saved).unwrap() {
        let file = file.unwrap();
        // One that is still being cleaned up may be gone.
        let _ = std::fs::copy(file.path(), copy.join(file.file_name()));
    }
    let (client, _events) = attach(&socket);
    client.call(Request::Shutdown).unwrap();
    wait_for_end(mux);
    assert!(
        !saved.exists(),
        "sessions that were ended must not come back"
    );

    let (socket, mux) = start("restore", PATIENCE);
    let (client, _events) = attach(&socket);
    client.call(configure()).unwrap();
    assert_eq!(tabs(&client), layout);
    wait_for_text(&client, first, "before");
    client
        .call(Request::Input {
            pane: first,
            data: b"echo in-$PWD\r".to_vec(),
        })
        .unwrap();
    wait_for_text(&client, first, "in-/usr");
    // New panes must not get the number of an old one.
    let next = spawn(&client, &["/bin/cat"]);
    assert!(tabs(&client).len() == 2 && next > first);
    client.call(Request::Shutdown).unwrap();
    wait_for_end(mux);
    assert!(!copy.exists());
}
