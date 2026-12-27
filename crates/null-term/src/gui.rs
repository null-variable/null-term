use crate::{
    keymap, notifications,
    quick::{self, Order},
    remote, settings, teleport, update,
    windows::{self, Events, State},
    workspace::spawn_shell,
};
use anyhow::{Context, Result, bail};
use futures::channel::{mpsc, oneshot};
use gpui::{App, Global, QuitMode, actions};
use ipc::Client;
use mux_protocol::{
    ClientRole, EventKind, McpSettings, PaneFilter, Policy, QUICK_WINDOW, Request, Response,
    SpawnTarget,
};
use std::{
    io::{self, ErrorKind},
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

actions!(app, [Quit, QuitAll, Restart]);

/// Set once the app quits only to start again, so that the mux keeps the sessions.
pub struct Restarting;

impl Global for Restarting {}

/// Set once the app quits together with the sessions, whatever the settings say.
struct EndingSessions;

impl Global for EndingSessions {}

const MUX_START_TIMEOUT: Duration = Duration::from_secs(5);

/// Shows the sessions of this computer, or those of the host with this name.
pub fn run(host: Option<&str>) -> Result<()> {
    let (client, events) = match host {
        Some(name) => remote::connect(name)?,
        None => {
            let socket = ipc::socket_path()?;
            connect_or_start_mux(|| connect(&socket))?
        }
    };
    let is_remote = host.is_some();
    // The first shell needs the settings before the app runs. With a mistake in them, the mux keeps
    // what it has.
    if let Some(Ok(config)) = config::dir().map(|dir| config::load(&dir)) {
        client
            .call(configure(&config, is_remote))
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
    app.run(move |cx| {
        if is_remote {
            cx.set_global(remote::Remote);
        }
        start(client, state, events, cx);
    });
    Ok(())
}

fn start(client: Arc<Client>, state: State, events: Events, cx: &mut App) {
    // Asked now, as the path of a program is lost once an update replaces its file. That of an
    // AppImage's program is gone as soon as it quits.
    #[cfg(target_os = "linux")]
    if let Some(path) = update::appimage().or_else(|| std::env::current_exe().ok()) {
        cx.set_restart_path(path);
    }
    terminal_view::init(cx);
    keymap::init(cx);
    notifications::init(client.clone(), cx);
    let is_remote = remote::is_remote(cx);
    if let Some(dir) = config::dir() {
        let client = client.clone();
        let configure = move |config: &config::Config| {
            client.request(configure(config, is_remote), |result| {
                if let Err(error) = result {
                    eprintln!("could not apply the settings: {error}");
                }
            });
        };
        settings::init(dir, configure, cx);
    }
    cx.on_action(|_: &Quit, cx| {
        if settings::keeps_sessions(cx) {
            quick::order(Order::Leave, cx);
        } else {
            cx.quit();
        }
    });
    cx.on_action(|_: &QuitAll, cx| {
        cx.set_global(EndingSessions);
        cx.quit();
    });
    cx.on_action(|_: &Restart, cx| quick::order(Order::Restart, cx));
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() && !quick::has_tabs(cx) {
            cx.quit();
        }
    })
    .detach();
    // Quitting ends the sessions, unless the settings keep them. A crash skips this, and the mux
    // waits for a new GUI.
    let quitting = client.clone();
    cx.on_app_quit(move |cx| {
        let restarts = cx.has_global::<Restarting>();
        let keeps = !restarts && settings::keeps_sessions(cx) && !cx.has_global::<EndingSessions>();
        // The next start could not reach the sessions with a version that the mux does not know.
        let fallback = if keeps && !update::speaks_to_mux(cx) {
            None
        } else {
            update::install(cx)
        };
        let (done, response) = oneshot::channel();
        let request = if restarts {
            fallback.map(|fallback| Request::ExpectGui { fallback })
        } else if keeps {
            None
        } else {
            Some(Request::Shutdown)
        };
        if let Some(request) = request {
            quitting.request(request, move |_| {
                let _ = done.send(());
            });
        }
        async move {
            let _ = response.await;
        }
    })
    .detach();

    windows::open(client, state, events, cx);
    // The app for this computer does the rest.
    if is_remote {
        return;
    }
    quick::init(cx);
    update::init(cx);
    teleport::init(cx);
}

fn configure(config: &config::Config, is_remote: bool) -> Request {
    let (terminal, mcp) = (&config.terminal, config.mcp);
    Request::Configure {
        // The path is one of this computer.
        shell: terminal.shell.clone().filter(|_| !is_remote),
        scrollback: terminal.scrollback,
        shell_integration: terminal.shell_integration,
        encoding: terminal.encoding.clone(),
        mcp: McpSettings {
            enabled: mcp.enabled,
            default_policy: match mcp.default_policy {
                config::McpPolicy::Ask => Policy::Ask,
                config::McpPolicy::Allow => Policy::Allow,
                config::McpPolicy::Deny => Policy::Deny,
            },
            approval_timeout_s: mcp.approval_timeout_seconds,
        },
        recording: mux_protocol::RecordingSettings {
            agents: config.recording.agents,
            hosts: config
                .hosts
                .iter()
                .filter(|host| host.record)
                .map(|host| host.name.clone())
                .collect(),
            keep_days: config.recording.keep_days,
            max_megabytes: config.recording.max_megabytes,
        },
        // A lost connection must not end the sessions of a host.
        keep_alive: config.mux.keep_alive || is_remote,
        restore_scrollback: config.mux.restore_scrollback,
    }
}

/// Picks up the session a lost GUI left behind, or starts a shell.
pub fn attach(client: &Client) -> Result<State> {
    let state = get_state(client)?;
    // The quick terminal alone would leave nothing to see.
    if state.tabs.iter().any(|tab| tab.window != QUICK_WINDOW) {
        return Ok(state);
    }
    client
        .call(spawn_shell(SpawnTarget::NewTab { window: None }, None))
        .context("could not start a shell")?;
    get_state(client)
}

fn get_state(client: &Client) -> Result<State> {
    match client.call(Request::GetState)? {
        Response::State {
            tabs,
            panes,
            windows,
            permissions,
            transfers,
            chats,
        } => Ok(State {
            tabs,
            panes,
            windows,
            permissions,
            transfers,
            chats,
        }),
        other => bail!("unexpected answer from the mux: {other:?}"),
    }
}

/// Starts a mux if `connect` finds none.
pub fn connect_or_start_mux<T>(connect: impl Fn() -> io::Result<T>) -> Result<T> {
    match connect() {
        Err(error) if is_absent(&error) => {}
        result => return result.context("could not connect to the mux"),
    }
    let mut mux = start_mux().context("could not start the mux")?;
    let start = Instant::now();
    loop {
        match connect() {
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
    subscribe(client, events)
}

pub fn subscribe(client: Client, events: Events) -> io::Result<(Client, Events)> {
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
