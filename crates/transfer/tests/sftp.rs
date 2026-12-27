//! Against the SFTP server of the system, without `ssh` in between.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::Mutex,
};
use transfer::{Control, Outcome, Remote};

fn server() -> Vec<String> {
    let places = [
        "/usr/libexec/sftp-server",
        "/usr/lib/openssh/sftp-server",
        "/usr/lib/ssh/sftp-server",
        "/usr/libexec/openssh/sftp-server",
    ];
    let place = places.iter().find(|place| Path::new(place).exists());
    vec![place.expect("OpenSSH has an SFTP server").to_string()]
}

fn directory(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nt-sftp-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().into()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn names(dir: &Path) -> Vec<String> {
    let files = fs::read_dir(dir).unwrap().flatten();
    let mut names: Vec<_> = files
        .map(|file| file.file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn directories_can_be_listed_and_changed() {
    let dir = directory("list");
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("b.txt"), "12345").unwrap();
    symlink("src", dir.join("Link")).unwrap();
    symlink("nowhere", dir.join("a-broken")).unwrap();
    let remote = Remote::connect(&server(), &[]).await.unwrap();

    let listing = remote.list(&text(&dir.join("src/.."))).await.unwrap();
    assert_eq!(listing.path, text(&dir));
    let files = listing.files.iter();
    let files: Vec<_> = files
        .map(|file| (file.name.as_str(), file.is_dir, file.is_link))
        .collect();
    assert_eq!(
        files,
        [
            ("Link", true, true),
            ("src", true, false),
            ("a-broken", false, true),
            ("b.txt", false, false),
        ]
    );
    assert_eq!(listing.files[3].size, 5);
    assert!(listing.files[3].modified.is_some());

    let path = |name: &str| text(&dir.join(name));
    remote.create_dir(&path("new")).await.unwrap();
    remote
        .rename(&path("b.txt"), &path("new/c.txt"))
        .await
        .unwrap();
    assert!(remote.rename(&path("new"), &path("src")).await.is_err());
    assert!(remote.remove(&path("new")).await.is_err(), "not empty");
    // Only the link goes away.
    remote.remove(&path("Link")).await.unwrap();
    remote.remove(&path("new/c.txt")).await.unwrap();
    remote.remove(&path("new")).await.unwrap();
    assert_eq!(names(&dir), ["a-broken", "src"]);
    assert!(remote.list(&path("missing")).await.is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn files_arrive_whole_and_replace_only_when_told() {
    let dir = directory("copy");
    let (here, there) = (dir.join("here"), dir.join("there"));
    fs::create_dir(&here).unwrap();
    fs::create_dir(&there).unwrap();
    let data: Vec<u8> = (0..3_000_000_u32)
        .map(|index| (index % 251) as u8)
        .collect();
    fs::write(here.join("big"), &data).unwrap();
    let remote = Remote::connect(&server(), &[]).await.unwrap();
    let never = Control::default();
    let (from, to) = (here.join("big"), there.join("big"));

    let last = Mutex::new((0, 0));
    let progress = |done, total| *last.lock().unwrap() = (done, total);
    let sent = remote
        .upload(&from, &text(&to), false, &never, progress)
        .await;
    assert_eq!(sent.unwrap(), Outcome::Done);
    assert_eq!(*last.lock().unwrap(), (3_000_000, 3_000_000));
    assert!(fs::read(&to).unwrap() == data);

    // What is there stays, with its permissions even when replaced.
    fs::write(&to, "old").unwrap();
    fs::set_permissions(&to, fs::Permissions::from_mode(0o640)).unwrap();
    symlink("big", there.join("link")).unwrap();
    let link = text(&there.join("link"));
    let changed = |file: &Path, seconds| {
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        let file = fs::File::options().write(true).open(file).unwrap();
        file.set_modified(time).unwrap();
    };
    changed(&to, 1_000_000_000);
    for (seconds, is_newer) in [
        (999_999_999, false),
        (1_000_000_000, false),
        (1_000_000_001, true),
    ] {
        changed(&from, seconds);
        let sent = remote.upload(&from, &link, false, &never, |_, _| {}).await;
        assert_eq!(sent.unwrap(), Outcome::Exists { is_newer });
    }
    assert_eq!(fs::read(&to).unwrap(), b"old");
    let sent = remote.upload(&from, &link, true, &never, |_, _| {}).await;
    assert_eq!(sent.unwrap(), Outcome::Done);
    assert!(fs::read(&to).unwrap() == data);
    assert_eq!(mode(&to), 0o640);
    assert!(there.join("link").is_symlink());

    let back = here.join("back");
    let got = remote
        .download(&text(&to), &back, false, &never, |_, _| {})
        .await;
    assert_eq!(got.unwrap(), Outcome::Done);
    assert!(fs::read(&back).unwrap() == data);
    let got = remote
        .download(&text(&to), &back, false, &never, |_, _| {})
        .await;
    assert_eq!(got.unwrap(), Outcome::Exists { is_newer: false });
    changed(&back, 1_000_000_000);
    let got = remote
        .download(&text(&to), &back, false, &never, |_, _| {})
        .await;
    assert_eq!(got.unwrap(), Outcome::Exists { is_newer: true });

    // Nothing is left of what was given up.
    let cancel = Control::default();
    let stop = |_, _| cancel.cancel.cancel();
    let got = remote
        .download(&text(&to), &here.join("half"), false, &cancel, stop)
        .await;
    assert_eq!(got.unwrap(), Outcome::Cancelled);
    let cancel = Control::default();
    let stop = |_, _| cancel.cancel.cancel();
    let half = text(&there.join("half"));
    let sent = remote.upload(&from, &half, false, &cancel, stop).await;
    assert_eq!(sent.unwrap(), Outcome::Cancelled);
    assert!(
        remote
            .upload(&here, &half, false, &never, |_, _| {})
            .await
            .is_err()
    );
    assert_eq!(names(&here), ["back", "big"]);
    assert_eq!(names(&there), ["big", "link"]);
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_paused_copy_goes_on_unless_the_file_changed() {
    let dir = directory("pause");
    let (here, there) = (dir.join("here"), dir.join("there"));
    fs::create_dir(&here).unwrap();
    fs::create_dir(&there).unwrap();
    let data: Vec<u8> = (0..3_000_000_u32)
        .map(|index| (index % 251) as u8)
        .collect();
    let other: Vec<u8> = data.iter().rev().copied().collect();
    let remote = Remote::connect(&server(), &[]).await.unwrap();
    let (from, to, back) = (here.join("big"), there.join("big"), here.join("back"));
    for is_changed in [false, true] {
        fs::write(&from, &data).unwrap();
        let control = Control::default();
        let pause = |_, _| control.pause.cancel();
        let sent = remote
            .upload(&from, &text(&to), false, &control, pause)
            .await;
        let Outcome::Paused(kept) = sent.unwrap() else {
            panic!("the upload was not paused");
        };
        assert_eq!(names(&there), [".big.null-term-part"]);
        if is_changed {
            fs::write(&from, &other[1..]).unwrap();
        }
        let control = Control {
            resume: Some(kept),
            ..Control::default()
        };
        let first = Mutex::new(None);
        let progress = |done, _| {
            first.lock().unwrap().get_or_insert(done);
        };
        let sent = remote
            .upload(&from, &text(&to), false, &control, progress)
            .await;
        assert_eq!(sent.unwrap(), Outcome::Done);
        assert!(fs::read(&to).unwrap() == fs::read(&from).unwrap());
        // The first step after a pause is the second of the whole file.
        let upload_began = first.lock().unwrap().take().unwrap();

        let control = Control::default();
        let pause = |_, _| control.pause.cancel();
        let got = remote
            .download(&text(&to), &back, false, &control, pause)
            .await;
        let Outcome::Paused(kept) = got.unwrap() else {
            panic!("the download was not paused");
        };
        assert!(!back.exists());
        if is_changed {
            fs::write(&to, &data[2..]).unwrap();
        }
        let control = Control {
            resume: Some(kept),
            ..Control::default()
        };
        let got = remote
            .download(&text(&to), &back, false, &control, progress)
            .await;
        assert_eq!(got.unwrap(), Outcome::Done);
        assert!(fs::read(&back).unwrap() == fs::read(&to).unwrap());
        let download_began = first.lock().unwrap().take().unwrap();
        if !is_changed {
            assert!(upload_began > 256 * 1024, "{upload_began}");
            assert!(download_began > 0, "{download_began}");
        }
        fs::remove_file(&back).unwrap();
        fs::remove_file(&to).unwrap();
    }

    // What is given up while it is paused can be cleaned up.
    let control = Control::default();
    let pause = |_, _| control.pause.cancel();
    let sent = remote
        .upload(&from, &text(&to), false, &control, pause)
        .await;
    let Outcome::Paused(kept) = sent.unwrap() else {
        panic!("the upload was not paused");
    };
    remote.discard(&kept).await.unwrap();
    assert!(names(&there).is_empty());
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn permissions_can_be_changed() {
    let dir = directory("mode");
    let file = dir.join("a");
    fs::write(&file, "12345").unwrap();
    let remote = Remote::connect(&server(), &[]).await.unwrap();
    for wanted in [0o600, 0o754] {
        remote.set_mode(&text(&file), wanted).await.unwrap();
        assert_eq!(mode(&file), wanted);
        let listing = remote.list(&text(&dir)).await.unwrap();
        assert_eq!(listing.files[0].mode, Some(wanted));
    }
    // Nothing else changes.
    assert_eq!(fs::read(&file).unwrap(), b"12345");
    let missing = remote.set_mode(&text(&dir.join("b")), 0o600).await;
    assert!(missing.is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_failed_connection_tells_why() {
    let argv = [
        "sh",
        "-c",
        "echo 'Permission denied (publickey).' >&2; exit 255",
    ];
    let error = Remote::connect(&argv.map(String::from), &[]).await.err();
    assert_eq!(error.unwrap().to_string(), "Permission denied (publickey).");

    let argv = ["sh", "-c", "echo Welcome >&2; exit 127"];
    let error = Remote::connect(&argv.map(String::from), &[]).await.err();
    assert_eq!(error.unwrap().to_string(), "the host has no sftp-server");
}
