//! Against a small FTP server that keeps its files in memory.

use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
};
use transfer::{Control, FtpLogin, Outcome, Remote};

#[derive(Default)]
struct Server {
    /// Directories have no content.
    files: Mutex<BTreeMap<String, Option<Vec<u8>>>>,
    commands: Mutex<Vec<String>>,
    /// Knows neither `MLSD` nor `SIZE` nor `MDTM`, and does not replace a file with another one.
    is_old: bool,
}

impl Server {
    fn start(is_old: bool) -> (Arc<Self>, u16) {
        let server = Arc::new(Self {
            is_old,
            ..Self::default()
        });
        for dir in ["/", "/home", "/home/src"] {
            server.files.lock().unwrap().insert(dir.into(), None);
        }
        server.put("/home/b.txt", b"12345");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = server.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let server = shared.clone();
                thread::spawn(move || server.serve(stream.unwrap()));
            }
        });
        (server, port)
    }

    fn put(&self, path: &str, data: &[u8]) {
        let mut files = self.files.lock().unwrap();
        files.insert(path.into(), Some(data.into()));
    }

    fn get(&self, path: &str) -> Option<Vec<u8>> {
        self.files.lock().unwrap().get(path).cloned().flatten()
    }

    fn paths(&self) -> Vec<String> {
        self.files.lock().unwrap().keys().cloned().collect()
    }

    fn serve(&self, stream: TcpStream) {
        let mut output = stream.try_clone().unwrap();
        let mut say = |line: &str| output.write_all(format!("{line}\r\n").as_bytes());
        let (mut cwd, mut from) = (String::from("/home"), String::new());
        let mut data = None::<TcpListener>;
        let mut skip = 0;
        say("220 ready").unwrap();
        for line in BufReader::new(stream).lines() {
            let Ok(line) = line else { return };
            self.commands.lock().unwrap().push(line.clone());
            let (command, arg) = line.split_once(' ').unwrap_or((&line, ""));
            let path = match arg.starts_with('/') {
                true => arg.to_owned(),
                false => format!("{}/{arg}", cwd.trim_end_matches('/')),
            };
            let found = self.files.lock().unwrap().get(&path).cloned();
            let answer = match command {
                "USER" => "331 password".into(),
                "PASS" if arg == "secret" => "230 welcome".into(),
                "PASS" => "530 Wrong password".into(),
                "NOOP" | "TYPE" => "200 ok".into(),
                "SITE" if !self.is_old => "200 ok".into(),
                "PWD" => format!("257 \"{cwd}\""),
                "CWD" if found == Some(None) => {
                    cwd = path;
                    "250 ok".into()
                }
                "PASV" => {
                    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
                    let port = listener.local_addr().unwrap().port();
                    data = Some(listener);
                    // Like a server that does not know its address on the internet.
                    format!("227 ok (192,0,2,1,{},{})", port >> 8, port & 255)
                }
                "MLSD" | "SIZE" | "MLST" | "MDTM" if self.is_old => "500 what?".into(),
                "MLSD" | "LIST" => {
                    let listing = self.listing(&cwd);
                    say("150 here").unwrap();
                    let (mut data, _) = data.take().unwrap().accept().unwrap();
                    data.write_all(listing.as_bytes()).unwrap();
                    "226 done".into()
                }
                "SIZE" if let Some(Some(file)) = &found => format!("213 {}", file.len()),
                "MDTM" if matches!(found, Some(Some(_))) => "213 20201105000000".into(),
                "REST" => {
                    skip = arg.parse().unwrap();
                    "350 go on".into()
                }
                "RETR" if let Some(Some(file)) = &found => {
                    say("150 here").unwrap();
                    let (mut data, _) = data.take().unwrap().accept().unwrap();
                    let _ = data.write_all(&file[std::mem::take(&mut skip)..]);
                    "226 done".into()
                }
                "STOR" | "APPE" => {
                    say("150 go on").unwrap();
                    let (mut data, _) = data.take().unwrap().accept().unwrap();
                    let old = found.flatten().filter(|_| command == "APPE");
                    let mut file = old.unwrap_or_default();
                    let _ = data.read_to_end(&mut file);
                    self.put(&path, &file);
                    "226 done".into()
                }
                "MKD" if found.is_none() => {
                    self.files.lock().unwrap().insert(path.clone(), None);
                    format!("257 \"{path}\"")
                }
                "DELE" if matches!(found, Some(Some(_))) => {
                    self.files.lock().unwrap().remove(&path);
                    "250 ok".into()
                }
                "RMD" if self.paths().iter().any(|other| is_in(&path, other)) => {
                    "550 Not empty".into()
                }
                "RMD" if found == Some(None) => {
                    self.files.lock().unwrap().remove(&path);
                    "250 ok".into()
                }
                "RNFR" if found.is_some() => {
                    from = path;
                    "350 to what?".into()
                }
                "RNTO" if found.is_some() && self.is_old => "553 There is one".into(),
                "RNTO" => {
                    let mut files = self.files.lock().unwrap();
                    let file = files.remove(&from).unwrap();
                    files.insert(path, file);
                    "250 ok".into()
                }
                "CWD" | "SIZE" | "RETR" | "MKD" | "DELE" | "RMD" | "RNFR" => {
                    "550 No such file".into()
                }
                _ => "502 not here".into(),
            };
            if say(&answer).is_err() {
                return;
            }
        }
    }

    fn listing(&self, dir: &str) -> String {
        let files = self.files.lock().unwrap();
        let files = files.iter().filter(|(path, _)| is_in(dir, path));
        let lines = files.map(|(path, file)| {
            let name = path.rsplit('/').next().unwrap();
            let size = file.as_ref().map_or(0, Vec::len);
            match (self.is_old, file) {
                (true, None) => format!("drwxr-xr-x 1 me us 0 Nov 5 2020 {name}\r\n"),
                (true, _) => format!("-rw-r--r-- 1 me us {size} Nov 5 2020 {name}\r\n"),
                (false, None) => format!("type=dir;modify=20201105000000; {name}\r\n"),
                (false, _) => format!("type=file;size={size};modify=20201105000000; {name}\r\n"),
            }
        });
        let above = if self.is_old { "" } else { "type=pdir; ..\r\n" };
        above.to_owned() + &lines.collect::<String>()
    }
}

