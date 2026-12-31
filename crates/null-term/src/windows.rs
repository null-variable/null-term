//! Keeps one GUI window open for each of the mux's windows.

use crate::{
    badge::{self, Badge},
    gui::Restarting,
    notifications,
    quick::{self, Order, Quick},
    update,
    workspace::{DEFAULT_TITLE, TITLE_BAR_HEIGHT, Workspace, spawn_shell},
};
use config::Titlebar;
use futures::{
    StreamExt,
    channel::{
        mpsc::{self, UnboundedReceiver},
        oneshot,
    },
    stream,
};
use gpui::{
    App, AppContext, AsyncApp, Bounds, ClipboardItem, DisplayId, Pixels, TitlebarOptions, Window,
    WindowBounds, WindowDecorations, WindowHandle, WindowKind, WindowOptions, point, px, size,
};
use ipc::Client;
use mux_protocol::{
    ChatChange, Event, PaneId, PaneInfo, QUICK_WINDOW, Request, SpawnTarget, Tab, WindowId,
    WindowMode, WindowState,
};
use mux_protocol::{FORWARD_HOST, TELEPORT_HOST};
use std::{collections::HashMap, path::PathBuf, sync::Arc};

pub type Events = UnboundedReceiver<Option<Event>>;
pub type Programs = HashMap<PaneId, Program>;

/// What the mux has when the GUI starts.
pub struct State {
    pub tabs: Vec<Tab>,
    pub panes: Vec<PaneInfo>,
    pub windows: Vec<WindowState>,
    pub permissions: Vec<mux_protocol::PermissionRequest>,
    pub transfers: Vec<mux_protocol::Transfer>,
    pub chats: Vec<mux_protocol::Chat>,
}

/// What is known about the program in a pane.
#[derive(Clone, Default)]
pub struct Program {
    pub title: String,
    pub name: String,
    pub cwd: Option<PathBuf>,
    /// The name of the host the pane was opened for.
    pub host: Option<String>,
    /// See `Event::SshChanged`.
    pub ssh: Vec<Vec<String>>,
    /// Chosen for the pane only. Otherwise the one in the settings applies.
    pub encoding: Option<String>,
    /// See `PaneInfo::recording`.
    pub recording: Option<PathBuf>,
    pub agent: Option<mux_protocol::AgentStatus>,
}

impl Program {
    /// Whether input goes to a Teleport node, also if the user typed `tsh`.
    pub fn is_teleport(&self) -> bool {
        self.name == "tsh" || self.teleport_host().is_some()
    }

    /// Whether the pane only forwards a port, so that input is at most a password.
    pub fn is_forward(&self) -> bool {
        let host = self.host.as_deref();
        host.is_some_and(|host| host.starts_with(FORWARD_HOST))
    }

    /// Whether it was opened for a host, or `ssh` has its terminal.
    pub fn is_on_host(&self) -> bool {
        self.host.is_some() || !self.ssh.is_empty()
    }

    /// The host name of a pane that was opened for a Teleport node.
    pub fn teleport_host(&self) -> Option<&str> {
        let host = self.host.as_deref();
        host.filter(|host| host.starts_with(TELEPORT_HOST))
    }
}

struct Windows {
    client: Arc<Client>,
    open: Vec<(WindowId, WindowHandle<Workspace>)>,
    programs: Programs,
    /// How to open the windows from before a restart.
    saved: Vec<WindowState>,
    /// The tabs of the quick terminal, also while it is hidden.
    quick_tabs: Vec<Tab>,
    /// Whether the quick terminal shows as soon as its first tab arrives.
    opening_quick: bool,
    badge: Badge,
    /// The number on the icon, and the windows that have it.
    badged: (usize, Vec<WindowId>),
}

enum Message {
    Event(Option<Event>),
    Order(Order),
}

