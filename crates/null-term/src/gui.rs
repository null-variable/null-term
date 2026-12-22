use anyhow::{Context, Result, bail};
use futures::channel::{
    mpsc::{self, UnboundedReceiver},
    oneshot,
};
use gpui::{
    App, AppContext, Bounds, Focusable, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions,
    actions, px, size,
};
use ipc::Client;
use mux_protocol::{ClientRole, Event, GridSize, PaneInfo, Request, Response, SpawnTarget};
use std::{
    io::{self, ErrorKind},
    path::Path,
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use terminal_view::TerminalView;

actions!(app, [Quit]);

const MUX_START_TIMEOUT: Duration = Duration::from_secs(5);
/// Only until the first layout measures the window.
const INITIAL_SIZE: GridSize = GridSize {
    cols: 80,
    rows: 24,
    cell_px: (8, 16),
};

type Events = UnboundedReceiver<Option<Event>>;

pub fn run() -> Result<()> {
    let (client, events) = connect_or_start_mux(&ipc::socket_path()?)?;
    let pane = attach_pane(&client)?;
    let client = Arc::new(client);
    gpui_platform::application().run(move |cx| open_window(client, pane, events, cx));
    Ok(())
}

fn open_window(client: Arc<Client>, pane: PaneInfo, events: Events, cx: &mut App) {
    terminal_view::init(cx);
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

    let title = if pane.title.is_empty() {
        "null-term".into()
    } else {
        pane.title.into()
    };
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(960.), px(640.)),
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some(title),
            ..Default::default()
        }),
        ..Default::default()
    };
    let opening = cx.open_window(options, move |window, cx| {
        let view = cx.new(|cx| TerminalView::new(client, pane.id, events, window, cx));
        window.focus(&view.focus_handle(cx), cx);
        view
    });
    cx.spawn(async move |cx| {
        if let Err(error) = opening.await {
            eprintln!("could not open a window: {error:#}");
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
    cx.activate(true);
}

/// Picks up the session a lost GUI left behind, or starts a shell.
fn attach_pane(client: &Client) -> Result<PaneInfo> {
    if let Response::State { panes, .. } = client.call(Request::GetState)?
        && let Some(pane) = panes.into_iter().next()
    {
        return Ok(pane);
    }
    let request = Request::SpawnPane {
        target: SpawnTarget::NewTab,
        cmd: None,
        cwd: None,
        env: Vec::new(),
        size: INITIAL_SIZE,
    };
    match client.call(request).context("could not start a shell")? {
        Response::Pane(id) => Ok(PaneInfo {
            id,
            title: String::new(),
            size: INITIAL_SIZE,
        }),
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

fn connect(socket: &Path) -> io::Result<(Client, Events)> {
    let (sender, events) = mpsc::unbounded();
    let client = Client::connect(socket, ClientRole::Gui, move |event| {
        let _ = sender.unbounded_send(event);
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
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command.spawn()
}
