//! Replaces the app bundle. The running one is only moved, so its processes go on.

use anyhow::{Context, Result, bail, ensure};
use semver::Version;
use std::{
    fs,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const APP: &str = "null-term.app";
/// Where the app has its program.
pub const PROGRAM: &str = "Contents/MacOS/null-term";
const SELF_CHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// Unpacks the app in the disk image `image` to `versions/<version>/`, and returns its path once it
/// has shown that it runs here and can talk to a mux that speaks `mux_protocol`.
pub fn unpack(
    image: &Path,
    versions: &Path,
    version: &Version,
    mux_protocol: u16,
) -> Result<PathBuf> {
    let dir = versions.join(version.to_string());
    // What an interrupted run left may be incomplete.
    remove_dir(&dir)?;
    let mount = dir.join("mount");
    fs::create_dir_all(&mount).context("could not create a directory for the update")?;
    let app = dir.join(APP);
    let result = copy_from_image(image, &mount, &app)
        .and_then(|()| self_check(&app.join(PROGRAM), version, mux_protocol));
    if let Err(error) = result {
        let _ = remove_dir(&dir);
        return Err(error);
    }
    Ok(app)
}

/// Puts the app `new` at `current`, and what was there at `old`. Swapping the last two undoes it.
pub fn replace(current: &Path, new: &Path, old: &Path) -> Result<()> {
    remove_dir(old)?;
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

fn copy_from_image(image: &Path, mount: &Path, app: &Path) -> Result<()> {
    run(Command::new("/usr/bin/hdiutil")
        .args(["attach", "-quiet", "-nobrowse", "-readonly", "-mountpoint"])
        .arg(mount)
        .arg(image))?;
    // Unlike a plain copy, keeps everything that the signature covers.
    let copied = run(Command::new("/usr/bin/ditto").arg(mount.join(APP)).arg(app));
    // Something like Spotlight may still be reading it.
    let detached = run(Command::new("/usr/bin/hdiutil")
        .args(["detach", "-quiet", "-force"])
        .arg(mount));
    copied.and(detached)?;
    fs::remove_dir(mount).context("could not remove the mount point")
}

fn self_check(program: &Path, version: &Version, mux_protocol: u16) -> Result<()> {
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

fn run(command: &mut Command) -> Result<()> {
    let program = command.get_program().to_owned();
    let output = command
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("could not run {}", program.display()))?;
    ensure!(
        output.status.success(),
        "{} failed: {} {}",
        program.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn remove_dir(dir: &Path) -> Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != ErrorKind::NotFound => {
            Err(error).with_context(|| format!("could not remove {}", dir.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn temp_dir(name: &str) -> PathBuf {
        let name = format!("null-term-updater-{name}-{}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        remove_dir(&dir).unwrap();
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_an_app_that_passes_its_self_check_is_unpacked() {
        let dir = temp_dir("unpack");
        let program = dir.join("image").join(APP).join(PROGRAM);
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(&program, "#!/bin/sh\necho 0.5.0 25 26\n").unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let image = dir.join("null-term.dmg");
        run(Command::new("/usr/bin/hdiutil")
            .args(["create", "-quiet", "-srcfolder"])
            .arg(dir.join("image"))
            .arg(&image))
        .unwrap();

        let versions = dir.join("versions");
        let version = Version::new(0, 5, 0);
        let app = unpack(&image, &versions, &version, 25).unwrap();
        assert_eq!(app, versions.join("0.5.0").join(APP));
        assert!(app.join(PROGRAM).exists());
        assert!(!versions.join("0.5.0/mount").exists());

        // Neither the wrong version nor one for other muxes stays around.
        let other = Version::new(0, 6, 0);
        assert!(unpack(&image, &versions, &other, 25).is_err());
        assert!(!versions.join("0.6.0").exists());
        assert!(unpack(&image, &versions, &version, 24).is_err());
        assert!(!versions.join("0.5.0").exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn replacing_can_be_undone_and_never_loses_the_app() {
        let dir = temp_dir("replace");
        let [current, new, old] = ["current", "new", "versions/old"].map(|name| dir.join(name));
        for (app, text) in [(&current, "1"), (&new, "2")] {
            fs::create_dir(app).unwrap();
            fs::write(app.join("version"), text).unwrap();
        }
        let version = |app: &Path| fs::read_to_string(app.join("version")).unwrap();

        replace(&current, &new, &old).unwrap();
        assert_eq!((version(&current), version(&old)), ("2".into(), "1".into()));
        replace(&current, &old, &new).unwrap();
        assert_eq!((version(&current), version(&new)), ("1".into(), "2".into()));

        assert!(replace(&current, &dir.join("missing"), &old).is_err());
        assert_eq!(version(&current), "1");
        fs::remove_dir_all(&dir).unwrap();
    }
}
