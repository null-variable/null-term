//! Gets the app bundle out of a disk image.

use crate::install::{fill_dir, self_check};
use anyhow::{Context, Result, ensure};
use semver::Version;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub const APP: &str = "null-term.app";

/// Where `app` has its program.
pub fn program(app: &Path) -> PathBuf {
    app.join("Contents/MacOS/null-term")
}

/// Unpacks the app in the disk image `image` to `versions/<version>/`. Returns its path once it has
/// shown that it runs here, and whether it can talk to a mux that speaks `mux_protocol`.
pub fn unpack(
    image: &Path,
    versions: &Path,
    version: &Version,
    mux_protocol: u16,
) -> Result<(PathBuf, bool)> {
    let dir = versions.join(version.to_string());
    let app = dir.join(APP);
    let speaks_to_mux = fill_dir(&dir, || {
        copy_from_image(image, &dir.join("mount"), &app)?;
        self_check(&program(&app), version, mux_protocol)
    })?;
    Ok((app, speaks_to_mux))
}

fn copy_from_image(image: &Path, mount: &Path, app: &Path) -> Result<()> {
    fs::create_dir(mount).context("could not create the mount point")?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::tests::temp_dir;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn only_an_app_that_passes_its_self_check_is_unpacked() {
        let dir = temp_dir("unpack");
        let script = program(&dir.join("image").join(APP));
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::write(&script, "#!/bin/sh\necho 0.5.0 25 26\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let image = dir.join("null-term.dmg");
        run(Command::new("/usr/bin/hdiutil")
            .args(["create", "-quiet", "-srcfolder"])
            .arg(dir.join("image"))
            .arg(&image))
        .unwrap();

        let versions = dir.join("versions");
        let version = Version::new(0, 5, 0);
        let (app, speaks_to_mux) = unpack(&image, &versions, &version, 25).unwrap();
        assert!(speaks_to_mux);
        assert_eq!(app, versions.join("0.5.0").join(APP));
        assert!(program(&app).exists());
        assert!(!versions.join("0.5.0/mount").exists());

        // The wrong version does not stay around.
        let other = Version::new(0, 6, 0);
        assert!(unpack(&image, &versions, &other, 25).is_err());
        assert!(!versions.join("0.6.0").exists());
        let unpacked = unpack(&image, &versions, &version, 24).unwrap();
        assert_eq!(unpacked, (app, false));
        fs::remove_dir_all(&dir).unwrap();
    }
}
