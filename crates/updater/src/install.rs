//! What installing has in common on all systems.

use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use std::{
    fs,
    io::{ErrorKind, Read},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const SELF_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// Puts the app `new` at `current`, and what was there at `old`. Swapping the last two undoes it.
/// The running app is only moved, so its processes go on.
pub fn replace(current: &Path, new: &Path, old: &Path) -> Result<()> {
    remove(old)?;
    if let Some(dir) = old.parent() {
        fs::create_dir_all(dir).context("could not create a directory for the old version")?;
    }
    fs::rename(current, old).context("could not move the old version away")?;
    if let Err(error) = fs::rename(new, current) {
        fs::rename(old, current).context("could not put the old version back")?;
        return Err(error).context("could not move the new version into place");
    }
    Ok(())
}

/// Runs `fill` with an empty `dir`, which is gone again if that fails.
pub(crate) fn fill_dir(dir: &Path, fill: impl FnOnce() -> Result<()>) -> Result<()> {
    // What an interrupted run left may be incomplete.
    remove(dir)?;
    fs::create_dir_all(dir).context("could not create a directory for the update")?;
    let result = fill();
    if result.is_err() {
        let _ = remove(dir);
    }
    result
}

/// Fails unless `program` runs here, has `version` and can talk to a mux that speaks
/// `mux_protocol`.
pub(crate) fn self_check(program: &Path, version: &Version, mux_protocol: u16) -> Result<()> {
    let mut child = Command::new(program)
        .arg("--self-check")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("the new version does not start")?;
    let start = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if start.elapsed() > SELF_CHECK_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            bail!("the self-check of the new version did not end");
        }
        thread::sleep(Duration::from_millis(10));
    };
    ensure!(
        status.success(),
        "the self-check of the new version failed: {status}"
    );
    let mut output = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout.read_to_string(&mut output)?;
    }
    let mut words = output.split_whitespace();
    let mut next = || words.next().context("malformed self-check");
    let (found, min, max) = (next()?, next()?.parse::<u16>()?, next()?.parse::<u16>()?);
    ensure!(
        found == version.to_string(),
        "the package has version {found} instead of {version}"
    );
    ensure!(
        (min..=max).contains(&mux_protocol),
        "{version} cannot take over the running sessions"
    );
    Ok(())
}

fn remove(path: &Path) -> Result<()> {
    let result = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(error).with_context(|| format!("could not remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;

    pub fn temp_dir(name: &str) -> PathBuf {
        let name = format!("null-term-updater-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        remove(&dir).unwrap();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Windows does not let a running program be overwritten or deleted, but it can be moved.
    #[cfg(windows)]
    #[test]
    fn a_running_program_can_be_replaced() {
        let dir = temp_dir("running");
        let [current, new, old] = ["current.exe", "new.exe", "old.exe"].map(|name| dir.join(name));
        fs::copy(std::env::var_os("ComSpec").unwrap(), &current).unwrap();
        fs::write(&new, "2").unwrap();
        // Waits for commands until its input closes.
        let mut child = Command::new(&current)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();

        replace(&current, &new, &old).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(fs::read_to_string(&current).unwrap(), "2");
        child.kill().unwrap();
        child.wait().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn replacing_can_be_undone_and_never_loses_the_app() {
        let dir = temp_dir("replace");
        let [current, new, old] = ["current", "new", "versions/old"].map(|name| dir.join(name));
        fs::write(&current, "1").unwrap();
        fs::write(&new, "2").unwrap();
        let version = |app: &Path| fs::read_to_string(app).unwrap();

        replace(&current, &new, &old).unwrap();
        assert_eq!((version(&current), version(&old)), ("2".into(), "1".into()));
        replace(&current, &old, &new).unwrap();
        assert_eq!((version(&current), version(&new)), ("1".into(), "2".into()));

        assert!(replace(&current, &dir.join("missing"), &old).is_err());
        assert_eq!(version(&current), "1");

        // An app can be a directory too, and take the place of an older one.
        for app in [&old, &new] {
            let _ = fs::remove_file(app);
            fs::create_dir_all(app.join("Contents")).unwrap();
        }
        replace(&current, &new, &old).unwrap();
        assert!(current.join("Contents").exists());
        assert_eq!(version(&old), "1");
        fs::remove_dir_all(&dir).unwrap();
    }
}
