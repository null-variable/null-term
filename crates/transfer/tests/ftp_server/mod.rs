//! A small FTP server that keeps its files in memory. The tests of `null-term` use it as well.

use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

#[derive(Default)]
pub struct Server {
    /// Directories have no content.
    files: Mutex<BTreeMap<String, Option<Vec<u8>>>>,
    pub commands: Mutex<Vec<String>>,
    /// Whether it takes no more files.
    pub is_full: AtomicBool,
    /// Knows neither `MLSD` nor `SIZE` nor `MDTM`, and does not replace a file with another one.
    is_old: bool,
}

impl Server {
    pub fn start(is_old: bool) -> (Arc<Self>, u16) {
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

    pub fn put(&self, path: &str, data: &[u8]) {
        let mut files = self.files.lock().unwrap();
        files.insert(path.into(), Some(data.into()));
    }

    pub fn get(&self, path: &str) -> Option<Vec<u8>> {
        self.files.lock().unwrap().get(path).cloned().flatten()
    }

    pub fn paths(&self) -> Vec<String> {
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
                "STOR" | "APPE" if self.is_full.load(Ordering::Relaxed) => "552 No space".into(),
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
