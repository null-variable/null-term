use crate::{
    keymap, notifications,
    quick::{self, Order},
    recent, remote, settings, sidebar, teleport, update,
    windows::{self, Events, State},
    workspace::{after_files, after_programs, spawn_shell},
};
use anyhow::{Context, Result, bail};
use futures::channel::{mpsc, oneshot};
use gpui::{App, Global, QuitMode, actions};
use ipc::Client;
use mux_protocol::{
    ClientRole, EventKind, McpPolicies, McpSettings, PaneFilter, Policy, QUICK_WINDOW, Request,
    Response, SpawnTarget,
};
use std::{io, path::Path, sync::Arc};

actions!(app, [CheckForUpdates, Quit, QuitAll, Restart]);

/// Set once the app quits only to start again, so that the mux keeps the sessions.
pub struct Restarting;

impl Global for Restarting {}

/// Set once the app quits together with the sessions, whatever the settings say.
struct EndingSessions;

impl Global for EndingSessions {}

/// Shows the sessions of this computer, or those of the host with this name. With `ends`, it asks
/// to end them right away.
pub fn run(host: Option<&str>, ends: bool) -> Result<()> {
    let (client, events) = match host {
        Some(name) => remote::connect(name)?,
        None => {
            let socket = ipc::socket_path()?;
            headless::connect_or_start_mux(|| connect(&socket))?
        }
    };
    let is_remote = host.is_some();
    let files = match host {
        Some(name) => {
            // Meanwhile, the rest gets ready.
            let name = name.to_owned();
            let finding = std::thread::spawn(move || remote::find_host(&name));
            let dir = format!("files-{}", std::process::id());
            let files = remote::FileMux::start(ipc::socket_path()?.with_file_name(dir));
            Some((finding, files.context("could not get ready to copy files")?))
        }
        None => None,
    };
    // The first shell needs the settings before the app runs. With a mistake in them, the mux keeps
    // what it has.
    if let Some(Ok(config)) = config::dir().map(|dir| config::load(&dir)) {
        client
            .call(configure(&config, is_remote))
            .context("could not apply the settings")?;
        if let Some((_, files)) = &files {
            files.client.call(configure(&config, is_remote))?;
        }
    }
    let state = attach(&client)?;
    let client = Arc::new(client);
    let files = files.map(|(finding, files)| {
        let host = finding.join().expect("it does not panic");
        let host = host.inspect_err(|error| eprintln!("the file panel stays empty: {error:#}"));
        (host.ok(), files)
    });
    let app = gpui_platform::application().with_quit_mode(QuitMode::Explicit);
    #[cfg(target_os = "macos")]
    crate::system_quit::listen();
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
        if let Some((host, files)) = files {
            remote::init(host, files, cx);
        }
        start(client, state, events, cx);
        // Waits until the windows are open.
        if ends {
            quick::order(Order::End, cx);
        }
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
    crate::file_view::init(cx);
    keymap::init(cx);
    notifications::init(client.clone(), cx);
    match ipc::socket_path() {
        Ok(socket) => {
            recent::init(socket.with_extension("recent.json"), cx);
            sidebar::init(socket.with_extension("sidebar.json"), cx);
        }
        Err(error) => eprintln!("could not load what was used last: {error}"),
    }
    let is_remote = remote::is_remote(cx);
    if let Some(dir) = config::dir() {
        let clients = [Some(client.clone()), remote::files(cx)];
        let configure = move |config: &config::Config| {
            for client in clients.iter().flatten() {
                client.request(configure(config, is_remote), |result| {
                    if let Err(error) = result {
                        eprintln!("could not apply the settings: {error}");
                    }
                });
            }
        };
        settings::init(dir, configure, cx);
    }
    send_colors(client.clone(), cx);
    handle_quitting(&client, cx);
    #[cfg(target_os = "macos")]
    {
        let client = client.clone();
        crate::system_quit::handle(cx, move |ends_session, cx| {
            let quits = quits_at_once(&client, ends_session, cx);
            if !quits {
                cx.activate(true);
                quit(&client, cx);
            }
            quits
        });
    }
    cx.on_action(|_: &CheckForUpdates, cx| update::check(cx));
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

/// Quits or restarts when asked to, once the user agreed to what gets lost.
pub fn handle_quitting(client: &Arc<Client>, cx: &mut App) {
    let quitting = client.clone();
    cx.on_action(move |_: &Quit, cx| quit(&quitting, cx));
    let quitting = client.clone();
    cx.on_action(move |_: &QuitAll, cx| {
        let client = quitting.clone();
        after_files(cx, move |cx| {
            after_programs(&client, "Quit", cx, |cx| {
                cx.set_global(EndingSessions);
                cx.quit();
            });
        });
    });
    let restarting = client.clone();
    cx.on_action(move |_: &Restart, cx| {
        let client = restarting.clone();
        after_files(cx, move |cx| {
            let restart = |cx: &mut App| quick::order(Order::Restart, cx);
            if update::ends_sessions(cx) {
                after_programs(&client, "Restart", cx, restart);
            } else {
                restart(cx);
            }
        });
    });
}

fn quit(client: &Arc<Client>, cx: &mut App) {
    let client = client.clone();
    after_files(cx, move |cx| {
        if settings::keeps_sessions(cx) {
            quick::order(Order::Leave, cx);
        } else {
            after_programs(&client, "Quit", cx, |cx| cx.quit());
        }
    });
}

/// Whether there is nothing to ask or do before macOS ends the app. Otherwise a logout stops, so
/// one does not wait for windows to be saved.
#[cfg(target_os = "macos")]
pub fn quits_at_once(client: &Client, ends_session: bool, cx: &App) -> bool {
    if crate::workspace::unsaved_window(cx).is_some() {
        return false;
    }
    if settings::keeps_sessions(cx) {
        return ends_session;
    }
    let (reply, response) = std::sync::mpsc::channel();
    client.request(Request::CheckShutdown, move |result| {
        let _ = reply.send(result);
    });
    // macOS waits for the answer, and so does the whole app.
    let answer = response.recv_timeout(std::time::Duration::from_secs(1));
    use std::sync::mpsc::RecvTimeoutError::Timeout;
    !matches!(
        answer,
        Ok(Err(mux_protocol::MuxError::Busy { .. })) | Err(Timeout)
    )
}

/// Tells the mux the colors of the theme, now and whenever they change. Panes that look different
/// tell theirs after that.
fn send_colors(client: Arc<Client>, cx: &mut App) {
    let mut sent = None;
    let mut send = move |cx: &mut App| {
        let colors = terminal_view::theme_colors(&terminal_view::appearance(cx).colors);
        if sent.as_ref() == Some(&colors) {
            return;
        }
        sent = Some(colors.clone());
        client.request(Request::SetColors { pane: None, colors }, |result| {
            if let Err(error) = result {
                eprintln!("could not tell the colors: {error}");
            }
        });
    };
    send(cx);
    cx.observe_global::<settings::Settings>(send).detach();
}

fn configure(config: &config::Config, is_remote: bool) -> Request {
    let (terminal, mcp) = (&config.terminal, config.mcp);
    let policy = |rule: config::McpRule| match rule.or(mcp.default_policy) {
        config::McpPolicy::Ask => Policy::Ask,
        config::McpPolicy::Allow => Policy::Allow,
        config::McpPolicy::Deny => Policy::Deny,
    };
    Request::Configure {
        // The path is one of this computer.
        shell: terminal.shell.clone().filter(|_| !is_remote),
        scrollback: terminal.scrollback,
        shell_integration: terminal.shell_integration,
        encoding: terminal.encoding.clone(),
        mcp: McpSettings {
            enabled: mcp.enabled,
            policies: McpPolicies {
                read: policy(mcp.policy.read),
                history: policy(mcp.policy.history),
                input: policy(mcp.policy.input),
                run: policy(mcp.policy.run),
                run_in_panes: policy(mcp.policy.run_in_panes),
                open: policy(mcp.policy.open),
                close: policy(mcp.policy.close),
                worktrees: policy(mcp.policy.worktrees),
                remote: policy(mcp.policy.remote),
                harmful: match mcp.policy.harmful {
                    config::McpHarmful::Ask => Policy::Ask,
                    config::McpHarmful::Deny => Policy::Deny,
                },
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
            // Paths of this computer.
            folders: (config.recording.workspaces())
                .filter(|_| !is_remote)
                .map(Into::into)
                .collect(),
            keep_days: config.recording.keep_days,
            max_megabytes: config.recording.max_megabytes,
        },
        // A lost connection must not end the sessions of a host.
        keep_alive: config.mux.keep_alive || is_remote,
        restore_scrollback: config.mux.restore_scrollback,
        parallel_transfers: config.files.parallel_transfers,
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
