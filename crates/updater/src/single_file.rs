//! Gets an app ready that is a single file: an AppImage, or the program on Windows.

use crate::install::{fill_dir, self_check};
use anyhow::{Context, Result};
use semver::Version;
use std::{
    fs,
    path::{Path, PathBuf},
};

pub const APP: &str = if cfg!(windows) {
    "null-term.exe"
} else {
    "null-term.AppImage"
};

/// Where `app` has its program.
pub fn program(app: &Path) -> PathBuf {
    app.to_owned()
}

/// Moves the download `file` to `versions/<version>/`, and returns its path once it has shown that
/// it runs here and can talk to a mux that speaks `mux_protocol`.
pub fn unpack(
    file: &Path,
    versions: &Path,
    version: &Version,
    mux_protocol: u16,
) -> Result<PathBuf> {
    let dir = versions.join(version.to_string());
    let app = dir.join(APP);
    fill_dir(&dir, || {
        fs::rename(file, &app).context("could not move the download")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&app, fs::Permissions::from_mode(0o755))
                .context("could not make the download executable")?;
        }
        self_check(&app, version, mux_protocol)
    })?;
    Ok(app)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::install::tests::temp_dir;

    #[test]
    fn only_a_file_that_passes_its_self_check_is_kept() {
        let dir = temp_dir("single-file");
        let (file, versions) = (dir.join("download"), dir.join("versions"));
        let unpack = |version: &Version, mux_protocol| {
            fs::write(&file, "#!/bin/sh\necho 0.5.0 25 26\n").unwrap();
            super::unpack(&file, &versions, version, mux_protocol)
        };
        let version = Version::new(0, 5, 0);
        let app = unpack(&version, 25).unwrap();
        assert_eq!(app, versions.join("0.5.0").join(APP));
        assert!(app.exists());

        assert!(unpack(&Version::new(0, 6, 0), 25).is_err());
        assert!(!versions.join("0.6.0").exists());
        assert!(unpack(&version, 24).is_err());
        assert!(!versions.join("0.5.0").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
