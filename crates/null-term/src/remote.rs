//! Shows the sessions of the mux on a host. `ssh` or `tsh ssh` runs `null-term mux --stdio` there to
//! reach it.

use crate::{
    gui::{connect_or_start_mux, subscribe},
    password,
    teleport::{self, Status},
    windows::Events,
};
use anyhow::{Context, Error, Result, bail};
use futures::channel::mpsc;
use gpui::{App, Global};
use ipc::Client;
use mux_protocol::ClientRole;
use std::{
    io::{self, Read, Write},
    process::{Command, Stdio},
};

/// Set if the app shows the sessions of a host, whose files and programs are not here.
pub struct Remote;

impl Global for Remote {}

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

/// Connects to the mux of the host with this name, which for a Teleport node is what
/// `teleport::host_name` returns. `ssh` tells on stderr what went wrong.
pub fn connect(name: &str) -> Result<(Client, Events)> {
    let dir = config::dir().context("found no directory for the settings")?;
    let config = config::load(&dir).map_err(Error::msg)?;
    let (argv, env) = if let Some((cluster, login, node)) = teleport::split_host_name(name) {
        let program = teleport::find(config.teleport.tsh_path).context("tsh is not installed")?;
        // `tsh` would ask for the login where nobody sees it.
        if !matches!(teleport::status(&program)?, Status::LoggedIn(_)) {
            bail!("the Teleport login has ended");
        }
        let program = program.to_string_lossy();
        (teleport::mux_argv(&program, cluster, login, node), None)
    } else {
        let mut hosts = config::all_hosts(&config.hosts).into_iter();
        let host = hosts
            .find(|host| host.name == name && host.kind == config::HostKind::Ssh)
            .with_context(|| format!("there is no SSH host \"{name}\""))?;
        let has_password = host.uses_saved_password();
        let env = has_password.then(|| password::environment(&host));
        (host.mux_argv(), env.transpose()?)
    };
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .envs(env.into_iter().flatten())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    #[cfg(windows)]
    {
        // Without it, a console window flashes up.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(&mut command, CREATE_NO_WINDOW);
    }
    let mut ssh = command
        .spawn()
        .with_context(|| format!("could not run {}", argv[0]))?;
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
        .with_context(|| {
            format!("could not reach null-term on {name}; it has to be installed there")
        })
}

/// Connects stdin and stdout with the mux of this computer, which goes on when they close.
pub fn relay() -> Result<()> {
    let socket = ipc::socket_path()?;
    let stream = connect_or_start_mux(|| ipc::connect(&socket))?;
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let _ = io::copy(&mut io::stdin().lock(), &mut &stream);
            // The other side is gone. Nothing else would end the wait for the mux.
            std::process::exit(0);
        });
        let mut stdout = io::stdout().lock();
        let mut buffer = vec![0; 64 * 1024];
        loop {
            let count = (&stream).read(&mut buffer)?;
            if count == 0 {
                // The other thread still waits for stdin.
                std::process::exit(0);
            }
            stdout.write_all(&buffer[..count])?;
            // It would hold back what follows the last line break.
            stdout.flush()?;
        }
    })
}
