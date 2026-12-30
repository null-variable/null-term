//! Files over the SFTP server of the system, without `ssh` in between.
#![cfg(unix)]

use ipc::{Client, Listener};
use mux_protocol::{
    ClientRole, Direction, Event, EventKind, FilesRequest, PaneFilter, RemoteId, Request, Response,
    Transfer, TransferState,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

const PATIENCE: Duration = Duration::from_secs(10);

fn start(name: &str) -> PathBuf {
    let socket = std::env::temp_dir().join(format!("nt-{name}-{}.sock", std::process::id()));
    let listener = Listener::bind(&socket).unwrap();
    let path = socket.clone();
    thread::spawn(move || mux::serve(listener, path, PATIENCE));
    socket
}

fn attach(socket: &Path, role: ClientRole) -> (Client, Receiver<Transfer>) {
    let (sender, transfers) = mpsc::channel();
    let client = Client::connect(socket, role, move |event| {
        if let Some(Event::TransferChanged(transfer)) = event {
            let _ = sender.send(transfer);
        }
    })
    .unwrap();
    client
        .call(Request::Subscribe {
            panes: PaneFilter::All,
            events: vec![EventKind::TransferChanged],
        })
        .unwrap();
    (client, transfers)
}

fn connect_request() -> Request {
    let places = [
        "/usr/libexec/sftp-server",
        "/usr/lib/openssh/sftp-server",
        "/usr/lib/ssh/sftp-server",
        "/usr/libexec/openssh/sftp-server",
    ];
    let place = places.iter().find(|place| Path::new(place).exists());
    Request::Files(FilesRequest::Connect {
        cmd: vec![place.expect("OpenSSH has an SFTP server").to_string()],
        env: Vec::new(),
    })
}

fn connect(client: &Client) -> RemoteId {
    match client.call(connect_request()).unwrap() {
        Response::Remote(remote) => remote,
        other => panic!("{other:?}"),
    }
}

fn list(client: &Client, remote: RemoteId, path: &Path) -> io::Result<Vec<String>> {
    let path = path.to_str().unwrap().into();
    let request = Request::Files(FilesRequest::List { remote, path });
    client.call(request).map(|response| match response {
        Response::Listing(listing) => listing.files.into_iter().map(|file| file.name).collect(),
        other => panic!("{other:?}"),
    })
}

fn wait_for_end(transfers: &Receiver<Transfer>) -> Transfer {
    loop {
        let transfer = transfers.recv_timeout(PATIENCE).unwrap();
        if transfer.state.is_over() {
            return transfer;
        }
    }
}

#[test]
fn transfers_can_be_paused() {
    let socket = start("pause");
    let dir = std::env::temp_dir().join(format!("nt-pause-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    // Large enough to be still under way when the pause arrives.
    let data: Vec<u8> = (0..64_000_000_u32)
        .map(|index| (index % 251) as u8)
        .collect();
    fs::write(dir.join("a"), &data).unwrap();
    let (client, transfers) = attach(&socket, ClientRole::Gui);
    let remote = connect(&client);
    let wait_for = |wanted: TransferState| {
        loop {
            let transfer = transfers.recv_timeout(PATIENCE).unwrap();
            if transfer.state == wanted {
                return transfer;
            }
            assert!(!transfer.state.is_over(), "{transfer:?}");
        }
    };
    let begin = || {
        let request = Request::Files(FilesRequest::Copy {
            remote,
            direction: Direction::Upload,
            local: dir.join("a"),
            path: dir.join("b").to_str().unwrap().into(),
            replace: false,
        });
        let Response::Transfer(transfer) = client.call(request).unwrap() else {
            panic!("no transfer");
        };
        wait_for(TransferState::Running);
        let pause = Request::Files(FilesRequest::Pause { transfer });
        client.call(pause).unwrap();
        wait_for(TransferState::Paused);
        transfer
    };

    let transfer = begin();
    assert!(!dir.join("b").exists());
    let resume = Request::Files(FilesRequest::Resume { transfer });
    client.call(resume).unwrap();
    let done = wait_for(TransferState::Done);
    assert_eq!(done.done_bytes, 64_000_000);
    assert!(fs::read(dir.join("b")).unwrap() == data);

    // A paused one can be given up, which leaves nothing behind.
    fs::remove_file(dir.join("b")).unwrap();
    let transfer = begin();
    let cancel = Request::Files(FilesRequest::Cancel { transfer });
    client.call(cancel).unwrap();
    wait_for(TransferState::Cancelled);
    assert_eq!(list(&client, remote, &dir).unwrap(), ["a"]);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn transfers_wait_for_their_turn() {
    let socket = start("turns");
    let dir = std::env::temp_dir().join(format!("nt-turns-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("a"), vec![7; 8_000_000]).unwrap();
    let (client, transfers) = attach(&socket, ClientRole::Gui);
    // Also counts for connections that are already there.
    let remote = connect(&client);
    let configure = |parallel_transfers| {
        client.call(Request::Configure {
            shell: None,
            scrollback: 100,
            shell_integration: false,
            encoding: "UTF-8".into(),
            mcp: Default::default(),
            recording: Default::default(),
            keep_alive: false,
            restore_scrollback: true,
            parallel_transfers,
        })
    };
    assert!(configure(0).is_err());
    configure(1).unwrap();
    for name in ["b", "c", "d"] {
        let request = Request::Files(FilesRequest::Copy {
            remote,
            direction: Direction::Upload,
            local: dir.join("a"),
            path: dir.join(name).to_str().unwrap().into(),
            replace: false,
        });
        client.call(request).unwrap();
    }
    let (mut running, mut done) = (None, 0);
    while done < 3 {
        let transfer = transfers.recv_timeout(PATIENCE).unwrap();
        match transfer.state {
            TransferState::Waiting => {}
            TransferState::Running => {
                assert_eq!(*running.get_or_insert(transfer.id), transfer.id);
            }
            TransferState::Done => {
                assert_eq!(running.take(), Some(transfer.id));
                done += 1;
            }
            _ => panic!("{transfer:?}"),
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn files_go_both_ways_and_only_the_gui_may_ask() {
    let socket = start("files");
    let dir = std::env::temp_dir().join(format!("nt-files-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let data = vec![7; 1_000_000];
    fs::write(dir.join("a"), &data).unwrap();
    let (client, transfers) = attach(&socket, ClientRole::Gui);
    let remote = connect(&client);
    assert_eq!(list(&client, remote, &dir).unwrap(), ["a"]);

    let copy = |direction, local: &str, path: &str| {
        let request = Request::Files(FilesRequest::Copy {
            remote,
            direction,
            local: dir.join(local),
            path: dir.join(path).to_str().unwrap().into(),
            replace: false,
        });
        assert!(matches!(
            client.call(request).unwrap(),
            Response::Transfer(_)
        ));
        wait_for_end(&transfers)
    };
    let sent = copy(Direction::Upload, "a", "b");
    assert_eq!(sent.state, TransferState::Done);
    assert_eq!((sent.done_bytes, sent.total_bytes), (1_000_000, 1_000_000));
    // The same as in a listing, so that a client notices when somebody else writes the file.
    let modified = fs::metadata(dir.join("b")).unwrap().modified().unwrap();
    let modified = modified.duration_since(std::time::UNIX_EPOCH).unwrap();
    assert_eq!(sent.modified, Some(modified.as_secs() as u32));
    assert_eq!(
        copy(Direction::Download, "c", "b").state,
        TransferState::Done
    );
    assert!(fs::read(dir.join("c")).unwrap() == data);
    assert_eq!(
        copy(Direction::Upload, "a", "b").state,
        TransferState::Exists { is_newer: false }
    );
    let failed = copy(Direction::Download, "d", "missing").state;
    assert!(matches!(failed, TransferState::Failed { .. }), "{failed:?}");
    match client.call(Request::GetState).unwrap() {
        Response::State { transfers, .. } => assert_eq!(transfers, []),
        other => panic!("{other:?}"),
    }

    let (cli, _events) = attach(&socket, ClientRole::Cli);
    assert!(cli.call(connect_request()).is_err());
    assert!(list(&cli, remote, &dir).is_err());

    // The connection was that of the first client.
    let (other, _events) = attach(&socket, ClientRole::Gui);
    drop(client);
    let start = std::time::Instant::now();
    while list(&other, remote, &dir).is_ok() {
        assert!(start.elapsed() < PATIENCE, "still connected");
        thread::sleep(Duration::from_millis(10));
    }
    fs::remove_dir_all(dir).unwrap();
}
