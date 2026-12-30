//! Against a small FTP server that keeps its files in memory.

mod ftp_server;

use ftp_server::Server;
use std::{fs, path::PathBuf, sync::Mutex};
use transfer::{Control, FtpLogin, Outcome, Remote};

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
