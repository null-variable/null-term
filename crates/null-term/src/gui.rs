use crate::{
    keymap, notifications, quick, settings,
    windows::{self, Events},
    workspace::spawn_shell,
};
use anyhow::{Context, Result, bail};
use futures::channel::{mpsc, oneshot};
use gpui::{App, QuitMode, actions};
use ipc::Client;
use mux_protocol::{
    ClientRole, EventKind, PaneFilter, PaneInfo, QUICK_WINDOW, Request, Response, SpawnTarget, Tab,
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
    // The first shell needs the settings before the app runs. With a mistake in them, the mux keeps
    // what it has.
    if let Some(Ok(config)) = config::dir().map(|dir| config::load(&dir)) {
        client
            .call(configure(&config.terminal))
            .context("could not apply the settings")?;
    }
    let state = attach(&client)?;
    let client = Arc::new(client);
    let app = gpui_platform::application().with_quit_mode(QuitMode::Explicit);
    let reopening = client.clone();
    // Only macOS asks for this, as when its Dock icon is clicked.
    app.on_reopen(move |cx| {
        if cx.windows().is_empty() {
            let request = spawn_shell(SpawnTarget::NewTab { window: None }, None);
            reopening.request(request, |result| {
                if let Err(error) = result {
                    eprintln!("could not open a window: {error}");
                }
            });
        }
    });
    app.run(move |cx| start(client, state, events, cx));
    Ok(())
}

fn start(client: Arc<Client>, state: (Vec<Tab>, Vec<PaneInfo>), events: Events, cx: &mut App) {
    terminal_view::init(cx);
    keymap::init(cx);
    notifications::init(cx);
    if let Some(dir) = config::dir() {
        let client = client.clone();
        let configure = move |terminal: &config::Terminal| {
            client.request(configure(terminal), |result| {
                if let Err(error) = result {
                    eprintln!("could not apply the settings: {error}");
                }
            });
        };
        settings::init(dir, configure, cx);
    }
    cx.on_action(|_: &Quit, cx| cx.quit());
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() && !quick::has_tabs(cx) {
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
    quick::init(cx);
}

fn configure(terminal: &config::Terminal) -> Request {
    Request::Configure {
        shell: terminal.shell.clone(),
        scrollback: terminal.scrollback,
        shell_integration: terminal.shell_integration,
    }
}

/// Picks up the session a lost GUI left behind, or starts a shell.
pub fn attach(client: &Client) -> Result<(Vec<Tab>, Vec<PaneInfo>)> {
    let state = get_state(client)?;
    // The quick terminal alone would leave nothing to see.
    if state.0.iter().any(|tab| tab.window != QUICK_WINDOW) {
        return Ok(state);
    }
    client
        .call(spawn_shell(SpawnTarget::NewTab { window: None }, None))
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