/// `events` yields what [`Client::connect`] reported, ending with `None`.
pub fn open(client: Arc<Client>, state: State, events: Events, cx: &mut App) {
    let State {
        tabs,
        panes,
        windows: saved,
        permissions,
        transfers,
        chats,
    } = state;
    for chat in chats {
        crate::chats::update(chat.id, ChatChange::Opened(chat), cx);
    }
    // Those of a host have nothing to do with this computer.
    let is_remote = crate::remote::is_remote(cx);
    for transfer in transfers.into_iter().filter(|_| !is_remote) {
        crate::transfers::update(transfer, cx);
    }
    for request in permissions {
        crate::permissions::add(request, cx);
    }
    let (sender, orders) = mpsc::unbounded();
    cx.set_global(Quick {
        orders: sender,
        has_tabs: false,
    });
    let mut messages = stream::select(events.map(Message::Event), orders.map(Message::Order));
    let mut windows = Windows {
        client,
        open: Vec::new(),
        programs: panes
            .into_iter()
            .map(|pane| {
                let program = Program {
                    title: pane.title,
                    name: pane.process,
                    cwd: pane.cwd,
                    host: pane.host,
                    ssh: pane.ssh,
                    encoding: pane.encoding,
                    recording: pane.recording,
                    agent: pane.agent,
                };
                (pane.id, program)
            })
            .collect(),
        saved,
        quick_tabs: Vec::new(),
        opening_quick: false,
        badge: Badge::new(cx),
        badged: Default::default(),
    };
    cx.spawn(async move |cx| {
        windows.arrange(tabs, cx).await;
        if windows.open.is_empty() {
            cx.update(|cx| cx.quit());
            return;
        }
        cx.update(|cx| cx.activate(true));
        windows.show_badge(cx);
        // Events wait while a window opens, so a new window misses none.
        while let Some(message) = messages.next().await {
            match message {
                Message::Event(event) => windows.handle_event(event, cx).await,
                Message::Order(order) => windows.handle_order(order, cx).await,
            }
            windows.show_badge(cx);
        }
    })
    .detach();
}

/// Shows frames as soon as they are drawn. GPUI already draws in step with the display, so waiting
/// for it again when presenting only delays the echo of a key.
#[cfg(target_os = "macos")]
fn present_without_waiting(window: &gpui::Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    // Windows in tests have no handle.
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    // SAFETY: the handle is the view of a live window, and GPUI runs on the main thread.
    let view = unsafe { handle.ns_view.cast::<objc2_app_kit::NSView>().as_ref() };
    let layer = view.layer();
    match layer
        .as_deref()
        .and_then(|layer| layer.downcast_ref::<objc2_quartz_core::CAMetalLayer>())
    {
        Some(layer) => layer.setDisplaySyncEnabled(false),
        None => eprintln!("the window has no Metal layer, so keys may echo late"),
    }
}

/// Stops animations when the system settings ask for less motion.
#[cfg(target_os = "macos")]
fn follow_motion_setting(cx: &mut App) {
    let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace();
    cx.set_reduce_motion(workspace.accessibilityDisplayShouldReduceMotion());
}

