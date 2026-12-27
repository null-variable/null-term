//! Against the `scp` of the system, without `ssh` in between.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
};
use transfer::{Control, Outcome, Remote};

fn shell() -> Vec<String> {
    ["sh", "-c"].map(String::from).to_vec()
}

fn directory(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nt-scp-{name}-{}", std::process::id()));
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

fn count(dir: &Path) -> usize {
    fs::read_dir(dir).unwrap().count()
}

#[tokio::test]
async fn files_arrive_whole_and_replace_only_when_told() {
    let dir = directory("copy");
    let (here, there) = (dir.join("here"), dir.join("it's $HOME; there"));
    fs::create_dir(&here).unwrap();
    fs::create_dir(&there).unwrap();
    let data: Vec<u8> = (0..1_000_003_u32).map(|byte| byte as u8).collect();
    let (from, to, back) = (here.join("big"), there.join("a 'b'"), here.join("back"));
    fs::write(&from, &data).unwrap();
    let remote = Remote::connect_scp(&shell(), &[]).await.unwrap();
    let never = Control::default();
    let exists = Outcome::Exists { is_newer: false };

    let upload = |replace| remote.upload(&from, there_text(&to), replace, &never, |_, _| {});
    assert_eq!(upload(false).await.unwrap(), Outcome::Done);
    assert_eq!(fs::read(&to).unwrap(), data);
    fs::write(there.join("usual"), "").unwrap();
    assert_eq!(mode(&to), mode(&there.join("usual")));

    let download = |replace| remote.download(there_text(&to), &back, replace, &never, |_, _| {});
    assert_eq!(download(false).await.unwrap(), Outcome::Done);
    assert_eq!(fs::read(&back).unwrap(), data);
    assert_eq!(download(false).await.unwrap(), exists);

    // The permissions and the link stay.
    let link = there.join("link");
    symlink("a 'b'", &link).unwrap();
    fs::set_permissions(&to, fs::Permissions::from_mode(0o640)).unwrap();
    fs::write(&from, "new").unwrap();
    assert_eq!(upload(false).await.unwrap(), exists);
    assert_eq!(fs::read(&to).unwrap(), data);
    let done = remote.upload(&from, there_text(&link), true, &never, |_, _| {});
    assert_eq!(done.await.unwrap(), Outcome::Done);
    assert_eq!(fs::read(&to).unwrap(), b"new");
    assert_eq!(mode(&to), 0o640);
    assert!(link.is_symlink());
    assert_eq!(download(true).await.unwrap(), Outcome::Done);
    assert_eq!(fs::read(&back).unwrap(), b"new");

    fs::write(&from, "").unwrap();
    assert_eq!(upload(true).await.unwrap(), Outcome::Done);
    assert_eq!(fs::read(&to).unwrap(), b"");
    assert_eq!(
        (count(&here), count(&there)),
        (2, 3),
        "nothing is left over"
    );
    fs::remove_dir_all(dir).unwrap();
}

/// The path as the host gets it.
fn there_text(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[tokio::test]
async fn copies_can_stop_and_start_over() {
    let dir = directory("stop");
    let (from, to) = (dir.join("from"), dir.join("to"));
    let data = vec![7; 3_000_000];
    fs::write(&from, &data).unwrap();
    let remote = Remote::connect_scp(&shell(), &[]).await.unwrap();
    for is_upload in [true, false] {
        for is_pause in [true, false] {
            let control = Control::default();
            let stop = |_, _| match is_pause {
                true => control.pause.cancel(),
                false => control.cancel.cancel(),
            };
            let result = match is_upload {
                true => {
                    remote
                        .upload(&from, there_text(&to), false, &control, stop)
                        .await
                }
                false => {
                    remote
                        .download(there_text(&from), &to, false, &control, stop)
                        .await
                }
            };
            let resume = match result.unwrap() {
                Outcome::Paused(kept) if is_pause => Some(kept),
                Outcome::Cancelled if !is_pause => None,
                other => panic!("{other:?}"),
            };
            assert_eq!(count(&dir), 1, "nothing is left over");
            let Some(kept) = resume else { continue };
            assert_eq!(kept.done(), 0);
            let control = Control {
                resume: Some(kept),
                ..Control::default()
            };
            let result = match is_upload {
                true => {
                    remote
                        .upload(&from, there_text(&to), false, &control, |_, _| {})
                        .await
                }
                false => {
                    remote
                        .download(there_text(&from), &to, false, &control, |_, _| {})
                        .await
                }
            };
            assert_eq!(result.unwrap(), Outcome::Done);
            assert_eq!(fs::read(&to).unwrap(), data);
            fs::remove_file(&to).unwrap();
        }
    }
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn problems_are_told() {
    let dir = directory("problems");
    fs::write(dir.join("file"), "text").unwrap();
    let remote = Remote::connect_scp(&shell(), &[]).await.unwrap();
    let never = Control::default();
    let to = dir.join("to");
    for (from, expected) in [("missing", "No such file"), ("", "not a regular file")] {
        let from = text(&dir.join(from));
        let result = remote.download(&from, &to, false, &never, |_, _| {});
        let error = result.await.unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
    let file = dir.join("file");
    for to in [text(&dir), text(&dir.join("missing/file"))] {
        let result = remote.upload(&file, &to, true, &never, |_, _| {}).await;
        assert!(result.is_err(), "{to}");
    }
    assert!(remote.list("/").await.is_err());
    assert_eq!(count(&dir), 1);

    let refuses = [
        "sh",
        "-c",
        "echo 'Permission denied (publickey).' >&2; exit 255",
    ];
    let refused = Remote::connect_scp(&refuses.map(String::from), &[]).await;
    let error = refused.err().unwrap().to_string();
    assert_eq!(error, "Permission denied (publickey).");
    fs::remove_dir_all(dir).unwrap();
}
