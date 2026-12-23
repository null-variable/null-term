//! Looks for new versions and gets them ready. One that is ready takes the place of the app when
//! that quits, so both a restart and the next start bring it up.

use crate::settings;
use anyhow::{Context, Result};
use config::UpdateChannel;
use futures::{
    StreamExt,
    channel::mpsc::{self, UnboundedSender},
    future::select,
};
use gpui::{App, Global, SharedString};
use mux_protocol::PROTOCOL;
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use updater::{Manifest, VerifyingKey, Version};

const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
const RELEASES: &str = "https://github.com/null-variable/null-term/releases";
/// The key that releases are signed with, in hex. Builds without it do not look for updates.
const KEY: Option<&str> = option_env!("NULL_TERM_UPDATE_KEY");

pub struct Update {
    pub status: Status,
    /// Checks again at once.
    pub retry: UnboundedSender<()>,
    /// The installed app, which an update replaces.
    pub app: PathBuf,
}

impl Global for Update {}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Idle,
    Ready {
        version: SharedString,
        notes: SharedString,
        /// Where the new app waits.
        unpacked: PathBuf,
    },
    Failed(SharedString),
}

/// Call once, after the settings are there.
pub fn init(cx: &mut App) {
    let Some(key) = KEY else { return };
    let key = match updater::parse_key(key) {
        Ok(key) => key,
        Err(error) => {
            eprintln!("cannot look for updates: {error:#}");
            return;
        }
    };
    let Some(app) = platform::installed() else {
        return;
    };
    let (retry, mut retries) = mpsc::unbounded();
    cx.set_global(Update {
        status: Status::Idle,
        retry,
        app,
    });
    cx.spawn(async move |cx| {
        let mut wait = FIRST_CHECK;
        loop {
            select(cx.background_executor().timer(wait), retries.next()).await;
            wait = CHECK_INTERVAL;
            let settings = cx.update(|cx| settings::updates(cx));
            if !settings.check {
                continue;
            }
            let finding = async move { find(settings.channel, &key) };
            let manifest = match cx.background_executor().spawn(finding).await {
                Ok(Some(manifest)) => manifest,
                Ok(None) => continue,
                // Being offline is nothing to bother the user with.
                Err(error) => {
                    eprintln!("could not look for updates: {error:#}");
                    continue;
                }
            };
            let version = SharedString::from(manifest.version.to_string());
            let is_ready = cx.update(|cx| {
                let status = &cx.global::<Update>().status;
                matches!(status, Status::Ready { version: ready, .. } if *ready == version)
            });
            if is_ready {
                continue;
            }
            let notes = manifest.notes.clone().into();
            let preparing = async move { prepare(&manifest) };
            let status = match cx.background_executor().spawn(preparing).await {
                Ok(unpacked) => Status::Ready {
                    version,
                    notes,
                    unpacked,
                },
                Err(error) => {
                    eprintln!("could not update: {error:#}");
                    Status::Failed(format!("{error:#}").into())
                }
            };
            cx.update(|cx| cx.global_mut::<Update>().status = status);
        }
    })
    .detach();
}

pub fn status(cx: &App) -> Status {
    cx.try_global::<Update>()
        .map_or(Status::Idle, |update| update.status.clone())
}

pub fn retry(cx: &mut App) {
    let update = cx.global_mut::<Update>();
    update.status = Status::Idle;
    let _ = update.retry.unbounded_send(());
}

/// Puts the version that is ready in place of the app. Call when the app quits.
pub fn install(cx: &mut App) {
    let Status::Ready { unpacked, .. } = status(cx) else {
        return;
    };
    let app = &cx.global::<Update>().app;
    let result = versions().and_then(|versions| {
        let old = versions.join(env!("CARGO_PKG_VERSION"));
        platform::replace(app, &unpacked, &old.join("null-term.app"))
    });
    if let Err(error) = result {
        eprintln!("could not install the update: {error:#}");
    }
}

pub fn release_url(version: &str) -> String {
    format!("{RELEASES}/tag/v{version}")
}

/// Has the new versions, and the replaced ones that a mux may still run from.
fn versions() -> Result<PathBuf> {
    let socket = ipc::socket_path()?;
    let dir = socket.parent().context("the socket has no directory")?;
    Ok(dir.join("versions"))
}

fn find(channel: UpdateChannel, key: &VerifyingKey) -> Result<Option<Manifest>> {
    let url = match channel {
        UpdateChannel::Stable => format!("{RELEASES}/latest/download/manifest-stable.json"),
        UpdateChannel::Nightly => format!("{RELEASES}/download/nightly/manifest-nightly.json"),
    };
    let manifest = Manifest::fetch(&url, key)?;
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let is_update = manifest
        .update_for(&current, &updater::platform())?
        .is_some();
    Ok(is_update.then_some(manifest))
}

fn prepare(manifest: &Manifest) -> Result<PathBuf> {
    let versions = versions()?;
    fs::create_dir_all(&versions).context("could not create a directory for updates")?;
    let package = manifest
        .packages
        .get(&updater::platform())
        .context("the release has no package for this computer")?;
    let file = versions.join(format!("{}.download", manifest.version));
    package.download(&file)?;
    let unpacked = platform::unpack(&file, &versions, &manifest.version, PROTOCOL);
    let _ = fs::remove_file(&file);
    unpacked
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use rustix::fs::{Access, access};
    pub use updater::macos::{replace, unpack};

    /// The app this runs from, unless something else has to update it.
    pub fn installed() -> Option<PathBuf> {
        let program = std::env::current_exe().ok()?;
        let app = program
            .ancestors()
            .find(|dir| dir.extension().is_some_and(|extension| extension == "app"))?;
        let by_homebrew = ["/opt/homebrew", "/usr/local"]
            .iter()
            .any(|prefix| Path::new(prefix).join("Caskroom/null-term").exists());
        let writable = |path: &Path| access(path, Access::WRITE_OK).is_ok();
        (!by_homebrew && writable(app) && writable(app.parent()?)).then(|| app.to_owned())
    }
}

/// Updates install themselves only on macOS so far.
#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;
    use anyhow::bail;

    pub fn installed() -> Option<PathBuf> {
        None
    }

    pub fn unpack(_: &Path, _: &Path, _: &Version, _: u16) -> Result<PathBuf> {
        bail!("updates are not supported here")
    }

    pub fn replace(_: &Path, _: &Path, _: &Path) -> Result<()> {
        bail!("updates are not supported here")
    }
}