/// Directly, and not further below.
fn is_in(dir: &str, path: &str) -> bool {
    path.rsplit_once('/').is_some_and(|(parent, name)| {
        !name.is_empty() && (parent == dir || parent.is_empty() && dir == "/")
    })
}

fn login(port: u16, password: &str, tls: bool) -> FtpLogin {
    FtpLogin {
        host: "127.0.0.1".into(),
        port,
        user: "me".into(),
        password: password.into(),
        tls,
    }
}

fn directory(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nt-ftp-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn directories_can_be_listed_and_changed() {
    for is_old in [false, true] {
        let (server, port) = Server::start(is_old);
        let remote = Remote::connect_ftp(login(port, "secret", false))
            .await
            .unwrap();
        let listing = remote.list("~").await.unwrap();
        assert_eq!(listing.path, "/home");
        let files = listing.files.iter();
        let files: Vec<_> = files
            .map(|file| (file.name.as_str(), file.is_dir, file.size))
            .collect();
        assert_eq!(files, [("src", true, 0), ("b.txt", false, 5)]);
        assert!(listing.files[1].modified.is_some());
        assert_eq!(remote.list("src").await.unwrap().path, "/home/src");
        assert!(remote.list("/missing").await.is_err());

        remote.create_dir("/home/new").await.unwrap();
        remote
            .rename("/home/b.txt", "/home/new/c.txt")
            .await
            .unwrap();
        let taken = remote.rename("/home/new/c.txt", "/home/src").await;
        assert_eq!(taken.unwrap_err().to_string(), "/home/src already exists");
        let full = remote.remove("/home/new").await.unwrap_err();
        assert_eq!(full.to_string(), "550 Not empty");
        remote.remove("/home/new/c.txt").await.unwrap();
        remote.remove("/home/new").await.unwrap();
        assert_eq!(server.paths(), ["/", "/home", "/home/src"]);
    }
}

#[tokio::test]
async fn files_arrive_whole_and_replace_only_when_told() {
    let dir = directory("copy");
    let data: Vec<u8> = (0..3_000_000_u32)
        .map(|index| (index % 251) as u8)
        .collect();
    let (from, back) = (dir.join("big"), dir.join("back"));
    fs::write(&from, &data).unwrap();
    for is_old in [false, true] {
        let (server, port) = Server::start(is_old);
        let remote = Remote::connect_ftp(login(port, "secret", false))
            .await
            .unwrap();
        let never = Control::default();
        let last = Mutex::new((0, 0));
        let progress = |done, total| *last.lock().unwrap() = (done, total);

        let to = "/home/b.txt";
        let sent = remote.upload(&from, to, false, &never, progress).await;
        // The file on the server is from 2020, which old servers do not tell.
        assert_eq!(sent.unwrap(), Outcome::Exists { is_newer: !is_old });
        assert_eq!(server.get(to).unwrap(), b"12345");
        let sent = remote.upload(&from, to, true, &never, progress).await;
        assert_eq!(sent.unwrap(), Outcome::Done);
        assert_eq!(*last.lock().unwrap(), (3_000_000, 3_000_000));
        assert!(server.get(to).unwrap() == data);

        fs::write(&back, "old").unwrap();
        let got = remote.download(to, &back, false, &never, progress).await;
        assert_eq!(got.unwrap(), Outcome::Exists { is_newer: false });
        assert_eq!(fs::read(&back).unwrap(), b"old");
        // Two at the same time need two connections.
        let other = dir.join("other");
        let (got, also) = tokio::join!(
            remote.download(to, &back, true, &never, progress),
            remote.download(to, &other, true, &never, |_, _| {}),
        );
        assert_eq!(
            (got.unwrap(), also.unwrap()),
            (Outcome::Done, Outcome::Done)
        );
        assert!(fs::read(&back).unwrap() == data && fs::read(&other).unwrap() == data);

        // What was cancelled leaves nothing behind, and the connection still works.
        let cancelled = Control::default();
        cancelled.cancel.cancel();
        let to = "/home/never";
        let sent = remote.upload(&from, to, false, &cancelled, |_, _| {}).await;
        assert_eq!(sent.unwrap(), Outcome::Cancelled);
        let never_here = dir.join("never");
        let got = remote
            .download("/home/b.txt", &never_here, false, &cancelled, |_, _| {})
            .await;
        assert_eq!(got.unwrap(), Outcome::Cancelled);
        let missing = remote
            .download("/home/missing", &never_here, false, &never, |_, _| {})
            .await;
        assert!(missing.is_err());
        assert_eq!(server.paths(), ["/", "/home", "/home/b.txt", "/home/src"]);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_paused_copy_goes_on_where_it_was() {
    let dir = directory("pause");
    let data: Vec<u8> = (0..3_000_000_u32)
        .map(|index| (index % 251) as u8)
        .collect();
    let (from, back) = (dir.join("big"), dir.join("back"));
    fs::write(&from, &data).unwrap();
    for is_old in [false, true] {
        let (server, port) = Server::start(is_old);
        let remote = Remote::connect_ftp(login(port, "secret", false))
            .await
            .unwrap();
        let to = "/home/big";

        let control = Control::default();
        let pause = |_, _| control.pause.cancel();
        let sent = remote.upload(&from, to, false, &control, pause).await;
        let Outcome::Paused(kept) = sent.unwrap() else {
            panic!("the upload was not paused");
        };
        assert!(server.get(to).is_none());
        let control = Control {
            resume: Some(kept),
            ..Control::default()
        };
        let sent = remote.upload(&from, to, false, &control, |_, _| {}).await;
        assert_eq!(sent.unwrap(), Outcome::Done);
        assert!(server.get(to).unwrap() == data);

        let control = Control::default();
        let pause = |_, _| control.pause.cancel();
        let got = remote.download(to, &back, false, &control, pause).await;
        let Outcome::Paused(kept) = got.unwrap() else {
            panic!("the download was not paused");
        };
        assert!(!back.exists());
        let control = Control {
            resume: Some(kept),
            ..Control::default()
        };
        let got = remote.download(to, &back, false, &control, |_, _| {}).await;
        assert_eq!(got.unwrap(), Outcome::Done);
        assert!(fs::read(&back).unwrap() == data);
        fs::remove_file(&back).unwrap();

        // A server that cannot tell whether the file is the same sends all of it again.
        let commands = server.commands.lock().unwrap().clone();
        for command in ["APPE", "REST"] {
            let is_used = commands.iter().any(|line| line.starts_with(command));
            assert_eq!(is_used, !is_old, "{command}");
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn permissions_are_changed_where_the_server_can() {
    for is_old in [false, true] {
        let (server, port) = Server::start(is_old);
        let remote = Remote::connect_ftp(login(port, "secret", false))
            .await
            .unwrap();
        let changed = remote.set_mode("/home/b.txt", 0o640).await;
        assert_eq!(changed.is_err(), is_old);
        let commands = server.commands.lock().unwrap().clone();
        let wanted = "SITE CHMOD 640 /home/b.txt";
        assert!(commands.iter().any(|line| line == wanted), "{commands:?}");
    }
}

#[tokio::test]
async fn a_password_is_never_sent_without_the_wanted_encryption() {
    let (server, port) = Server::start(false);
    let refused = Remote::connect_ftp(login(port, "secret", true)).await;
    let error = format!("{:#}", refused.err().unwrap());
    assert!(error.contains("no encrypted connection"), "{error}");
    let commands = server.commands.lock().unwrap().clone();
    assert!(
        commands.iter().all(|line| line.starts_with("AUTH")),
        "{commands:?}"
    );

    let refused = Remote::connect_ftp(login(port, "wrong", false)).await;
    assert_eq!(refused.err().unwrap().to_string(), "530 Wrong password");
}
