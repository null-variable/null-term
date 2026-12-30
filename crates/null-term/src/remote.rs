//! Shows the sessions of the mux on a host. `ssh` or `tsh ssh` runs `null-term mux --stdio` there to
//! reach it.

use crate::{
    gui::{self, subscribe},
    notifications, password,
    teleport::{self, Status},
    transfers, update,
    windows::Events,
};
use anyhow::{Context, Error, Result, bail};
use config::{Host, HostKind};
use futures::{StreamExt, channel::mpsc};
use gpui::{App, Global};
use ipc::{Client, Listener};
use mux_protocol::{ClientRole, Event};
use std::{
    fs::File,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Set if the app shows the sessions of a host, whose files and programs are not here.
pub struct Remote {
    /// `None` if it could not be found out how `ssh` gets there.
    host: Option<Host>,
    files: Arc<Client>,
}

impl Global for Remote {}

/// A mux in this process that only copies files, as the one of the host cannot reach those of this
/// computer. It ends with the app, and the transfers with it.
pub struct FileMux {
    pub client: Arc<Client>,
    events: Events,
    dir: PathBuf,
}

impl FileMux {
    /// `dir` is for this process only.
    pub fn start(dir: PathBuf) -> Result<Self> {
        let socket = dir.join("mux.sock");
        let listener = Listener::bind(&socket)?;
        let path = socket.clone();
        std::thread::spawn(move || mux::serve(listener, path, mux::REATTACH_GRACE));
        let (client, events) = gui::connect(&socket)?;
        Ok(Self {
            client: Arc::new(client),
            events,
            dir,
        })
    }
}

/// Call before the windows open.
pub fn init(host: Option<Host>, files: FileMux, cx: &mut App) {
    let FileMux {
        client,
        mut events,
        dir,
    } = files;
    cx.set_global(Remote {
        host,
        files: client,
    });
    cx.spawn(async move |cx| {
        while let Some(event) = events.next().await {
            if let Some(Event::TransferChanged(transfer)) = event {
                cx.update(|cx| {
                    transfers::update(transfer.clone(), cx);
                    notifications::show_transfer(&transfer, cx);
                });
            }
        }
    })
    .detach();
    // shortcut: a crash leaves the directory, which has no secrets.
    cx.on_app_quit(move |_| {
        let _ = std::fs::remove_dir_all(&dir);
        async {}
    })
    .detach();
}

/// The host whose sessions the app shows.
pub fn host(cx: &App) -> Option<Host> {
    cx.try_global::<Remote>()?.host.clone()
}

/// The mux for files, if it is not the one of the sessions.
pub fn files(cx: &App) -> Option<Arc<Client>> {
    Some(cx.try_global::<Remote>()?.files.clone())
}

pub fn is_remote(cx: &App) -> bool {
    cx.has_global::<Remote>()
}

/// Runs `null-term remote` until it ends, so not for the main thread.
pub fn open(name: &str) -> Result<()> {
    // Not a pipe, as that would break once this app quits before the other.
    // shortcut: one file for all, so errors of two that fail at once can mix.
    let log = ipc::socket_path()?.with_extension("remote.log");
    let status = Command::new(std::env::current_exe()?)
        .args(["remote", name])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&log)?)
        .status()
        .context("could not start null-term")?;
    if !status.success() {
        bail!("{}", std::fs::read_to_string(&log)?.trim());
    }
    Ok(())
}

/// Where `install` puts the program on a host. Each version has its own, as a mux may still run.
fn installed() -> String {
    format!("~/.local/share/null-term/{VERSION}/null-term")
}

/// Runs null-term on a host, preferably what `install` put there. The shells of Unix and `cmd` all
/// know `||`.
fn run_there(args: &str) -> String {
    format!("{} {args} || null-term {args}", installed())
}

/// The platform of the host if `install` can help, as it has no null-term of this version.
pub fn missing(name: &str) -> Result<Option<String>> {
    let probe = format!("uname -sm; {}", run_there("--self-check"));
    let output = command(name, &probe)?
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    Ok(missing_in(&String::from_utf8_lossy(&output.stdout)))
}

/// Reads what the probe printed. Startup files of the shell may have printed something before.
fn missing_in(output: &str) -> Option<String> {
    let has_version = |line: &str| line.split(' ').next() == Some(VERSION);
    if output.lines().any(has_version) {
        return None;
    }
    let platform = output.lines().find_map(|line| match line.trim() {
        "Linux x86_64" => Some("host-linux-x86_64"),
        "Linux aarch64" => Some("host-linux-aarch64"),
        _ => None,
    });
    platform.map(Into::into)
}

/// Puts null-term on the host. `platform` is what `missing` returned.
pub fn install(name: &str, platform: &str) -> Result<()> {
    let program = update::host_program(platform)?;
    let size = program.metadata()?.len();
    upload(command(name, &receive(size))?, &program)
}

