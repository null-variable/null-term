use crate::{
    settings,
    windows::{self, Events},
    workspace::{self, spawn_shell},
};
use anyhow::{Context, Result, bail};
use futures::channel::{mpsc, oneshot};
use gpui::{App, KeyBinding, actions};
use ipc::Client;
use mux_protocol::{
    ClientRole, EventKind, PaneFilter, PaneInfo, Request, Response, SpawnTarget, Tab,
};
use std::{
    io::{self, ErrorKind},
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

actions!(app, [Quit]);

const MUX_START_TIMEOUT: Duration = Duration::from_secs(5);

pub fn run() -> Result<()> {
    let (client, events) = connect_or_start_mux(&ipc::socket_path()?)?;
    let state = attach(&client)?;
    let client = Arc::new(client);
    gpui_platform::application().run(move |cx| start(client, state, events, cx));
    Ok(())
}

fn start(client: Arc<Client>, state: (Vec<Tab>, Vec<PaneInfo>), events: Events, cx: &mut App) {
    terminal_view::init(cx);
    workspace::init(cx);
    if let Some(dir) = config::dir() {
        settings::init(dir, cx);
    }
    cx.on_action(|_: &Quit, cx| cx.quit());
    if cfg!(target_os = "macos") {
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    }
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();
    // Quitting ends the sessions. A crash skips this, and the mux waits for a new GUI.
    let quitting = client.clone();
    cx.on_app_quit(move |_| {
        let (done, response) = oneshot::channel();
        quitting.request(Request::Shutdown, move |_| {
            let _ = done.send(());
        });
        async move {
            let _ = response.await;
        }
    })
    .detach();

    windows::open(client, state, events, cx);
}

/// Picks up the session a lost GUI left behind, or starts a shell.
pub fn attach(client: &Client) -> Result<(Vec<Tab>, Vec<PaneInfo>)> {
    let state = get_state(client)?;
    if !state.0.is_empty() {
        return Ok(state);
    }
    client
        .call(spawn_shell(SpawnTarget::NewTab { window: None }))
        .context("could not start a shell")?;
    get_state(client)
}

fn get_state(client: &Client) -> Result<(Vec<Tab>, Vec<PaneInfo>)> {
    match client.call(Request::GetState)? {
        Response::State { tabs, panes } => Ok((tabs, panes)),
        other => bail!("unexpected answer from the mux: {other:?}"),
    }
}

fn connect_or_start_mux(socket: &Path) -> Result<(Client, Events)> {
    match connect(socket) {
        Err(error) if is_absent(&error) => {}
        result => return result.context("could not connect to the mux"),
    }
    let mut mux = start_mux().context("could not start the mux")?;
    let start = Instant::now();
    loop {
        match connect(socket) {
            Err(error) if is_absent(&error) => {
                if let Some(status) = mux.try_wait()?
                    && !status.success()
                {
                    bail!("the mux failed to start: {status}. Run `null-term mux` to see why");
                }
                if start.elapsed() > MUX_START_TIMEOUT {
                    return Err(error).context("the mux did not start in time");
                }
                thread::sleep(Duration::from_millis(5));
            }
            result => return result.context("could not connect to the mux"),
        }
    }
}

pub fn connect(socket: &Path) -> io::Result<(Client, Events)> {
    let (sender, events) = mpsc::unbounded();
    let client = Client::connect(socket, ClientRole::Gui, move |event| {
        let _ = sender.unbounded_send(event);
    })?;
    client.call(Request::Subscribe {
        panes: PaneFilter::All,
        events: EventKind::ALL.to_vec(),
    })?;
    Ok((client, events))
}

fn is_absent(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::NotFound | ErrorKind::ConnectionRefused
    )
}

fn start_mux() -> io::Result<std::process::Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("mux")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Packing the scrollback frees memory that the default allocator mostly keeps: about 12 MiB for
    // each full tab instead of 4 (`bench/panes.py`). It reads this only when a process starts.
    #[cfg(target_os = "macos")]
    command.env(pty::SPACE_EFFICIENT_MALLOC, "1");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.spawn()
}
