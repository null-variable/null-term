//! Looks for new versions and gets them ready. One that is ready takes the place of the app when
//! that quits, so both a restart and the next start bring it up.

use crate::settings;
use anyhow::{Context, Result, bail};
use config::UpdateChannel;
use futures::{
    StreamExt,
    channel::{
        mpsc::{self, UnboundedSender},
        oneshot,
    },
    future::{Either, select},
};
use gpui::{App, AsyncApp, Global, SharedString};
use ipc::Client;
use mux_protocol::{PROTOCOL, Request};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use updater::{Manifest, VerifyingKey, Version};

const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_INTERVAL: Duration = Duration::from_secs(4 * 60 * 60);
const RELEASES: &str = "https://github.com/null-variable/null-term/releases";
/// The argument that makes the program call `roll_back`.
pub const ROLL_BACK: &str = "--roll-back";
/// Has the version that was rolled back last, which is not offered again.
const FAILED: &str = "failed";
/// Has the version that was installed last, until that has started.
const INSTALLED: &str = "installed";
/// How long the first start of a new version tells about it.
const NEWS_TIME: Duration = Duration::from_secs(5);
/// Updates an app that Homebrew installed.
pub const UPGRADE_COMMAND: &str = "brew upgrade --cask null-term";
/// The key that releases are signed with, in hex. Builds without it do not look for updates.
const KEY: Option<&str> = option_env!("NULL_TERM_UPDATE_KEY");

pub struct Update {
    pub status: Status,
    /// Checks again at once.
    pub retry: UnboundedSender<()>,
    /// The installed app, which an update replaces, unless Homebrew has to do that.
    pub app: Option<PathBuf>,
}