impl Windows {
    async fn handle_event(&mut self, event: Option<Event>, cx: &mut AsyncApp) {
        if let Some(Event::LayoutChanged { tabs }) = event {
            self.arrange(tabs, cx).await;
            return;
        }
        if event == Some(Event::QuickToggled) {
            self.handle_order(Order::Toggle, cx).await;
            return;
        }
        match &event {
            Some(Event::TitleChanged { pane, title }) => {
                self.programs.entry(*pane).or_default().title = title.clone();
            }
            Some(Event::ProcessChanged { pane, name }) => {
                self.programs.entry(*pane).or_default().name = name.clone();
            }
            Some(Event::CwdChanged { pane, cwd }) => {
                self.programs.entry(*pane).or_default().cwd = Some(cwd.clone());
            }
            Some(Event::HostChanged { pane, host }) => {
                self.programs.entry(*pane).or_default().host = Some(host.clone());
            }
            Some(Event::SshChanged { pane, ssh }) => {
                self.programs.entry(*pane).or_default().ssh = ssh.clone();
            }
            Some(Event::EncodingChanged { pane, encoding }) => {
                self.programs.entry(*pane).or_default().encoding = encoding.clone();
            }
            Some(Event::RecordingChanged { pane, file }) => {
                self.programs.entry(*pane).or_default().recording = file.clone();
            }
            Some(Event::AgentChanged { pane, agent }) => {
                self.programs.entry(*pane).or_default().agent = agent.clone();
            }
            Some(Event::PermissionRequested(request)) => {
                cx.update(|cx| {
                    crate::permissions::add(request.clone(), cx);
                    // The windows tell about those for their panes.
                    if let (Some(event), None) = (&event, request.pane) {
                        notifications::show(event, DEFAULT_TITLE, None, cx);
                    }
                });
            }
            Some(Event::PermissionResolved { id, .. }) => {
                cx.update(|cx| crate::permissions::remove(*id, cx));
            }
            Some(Event::TransferChanged(transfer)) => {
                cx.update(|cx| {
                    // `remote::init` sees to those of such a window.
                    if !crate::remote::is_remote(cx) {
                        crate::transfers::update(transfer.clone(), cx);
                        notifications::show_transfer(transfer, cx);
                    }
                });
            }
            Some(Event::ChatChanged { chat, change }) => {
                cx.update(|cx| crate::chats::update(*chat, change.clone(), cx));
            }
            None => {
                cx.update(crate::permissions::clear);
                cx.update(|cx| {
                    if !crate::remote::is_remote(cx) {
                        crate::transfers::clear(cx);
                    }
                });
                cx.update(crate::chats::clear);
                for program in self.programs.values_mut() {
                    program.agent = None;
                }
                self.set_quick_tabs(Vec::new(), cx);
                if self.open.is_empty() {
                    cx.update(|cx| cx.quit());
                }
            }
            _ => {}
        }
        if let Some(event) = &event {
            self.handle_hidden(event, cx);
        }
        for (_, handle) in &self.open {
            // Fails only for a window that has just closed.
            let _ = handle.update(cx, |workspace, window, cx| {
                workspace.handle_event(&event, window, cx);
            });
        }
    }

    fn show_badge(&mut self, cx: &mut AsyncApp) {
        let count = cx.update(|cx| badge::waiting(&self.programs, crate::permissions::askers(cx)));
        let badged = (count, self.open.iter().map(|(id, _)| *id).collect());
        if self.badged != badged {
            self.badge.show(count, &self.open, cx);
            self.badged = badged;
        }
    }

    /// Does what a window would do for its panes, for the quick terminal without one.
    fn handle_hidden(&self, event: &Event, cx: &mut AsyncApp) {
        let Some(pane) = event.pane() else { return };
        if self.is_open(QUICK_WINDOW) || !self.is_quick(pane) {
            return;
        }
        let program = self.programs.get(&pane);
        let title = program.map(|program| program.title.as_str());
        let title = title.filter(|title| !title.is_empty());
        cx.update(|cx| {
            if let Event::ClipboardStore { text, .. } = event {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            }
            let folder = program.and_then(|program| program.cwd.as_deref());
            notifications::show(event, title.unwrap_or(DEFAULT_TITLE), folder, cx);
        });
    }