/// Keeps what comes on stdin only if all of it arrived and it runs there.
fn receive(size: u64) -> String {
    let to = installed();
    let dir = to.trim_end_matches("/null-term");
    format!(
        "sh -c 'umask 077; mkdir -p {dir} && cd {dir} && cat > new.$$ \
         && test $(wc -c < new.$$) -eq {size} && chmod 700 new.$$ && ./new.$$ --self-check \
         && mv new.$$ null-term || {{ rm -f new.$$; exit 1; }}'"
    )
}

fn upload(mut command: Command, program: &Path) -> Result<()> {
    let output = command
        .stdin(File::open(program)?)
        .stderr(Stdio::piped())
        .output()?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!("the host did not take it: {}", error.trim());
    }
    Ok(())
}

/// Connects to the mux of the host with this name. `ssh` tells on stderr what went wrong.
pub fn connect(name: &str) -> Result<(Client, Events)> {
    let mut ssh = command(name, &run_there("mux --stdio"))?
        .stdin(Stdio::piped())
        .spawn()
        .context("could not start the connection")?;
    let output = ssh.stdout.take().context("ssh has no output")?;
    let input = ssh.stdin.take().context("ssh has no input")?;
    // Ends once the connection does.
    std::thread::spawn(move || ssh.wait());
    let (sender, events) = mpsc::unbounded();
    let on_event = move |event| {
        let _ = sender.unbounded_send(event);
    };
    Client::over(output, input, ClientRole::Gui, on_event)
        .and_then(|client| subscribe(client, events))
        .with_context(|| format!("could not reach null-term {VERSION} on {name}"))
}

/// What `ssh` connects to for the files of the host with this name. Asks `tsh` for a Teleport node,
/// which takes a while.
pub fn find_host(name: &str) -> Result<Host> {
    let config = load_config()?;
    if teleport::split_host_name(name).is_some() {
        return teleport::find_host(name, config.teleport.tsh_path);
    }
    ssh_host(name, &config)
}

fn load_config() -> Result<config::Config> {
    let dir = config::dir().context("found no directory for the settings")?;
    config::load(&dir).map_err(Error::msg)
}

fn ssh_host(name: &str, config: &config::Config) -> Result<Host> {
    let mut hosts = config::all_hosts(&config.hosts).into_iter();
    hosts
        .find(|host| host.name == name && host.kind == HostKind::Ssh)
        .with_context(|| format!("there is no SSH host \"{name}\""))
}

/// Runs `there` on the host with this name, which for a Teleport node is what
/// `teleport::host_name` returns.
fn command(name: &str, there: &str) -> Result<Command> {
    let config = load_config()?;
    let (argv, env) = if let Some((cluster, login, node)) = teleport::split_host_name(name) {
        let program = teleport::find(config.teleport.tsh_path).context("tsh is not installed")?;
        // `tsh` would ask for the login where nobody sees it.
        if !matches!(teleport::status(&program)?, Status::LoggedIn(_)) {
            bail!("the Teleport login has ended");
        }
        let program = program.to_string_lossy();
        let argv = teleport::command_argv(&program, cluster, login, node, there);
        (argv, None)
    } else {
        let host = ssh_host(name, &config)?;
        let has_password = host.uses_saved_password();
        let env = has_password.then(|| password::environment(&host));
        (host.command_argv(there), env.transpose()?)
    };
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .envs(env.into_iter().flatten())
        .stdout(Stdio::piped());
    #[cfg(windows)]
    {
        // Without it, a console window flashes up.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_hosts_without_this_version_need_it() {
        let linux = Some("host-linux-x86_64".to_owned());
        assert_eq!(missing_in("Welcome!\nLinux x86_64\n"), linux);
        assert_eq!(missing_in("Linux x86_64\n0.0.1 1 1\n"), linux);
        let arm = Some("host-linux-aarch64".to_owned());
        assert_eq!(missing_in("Linux aarch64\n"), arm);
        assert_eq!(
            missing_in(&format!("Linux x86_64\n{VERSION} 49 49\n")),
            None
        );
        for other in ["", "Darwin arm64\n", "Linux riscv64\n"] {
            assert_eq!(missing_in(other), None);
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_a_whole_program_that_runs_is_kept() {
        let home = std::env::temp_dir().join(format!("nt-install-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let there = |command: &str| {
            let mut shell = Command::new("/bin/sh");
            shell.args(["-c", command]).env("HOME", &home);
            shell.stdout(Stdio::piped());
            shell
        };
        let program = home.join("program");
        let dir = home.join(".local/share/null-term").join(VERSION);
        let write = |text: &str| {
            std::fs::write(&program, text).unwrap();
            text.len() as u64
        };

        let size = write("#!/bin/sh\nexit 1\n");
        assert!(upload(there(&receive(size)), &program).is_err());
        let size = write("#!/bin/sh\necho \"ran $*\"\n");
        assert!(upload(there(&receive(size + 1)), &program).is_err());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

        upload(there(&receive(size)), &program).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let output = there(&run_there("mux --stdio")).output().unwrap();
        assert_eq!(output.stdout, b"ran mux --stdio\n");
        std::fs::remove_dir_all(&home).unwrap();
    }
}