impl Global for Update {}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Idle,
    /// The user asked for it.
    Checking,
    /// What the user asked for found nothing newer.
    Newest,
    Ready {
        version: SharedString,
        notes: SharedString,
        /// Where the new app waits.
        unpacked: PathBuf,
        /// Otherwise the mux has to be replaced as well.
        speaks_to_mux: bool,
    },
    /// The user has to run `UPGRADE_COMMAND`.
    Available {
        version: SharedString,
        notes: SharedString,
    },
    /// This is the first start of a new version.
    Updated(SharedString),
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
    let app = platform::installed();
    let by_homebrew = app.is_none();
    if by_homebrew && !platform::by_homebrew() {
        return;
    }
    let is_new = versions().is_ok_and(|versions| is_first_start(&versions));
    let (retry, mut retries) = mpsc::unbounded();
    cx.set_global(Update {
        status: if is_new {
            Status::Updated(env!("CARGO_PKG_VERSION").into())
        } else {
            Status::Idle
        },
        retry,
        app,
    });
    cx.spawn(async move |cx| {
        if is_new {
            cx.background_executor().timer(NEWS_TIME).await;
            cx.update(|cx| cx.global_mut::<Update>().status = Status::Idle);
        }
        let mut wait = FIRST_CHECK;
        loop {
            let timer = cx.background_executor().timer(wait);
            let was_asked = matches!(select(timer, retries.next()).await, Either::Right(_));
            wait = CHECK_INTERVAL;
            let settings = cx.update(|cx| settings::updates(cx));
            if !settings.check && !was_asked {
                continue;
            }
            let finding = async move { find(settings.channel, &key) };
            let manifest = match cx.background_executor().spawn(finding).await {
                Ok(Some(manifest)) => manifest,
                Ok(None) => {
                    if was_asked {
                        cx.update(|cx| cx.global_mut::<Update>().status = Status::Newest);
                        cx.background_executor().timer(NEWS_TIME).await;
                        cx.update(|cx| cx.global_mut::<Update>().status = Status::Idle);
                    }
                    continue;
                }
                // Being offline is nothing to bother the user with, who did not ask.
                Err(error) => {
                    eprintln!("could not look for updates: {error:#}");
                    if was_asked {
                        let status = Status::Failed(format!("{error:#}").into());
                        cx.update(|cx| cx.global_mut::<Update>().status = status);
                    }
                    continue;
                }
            };
            let version = SharedString::from(manifest.version.to_string());
            let is_known = cx.update(|cx| match &cx.global::<Update>().status {
                Status::Ready { version: known, .. } | Status::Available { version: known, .. } => {
                    *known == version
                }
                _ => false,
            });
            if is_known {
                continue;
            }
            let notes = manifest.notes.clone().into();
            if by_homebrew {
                let status = Status::Available { version, notes };
                cx.update(|cx| cx.global_mut::<Update>().status = status);
                continue;
            }
            let preparing = async move { prepare(&manifest) };
            let status = match cx.background_executor().spawn(preparing).await {
                Ok((unpacked, speaks_to_mux)) => Status::Ready {
                    version,
                    notes,
                    unpacked,
                    speaks_to_mux,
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

/// Looks for an update because the user wants to know.
pub fn check(cx: &mut App) {
    match status(cx) {
        // Something else updates this one, like the package manager of the system.
        _ if !cx.has_global::<Update>() => cx.open_url(&format!("{RELEASES}/latest")),
        // The window already tells.
        Status::Checking | Status::Ready { .. } | Status::Available { .. } => {}
        _ => retry(cx),
    }
}

pub fn retry(cx: &mut App) {
    let update = cx.global_mut::<Update>();
    update.status = Status::Checking;
    let _ = update.retry.unbounded_send(());
}

/// Puts the version that is ready in place of the app, and returns the command that undoes it.
/// Call when the app quits.
pub fn install(cx: &mut App) -> Option<Vec<String>> {
    let Status::Ready {
        version, unpacked, ..
    } = status(cx)
    else {
        return None;
    };
    let app = cx.global::<Update>().app.as_ref()?;
    let result = versions().and_then(|versions| put_in(&versions, app, &unpacked, &version));
    match result {
        Ok(old) => Some(vec![
            platform::program(&old).to_str()?.into(),
            ROLL_BACK.into(),
            app.to_str()?.into(),
            version.to_string(),
        ]),
        Err(error) => {
            eprintln!("could not install the update: {error:#}");
            None
        }
    }
}

/// Puts the new version at `app`, and returns where the old one is now.
fn put_in(versions: &Path, app: &Path, unpacked: &Path, version: &str) -> Result<PathBuf> {
    let old = app_in(versions, env!("CARGO_PKG_VERSION"));
    platform::replace(app, unpacked, &old)?;
    // Without it, the new version only does not tell that it is new.
    let _ = fs::write(versions.join(INSTALLED), version);
    Ok(old)
}

/// Whether the next start reaches the mux as it is, also with the version that is ready.
pub fn speaks_to_mux(cx: &App) -> bool {
    !matches!(
        status(cx),
        Status::Ready {
            speaks_to_mux: false,
            ..
        }
    )
}

/// Whether the version that is ready can start only once all sessions have ended. Windows cannot
/// move them to another mux.
pub fn ends_sessions(cx: &App) -> bool {
    cfg!(windows) && !speaks_to_mux(cx)
}

/// Installs the version that is ready and has the mux go on as that, if it cannot talk to the mux
/// as it is. Returns false if that failed, and then this version stays.
///
/// There is no rollback afterwards, as this version cannot talk to the new mux either.
pub async fn hand_off(client: &Client, cx: &mut AsyncApp) -> bool {
    let ready = cx.update(|cx| {
        let Status::Ready {
            version,
            unpacked,
            speaks_to_mux: false,
            ..
        } = status(cx)
        else {
            return None;
        };
        let update = cx.global_mut::<Update>();
        let app = update.app.clone()?;
        // Quitting must not install it once more.
        update.status = Status::Idle;
        Some((app, unpacked, version))
    });
    let Some((app, unpacked, version)) = ready else {
        return true;
    };
    let result = match versions() {
        Ok(versions) => replace_mux(client, &versions, &app, &unpacked, &version).await,
        Err(error) => Err(error),
    };
    let Err(error) = result else { return true };
    eprintln!("could not replace the mux: {error:#}");
    let status = Status::Failed(format!("{error:#}").into());
    cx.update(|cx| cx.global_mut::<Update>().status = status);
    false
}

async fn replace_mux(
    client: &Client,
    versions: &Path,
    app: &Path,
    unpacked: &Path,
    version: &str,
) -> Result<()> {
    // First, as this version could not reach the new mux if installing failed later.
    let old = put_in(versions, app, unpacked, version)?;
    let (reply, response) = oneshot::channel();
    let program = platform::program(app);
    client.request(Request::Handoff { program }, move |result| {
        let _ = reply.send(result);
    });
    // On success the connection ends without an answer.
    if let Ok(Err(error)) = response.await {
        platform::replace(app, &old, unpacked).context("could not put the old version back")?;
        bail!("the sessions could not move to the new version: {error}");
    }
    Ok(())
}

/// Runs in the replaced version, after the new one in `app` did not reach the mux.
pub fn roll_back(app: &Path, failed: &str) -> Result<()> {
    put_back(&versions()?, app, failed)?;
    platform::launch(app)
}

fn put_back(versions: &Path, app: &Path, failed: &str) -> Result<()> {
    // First, so that the old version cannot offer it again.
    fs::write(versions.join(FAILED), failed).context("could not note the failed version")?;
    let old = app_in(versions, env!("CARGO_PKG_VERSION"));
    platform::replace(app, &old, &app_in(versions, failed))
}

/// Whether an update to this version was just installed. Only the first call tells.
fn is_first_start(versions: &Path) -> bool {
    let file = versions.join(INSTALLED);
    let installed = fs::read_to_string(&file);
    let _ = fs::remove_file(&file);
    installed.is_ok_and(|version| version == env!("CARGO_PKG_VERSION"))
}

fn has_failed(versions: &Path, version: &Version) -> bool {
    fs::read_to_string(versions.join(FAILED)).is_ok_and(|failed| failed == version.to_string())
}

fn app_in(versions: &Path, version: &str) -> PathBuf {
    versions.join(version).join(platform::APP)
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

/// Gets the program of this version for hosts. `platform` is its key in the manifest.
pub fn host_program(platform: &str) -> Result<PathBuf> {
    let key = KEY.context("only released versions of null-term can be put on a host")?;
    let version = env!("CARGO_PKG_VERSION");
    let url = format!("{RELEASES}/download/v{version}/manifest-stable.json");
    let manifest = Manifest::fetch(&url, &updater::parse_key(key)?)?;
    // The signature of another release is valid too.
    if manifest.version.to_string() != version {
        bail!("the release has the manifest of {}", manifest.version);
    }
    let package = manifest
        .packages
        .get(platform)
        .context("the release has no program for this host")?;
    let versions = versions()?;
    fs::create_dir_all(&versions).context("could not create a directory for the program")?;
    let file = versions.join(format!("{platform}-{version}"));
    package.download(&file)?;
    Ok(file)
}

fn find(channel: UpdateChannel, key: &VerifyingKey) -> Result<Option<Manifest>> {
    let url = match channel {
        UpdateChannel::Stable => format!("{RELEASES}/latest/download/manifest-stable.json"),
        UpdateChannel::Nightly => format!("{RELEASES}/download/nightly/manifest-nightly.json"),
    };
    let manifest = Manifest::fetch(&url, key)?;
    if has_failed(&versions()?, &manifest.version) {
        return Ok(None);
    }
    let current = Version::parse(env!("CARGO_PKG_VERSION"))?;
    let is_update = manifest
        .update_for(&current, &updater::platform())?
        .is_some();
    Ok(is_update.then_some(manifest))
}

/// Returns where the new app is, and whether it can talk to the running mux.
fn prepare(manifest: &Manifest) -> Result<(PathBuf, bool)> {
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
    let unpacked = unpacked?;
    if let Err(error) = remove_old(&versions, &manifest.version) {
        eprintln!("could not remove old versions: {error}");
    }
    Ok(unpacked)
}

/// Keeps `new` and the latest of the others. A mux that still runs from a removed one goes on.
fn remove_old(versions: &Path, new: &Version) -> std::io::Result<()> {
    let mut others = Vec::new();
    for entry in fs::read_dir(versions)? {
        let entry = entry?;
        let name = entry.file_name();
        let version = name.to_str().and_then(|name| Version::parse(name).ok());
        if let Some(version) = version
            && version != *new
            && entry.file_type()?.is_dir()
        {
            others.push((version, entry.path()));
        }
    }
    others.sort();
    others.pop();
    for (_, dir) in others {
        fs::remove_dir_all(dir)?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use rustix::fs::{Access, access};
    use std::process::Command;
    pub use updater::{
        install::replace,
        macos::{APP, program, unpack},
    };

    pub fn launch(app: &Path) -> Result<()> {
        let status = Command::new("/usr/bin/open").arg("-n").arg(app).status()?;
        anyhow::ensure!(status.success(), "could not open {}", app.display());
        Ok(())
    }

    /// The app this runs from, unless something else has to update it.
    pub fn installed() -> Option<PathBuf> {
        let program = std::env::current_exe().ok()?;
        let app = program
            .ancestors()
            .find(|dir| dir.extension().is_some_and(|extension| extension == "app"))?;
        let writable = |path: &Path| access(path, Access::WRITE_OK).is_ok();
        (!by_homebrew() && writable(app) && writable(app.parent()?)).then(|| app.to_owned())
    }

    pub fn by_homebrew() -> bool {
        ["/opt/homebrew", "/usr/local"]
            .iter()
            .any(|prefix| Path::new(prefix).join("Caskroom/null-term").exists())
    }
}

/// The AppImage this runs from. Its variables alone do not tell, as programs that another AppImage
/// starts have them too.
#[cfg(target_os = "linux")]
pub fn appimage() -> Option<PathBuf> {
    let dir = fs::canonicalize(std::env::var_os("APPDIR")?).ok()?;
    let is_inside = std::env::current_exe().ok()?.starts_with(dir);
    is_inside.then(|| std::env::var_os("APPIMAGE").map(PathBuf::from))?
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;
    use std::process::{Command, Stdio};
    pub use updater::{
        install::replace,
        single_file::{APP, program, unpack},
    };

    pub fn launch(app: &Path) -> Result<()> {
        Command::new(app)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("could not start {}", app.display()))?;
        Ok(())
    }

    /// Only an AppImage updates itself. Package managers do that for the others.
    #[cfg(target_os = "linux")]
    pub fn installed() -> Option<PathBuf> {
        use rustix::fs::{Access, access};
        let app = appimage()?;
        access(app.parent()?, Access::WRITE_OK).ok()?;
        Some(app)
    }

    /// The program this runs from, if it is where the .msi puts it.
    #[cfg(windows)]
    pub fn installed() -> Option<PathBuf> {
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        let app = dir.join("Programs").join("null-term").join(APP);
        let program = std::env::current_exe().ok()?;
        let is_this = fs::canonicalize(&app).ok()? == fs::canonicalize(program).ok()?;
        is_this.then_some(app)
    }

    pub fn by_homebrew() -> bool {
        false
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_new_version_and_the_latest_other_stay() {
        let dir = std::env::temp_dir().join(format!("null-term-old-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for version in ["0.2.0", "0.9.0", "0.10.0", "0.3.0", "other"] {
            fs::create_dir_all(dir.join(version).join("null-term.app")).unwrap();
        }
        fs::write(dir.join(FAILED), "0.2.0").unwrap();
        // Not the latest, as after going back to an old version by hand.
        remove_old(&dir, &Version::new(0, 3, 0)).unwrap();
        let mut left: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["0.10.0", "0.3.0", FAILED, "other"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_the_first_start_of_the_installed_version_is_news() {
        let dir = std::env::temp_dir().join(format!("null-term-news-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(!is_first_start(&dir));
        fs::write(dir.join(INSTALLED), env!("CARGO_PKG_VERSION")).unwrap();
        assert!(is_first_start(&dir));
        assert!(!is_first_start(&dir));
        // The old version starts again after a rollback.
        fs::write(dir.join(INSTALLED), "9.0.0").unwrap();
        assert!(!is_first_start(&dir));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_old_version_stays_if_the_mux_cannot_be_replaced() {
        let dir = std::env::temp_dir().join(format!("nt-replace-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (versions, app) = (dir.join("versions"), dir.join("null-term.app"));
        let unpacked = app_in(&versions, "9.0.0");
        for (app, text) in [(&app, "old"), (&unpacked, "new")] {
            fs::create_dir_all(app).unwrap();
            fs::write(app.join("version"), text).unwrap();
        }
        let socket = dir.join("mux.sock");
        let listener = ipc::Listener::bind(&socket).unwrap();
        let mux = std::thread::spawn({
            let socket = socket.clone();
            move || mux::serve(listener, socket, Duration::from_secs(60))
        });
        let client = Client::connect(&socket, mux_protocol::ClientRole::Gui, |_| {}).unwrap();

        // The new app has no program that could take over.
        let replacing = replace_mux(&client, &versions, &app, &unpacked, "9.0.0");
        assert!(futures::executor::block_on(replacing).is_err());
        assert_eq!(fs::read_to_string(app.join("version")).unwrap(), "old");
        assert_eq!(fs::read_to_string(unpacked.join("version")).unwrap(), "new");
        // Still the same mux on the same connection.
        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_version_makes_way_and_is_not_offered_again() {
        let dir = std::env::temp_dir().join(format!("null-term-roll-back-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (versions, app) = (dir.join("versions"), dir.join("null-term.app"));
        let old = app_in(&versions, env!("CARGO_PKG_VERSION"));
        for (app, text) in [(&app, "new"), (&old, "old")] {
            fs::create_dir_all(app).unwrap();
            fs::write(app.join("version"), text).unwrap();
        }
        let failed = Version::new(9, 0, 0);
        assert!(!has_failed(&versions, &failed));

        put_back(&versions, &app, "9.0.0").unwrap();
        assert_eq!(fs::read_to_string(app.join("version")).unwrap(), "old");
        assert!(!old.exists());
        assert!(has_failed(&versions, &failed));
        assert!(!has_failed(&versions, &Version::new(9, 0, 1)));
        fs::remove_dir_all(&dir).unwrap();
    }
}