    async fn handle_order(&mut self, order: Order, cx: &mut AsyncApp) {
        let is_open = self.is_open(QUICK_WINDOW);
        match order {
            Order::Toggle if is_open => self.hide_quick(cx),
            Order::Toggle if self.opening_quick => self.opening_quick = false,
            Order::Toggle => self.show_quick(cx).await,
            Order::Hide => self.hide_quick(cx),
            Order::Reveal(pane) if self.is_quick(pane) => {
                if !is_open {
                    self.show_quick(cx).await;
                }
                for (_, handle) in self.open.iter().filter(|(id, _)| *id == QUICK_WINDOW) {
                    let _ = handle.update(cx, |workspace, window, cx| {
                        workspace.reveal(pane, window, cx);
                    });
                }
            }
            Order::Reveal(_) => {}
            Order::Restart => self.restart(cx).await,
            Order::End => cx.update(|cx| cx.dispatch_action(&crate::gui::QuitAll)),
            Order::Leave => {
                self.save_windows(cx).await;
                // Without it, the version that is ready waits until the sessions have ended.
                if !cx.update(|cx| update::ends_sessions(cx)) {
                    update::hand_off(&self.client, cx).await;
                }
                // After the mux was replaced, as that ends the connection of the icon. In tests, the
                // program is not null-term.
                if !cfg!(test)
                    && !cx.update(|cx| crate::remote::is_remote(cx))
                    && let Err(error) = crate::tray::start()
                {
                    eprintln!("the sessions go on without an icon: {error:#}");
                }
                cx.update(|cx| cx.quit());
            }
        }
    }

    async fn restart(&mut self, cx: &mut AsyncApp) {
        // Without `Restarting`, quitting ends the mux.
        if cx.update(|cx| update::ends_sessions(cx)) {
            cx.update(|cx| cx.restart());
            return;
        }
        self.save_windows(cx).await;
        if !update::hand_off(&self.client, cx).await {
            return;
        }
        cx.update(|cx| {
            cx.set_global(Restarting);
            cx.restart();
        });
    }

    /// Has the next GUI open the windows the same way.
    async fn save_windows(&self, cx: &mut AsyncApp) {
        let windows = self
            .open
            .iter()
            .filter(|(id, _)| *id != QUICK_WINDOW)
            .filter_map(|(_, handle)| {
                let state = handle.update(cx, |workspace, window, cx| workspace.state(window, cx));
                state.ok()
            })
            .collect();
        let (reply, response) = oneshot::channel();
        self.client
            .request(Request::SaveWindows { windows }, move |result| {
                let _ = reply.send(result);
            });
        if let Ok(Err(error)) = response.await {
            eprintln!("the windows will open in other places: {error}");
        }
    }

    async fn show_quick(&mut self, cx: &mut AsyncApp) {
        if !self.quick_tabs.is_empty() {
            let tabs = self.quick_tabs.clone();
            self.open_window(QUICK_WINDOW, tabs, cx).await;
            return;
        }
        // It opens when the mux announces its tab.
        self.opening_quick = true;
        let (reply, response) = oneshot::channel();
        let target = SpawnTarget::NewTab {
            window: Some(QUICK_WINDOW),
        };
        self.client
            .request(spawn_shell(target, None), move |result| {
                let _ = reply.send(result);
            });
        if let Ok(Err(error)) = response.await {
            self.opening_quick = false;
            eprintln!("could not open the quick terminal: {error}");
        }
    }

