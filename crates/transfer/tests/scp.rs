//! Against the `scp` of the system, without `ssh` in between.
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
};
use transfer::{Control, Kept, Outcome, Remote};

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

/// Copies `from` to `to` in one of both directions.
async fn transfer(
    remote: &Remote,
    is_upload: bool,
    (from, to): (&Path, &Path),
    control: &Control,
    progress: impl Fn(u64, u64) + Send + Sync,
) -> Outcome {
    let result = match is_upload {
        true => {
            let to = there_text(to);
            remote.upload(from, to, false, control, progress).await
        }
        false => {
            let from = there_text(from);
            remote.download(from, to, false, control, progress).await
        }
    };
    result.unwrap()
}

#[tokio::test]
async fn a_paused_copy_goes_on_unless_the_file_changed() {
    let dir = directory("pause");
    let (from, to) = (dir.join("it's from"), dir.join("it's to"));
    let data: Vec<u8> = (0..3_000_000_u32).map(|at| (at % 251) as u8).collect();
    let paths = (from.as_path(), to.as_path());
    let remote = Remote::connect_scp(&shell(), &[]).await.unwrap();
    for (is_upload, is_changed) in [(true, false), (true, true), (false, false), (false, true)] {
        fs::write(&from, &data).unwrap();
        let mut resume = None;
        // The second pause is in what goes on after the first.
        for _ in 0..2 {
            let before = resume.as_ref().map_or(0, Kept::done);
            let control = Control {
                resume,
                ..Control::default()
            };
            let pause = |_, _| control.pause.cancel();
            let Outcome::Paused(kept) = transfer(&remote, is_upload, paths, &control, pause).await
            else {
                panic!("the copy was not paused");
            };
            assert!((before + 1..3_000_000).contains(&kept.done()));
            assert!(!to.exists());
            assert_eq!(count(&dir), 2, "the part is there");
            resume = Some(kept);
        }
        // Shows whether the part is used, as its size stays the same.
        let part = dir.join(".it's to.null-term-part");
        let mut begun = fs::read(&part).unwrap();
        begun[0] = 255;
        fs::write(&part, begun).unwrap();
        let mut expected = data.clone();
        if is_changed {
            expected.push(1);
            fs::write(&from, &expected).unwrap();
        } else {
            expected[0] = 255;
        }
        let control = Control {
            resume,
            ..Control::default()
        };
        let outcome = transfer(&remote, is_upload, paths, &control, |_, _| {}).await;
        assert_eq!(outcome, Outcome::Done);
        assert!(fs::read(&to).unwrap() == expected);
        assert_eq!(count(&dir), 2, "nothing is left over");
        fs::remove_file(&to).unwrap();
    }
    fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn copies_that_are_given_up_leave_nothing() {
    let dir = directory("stop");
    let (from, to) = (dir.join("from"), dir.join("to"));
    fs::write(&from, vec![7; 3_000_000]).unwrap();
    let paths = (from.as_path(), to.as_path());
    let remote = Remote::connect_scp(&shell(), &[]).await.unwrap();
    for is_upload in [true, false] {
        let control = Control::default();
        let cancel = |_, _| control.cancel.cancel();
        let outcome = transfer(&remote, is_upload, paths, &control, cancel).await;
        assert_eq!(outcome, Outcome::Cancelled);
        assert_eq!(count(&dir), 1);

        let control = Control::default();
        let pause = |_, _| control.pause.cancel();
        let outcome = transfer(&remote, is_upload, paths, &control, pause).await;
        let Outcome::Paused(kept) = outcome else {
            panic!("{outcome:?}");
        };
        remote.discard(&kept).await.unwrap();
        assert_eq!(count(&dir), 1);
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