    fn hide_quick(&mut self, cx: &mut AsyncApp) {
        let quick = self.open.iter().position(|(id, _)| *id == QUICK_WINDOW);
        if let Some(index) = quick {
            let (_, handle) = self.open.remove(index);
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    fn is_open(&self, window: WindowId) -> bool {
        self.open.iter().any(|(id, _)| *id == window)
    }

    fn is_quick(&self, pane: PaneId) -> bool {
        let mut tabs = self.quick_tabs.iter();
        tabs.any(|tab| tab.layout.panes().contains(&pane))
    }

    fn set_quick_tabs(&mut self, tabs: Vec<Tab>, cx: &mut AsyncApp) {
        let has_tabs = !tabs.is_empty();
        self.quick_tabs = tabs;
        cx.update(|cx| cx.global_mut::<Quick>().has_tabs = has_tabs);
    }

    async fn arrange(&mut self, tabs: Vec<Tab>, cx: &mut AsyncApp) {
        let quick_tabs = tabs.iter().filter(|tab| tab.window == QUICK_WINDOW);
        self.set_quick_tabs(quick_tabs.cloned().collect(), cx);
        let shows_quick = self.is_open(QUICK_WINDOW)
            || (!self.quick_tabs.is_empty() && std::mem::take(&mut self.opening_quick));
        let panes: Vec<_> = tabs.iter().flat_map(|tab| tab.layout.panes()).collect();
        self.programs.retain(|pane, _| panes.contains(pane));
        let mut layout: Vec<(WindowId, Vec<Tab>)> = Vec::new();
        let is_empty = tabs.is_empty();
        for tab in tabs {
            if tab.window == QUICK_WINDOW && !shows_quick {
                continue;
            }
            match layout.iter_mut().find(|(id, _)| *id == tab.window) {
                Some((_, tabs)) => tabs.push(tab),
                None => layout.push((tab.window, vec![tab])),
            }
        }
        // The user can have closed a window that had no tabs left.
        self.open
            .retain(|(_, handle)| handle.update(cx, |_, _, _| ()).is_ok());
        // Closing the last tab leaves its window, so that it does not quit.
        if layout.iter().all(|(id, _)| *id == QUICK_WINDOW)
            && let Some(id) = self.window_to_keep(cx)
        {
            layout.push((id, Vec::new()));
        }
        // New windows open before old ones close, because closing the last window quits.
        let (kept, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|(open, _)| layout.iter().any(|(id, _)| id == open));
        self.open = kept;
        for (id, tabs) in layout {
            let handle = self.open.iter().find(|(open, _)| *open == id);
            if let Some((_, handle)) = handle {
                let programs = &self.programs;
                let _ = handle.update(cx, |workspace, window, cx| {
                    workspace.set_tabs(tabs, programs, window, cx);
                });
            } else {
                self.open_window(id, tabs, cx).await;
            }
        }
        // The last program was in the hidden quick terminal, so no closing window quits.
        if is_empty && gone.is_empty() && self.open.is_empty() {
            cx.update(|cx| cx.quit());
        }
        for (_, handle) in gone {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    fn window_to_keep(&self, cx: &mut AsyncApp) -> Option<WindowId> {
        let mut windows = self.open.iter().filter(|(id, _)| *id != QUICK_WINDOW);
        let kept = windows.find(|(_, handle)| {
            let closing = handle.update(cx, |workspace, _, _| workspace.is_closing());
            closing.is_ok_and(|closing| !closing)
        });
        kept.map(|(id, _)| *id)
    }

    /// After a failure, the next layout change tries again.
    async fn open_window(&mut self, id: WindowId, tabs: Vec<Tab>, cx: &mut AsyncApp) {
        let is_quick = id == QUICK_WINDOW;
        let saved = self.saved.iter().position(|saved| saved.id == id);
        let saved = saved.map(|index| self.saved.swap_remove(index));
        let (mut options, titlebar) = if is_quick {
            (cx.update(|cx| quick_options(cx)), Titlebar::Hidden)
        } else {
            // GPUI places later windows next to the active one.
            let first = self.open.is_empty();
            cx.update(|cx| window_options(first, cx))
        };
        if let Some(saved) = &saved {
            cx.update(|cx| restore_place(saved, &mut options, cx));
        }
        let client = self.client.clone();
        let programs = self.programs.clone();
        let build = move |window: &mut Window, cx: &mut App| {
            #[cfg(target_os = "macos")]
            present_without_waiting(window);
            if is_quick {
                window.activate_window();
            }
            #[cfg(target_os = "macos")]
            if titlebar == Titlebar::Hidden && !is_quick {
                window.set_native_titlebar_visibility(false);
            }
            cx.new(|cx| {
                // The setting may have changed while another app was in front.
                #[cfg(target_os = "macos")]
                cx.observe_window_activation(window, |_, _, cx| follow_motion_setting(cx))
                    .detach();
                let mut workspace =
                    Workspace::new(client, id, titlebar, tabs, &programs, window, cx);
                if let Some(saved) = saved {
                    workspace.restore_focus(&saved.focused, window, cx);
                }
                workspace
            })
        };
        #[cfg(target_os = "linux")]
        if let Some((layer, size)) = cx.update(|cx| quick::layer(cx)).filter(|_| is_quick) {
            let layered = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size,
                ))),
                display_id: None,
                kind: WindowKind::LayerShell(layer),
                app_id: options.app_id.clone(),
                titlebar: None,
                ..Default::default()
            };
            // Not every desktop has layers, like GNOME. It gets a normal window below.
            if let Ok(handle) = cx.open_window(layered, build.clone()).await {
                self.open.push((id, handle));
                return;
            }
        }
        match cx.open_window(options, build).await {
            Ok(handle) => self.open.push((id, handle)),
            Err(error) => eprintln!("could not open a window: {error:#}"),
        }
    }
}

fn window_options(first: bool, cx: &App) -> (WindowOptions, Titlebar) {
    let titlebar = terminal_view::appearance(cx).window.titlebar;
    let is_native = titlebar == Titlebar::Native;
    // In the middle of the title bar.
    let buttons = point(px(12.), px((TITLE_BAR_HEIGHT - 14.) / 2.));
    let options = WindowOptions {
        window_bounds: first.then(|| WindowBounds::Windowed(first_bounds(cx))),
        titlebar: Some(TitlebarOptions {
            title: Some("null-term".into()),
            appears_transparent: !is_native,
            traffic_light_position: (titlebar == Titlebar::Integrated).then_some(buttons),
        }),
        app_owns_titlebar_drag: !is_native,
        window_decorations: (!is_native).then_some(WindowDecorations::Client),
        // Linux desktops find the icon by it.
        app_id: Some(notifications::APP_ID.into()),
        ..Default::default()
    };
    (options, titlebar)
}

/// Leaves the options alone if the display is gone.
fn restore_place(saved: &WindowState, options: &mut WindowOptions, cx: &App) {
    let display = saved.display.map(DisplayId::new);
    if display.is_some_and(|id| cx.find_display(id).is_none()) {
        return;
    }
    let [x, y, width, height] = saved.bounds.map(px);
    let bounds = Bounds::new(point(x, y), size(width, height));
    options.display_id = display;
    options.window_bounds = Some(match saved.mode {
        WindowMode::Windowed => WindowBounds::Windowed(bounds),
        WindowMode::Maximized => WindowBounds::Maximized(bounds),
        WindowMode::Fullscreen => WindowBounds::Fullscreen(bounds),
    });
}

fn quick_options(cx: &App) -> WindowOptions {
    let (display, bounds) = quick::bounds(cx).unzip();
    WindowOptions {
        window_bounds: bounds.map(WindowBounds::Windowed),
        display_id: display,
        titlebar: None,
        // X11 never gives the keyboard to a pop-up.
        kind: if cfg!(any(target_os = "macos", windows)) {
            WindowKind::PopUp
        } else {
            WindowKind::Normal
        },
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_decorations: Some(WindowDecorations::Client),
        app_id: Some(notifications::APP_ID.into()),
        ..Default::default()
    }
}

fn first_bounds(cx: &App) -> Bounds<Pixels> {
    let settings = &terminal_view::appearance(cx).window;
    let [width, height] = settings.size.map(px);
    let size = size(width, height);
    let screen = cx.primary_display().map(|screen| screen.bounds().size);
    match (settings.position.map(|offsets| offsets.map(px)), screen) {
        (Some([x, y]), Some(screen)) if x < screen.width && y < screen.height => {
            Bounds::new(point(x, y), size)
        }
        _ => Bounds::centered(None, size, cx),
    }
}
