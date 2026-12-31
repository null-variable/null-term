//! The window's content: the active tab's panes, with the bars and panels around them.

mod bars;
mod closing;
mod files;
mod repos;
mod session_menu;
mod status_menu;

pub use bars::short_path;
pub use closing::after_programs;
pub use files::after_files;
#[cfg(target_os = "macos")]
pub use files::unsaved_window;

use crate::{
    agent_panel::{AgentPanel, LeavePanel, ResumeInTerminal},
    chrome::{RADIUS, Shades, button, card, main_button, text},
    file_panel::{Folder, read_folder},
    file_view::Source as FileSource,
    host_form::{HostForm, HostFormEvent},
    mcp, notifications,
    palette::{Palette, PaletteEvent},
    password,
    permissions::{self, Permissions},
    picture,
    quick::{self, Order},
    remote,
    remote_files::{OpenCopy, RemoteFiles},
    settings::{self, Settings},
    settings_form::SettingsForm,
    settings_screen::{OpenSettingsPage, Page, settings_screen},
    shells::{self, Shell},
    sidebar::{self, Sidebar},
    source_panel::{ResumeSession, SourcePanel, SourceView},
    tabs::{Area, OpenTab, Side, Tabs, dividers, neighbour, places},
    teleport::{self, ServiceKind, Teleport},
    teleport_form::{TeleportForm, TeleportFormEvent},
    theme_editor::ThemeEditor,
    transfers::Transfers,
    update::{self, Status, Update},
    windows::{Program, Programs},
    worktree_form::{WorktreeForm, WorktreeFormEvent},
};
use config::{Appearance, Host, HostKind, Titlebar};
use futures::channel::oneshot;
use gpui::{
    Action, AnyWindowHandle, App, AppContext, Background, ClipboardItem, Context, Decorations,
    DragMoveEvent, Empty, Entity, FocusHandle, Focusable, FontWeight, Hsla, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement, PromptLevel, Render,
    ResizeEdge, Role, StatefulInteractiveElement, Styled, Subscription, Task, Window,
    WindowBackgroundAppearance, WindowBounds, WindowControlArea, actions, div, linear_color_stop,
    linear_gradient, prelude::FluentBuilder, px, relative, rgb,
};
use ipc::Client;
use mux_protocol::{
    AgentState, ChatId, ChatState, Direction, Event, Excerpt, FORWARD_HOST, GridSize, MuxError,
    PairedClient, PaneId, QUICK_WINDOW, RecordingRequest, Request, Response, SpawnTarget, SplitDir,
    Tab, TabId, WindowId, WindowMode, WindowState,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use terminal_view::{AskAgent, SuggestCommands, TerminalView, TextChanged, TextInput};

actions!(
    workspace,
    [
        NewWindow,
        NewTab,
        ChooseShell,
        RenameTab,
        ClosePane,
        SplitRight,
        SplitDown,
        NextTab,
        PreviousTab,
        FocusLeft,
        FocusRight,
        FocusUp,
        FocusDown,
        MoveToNewWindow,
        ToggleBroadcast,
        SelectForBroadcast,
        ChooseBroadcastTag,
        ToggleRecording,
        ChooseRecording,
        ChooseExport,
        ToggleQuickTerminal,
        TogglePalette,
        SelectTheme,
        NextTheme,
        PreviousTheme,
        AddHost,
        AddWorktree,
        NewAgent,
        SendToAgent,
        ToggleSidebar,
        ToggleFilePanel,
        ToggleChanges,
        ToggleCommits,
        ToggleAgentPanel,
        ToggleUsage,
        OpenSettings,
        OpenSettingsFile,
        OpenHelp,
        About
    ]
);

/// Counts from zero.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct ActivateTab(pub usize);

/// Ends the pairing with the agent of this name.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct Unpair(pub String);

/// Shows the sessions of the mux on the host with this name, in an app of their own.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct OpenRemote(pub String);

/// Opens a tab on the host.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct Connect(pub Host);

/// Types the command of a snippet, also in the panes that share their input.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct InsertSnippet(pub String);

/// Types a command from an agent into the pane that it was meant for.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct InsertSuggestion {
    pub pane: PaneId,
    pub command: String,
}

/// Opens a tab that forwards the port over the host, or closes the one that does.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct ToggleForward {
    pub host: Host,
    /// As in the settings.
    pub forward: String,
}

/// Opens a tab on the Teleport node. Asks for the login if there are several.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
pub struct ConnectNode {
    pub node: String,
    pub login: Option<String>,
    /// Shows the sessions that stay on the node instead.
    pub stays: bool,
}

/// Opens a tab for a database or a Kubernetes cluster on Teleport.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
struct OpenService(teleport::Service);

/// What to look for on Teleport.
#[derive(Clone, Copy, PartialEq)]
enum Lookup {
    /// The nodes that the user can ask for access to.
    Access,
    Services,
}

/// Changes to another cluster of the Teleport login.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
struct SwitchCluster(String);

/// Opens a tab with the shell.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
struct OpenShell(Shell);

/// Opens a tab and runs the agent there.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
struct LaunchAgent {
    name: String,
    dir: Option<PathBuf>,
}

/// Opens a tab that plays the recording.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
struct PlayRecording(PathBuf);

/// Broadcasts to the panes of the tab whose hosts have this tag.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
struct BroadcastToTag(String);

#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
struct ExportRecording(PathBuf);

/// Text for an agent.
#[derive(Clone, Copy, PartialEq)]
struct Source {
    from: PaneId,
    what: Excerpt,
}

#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
struct SendTo(Source, Receiver);

/// Like [`SendTo`], but starts the agent first.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = workspace, no_json)]
struct SendToNew(Source, LaunchAgent);

/// Where an agent gets text.
#[derive(Clone, Copy, PartialEq)]
enum Receiver {
    Pane(PaneId),
    /// A conversation in the Agent Panel.
    Chat(ChatId),
}

/// Drags one of the tab's dividers.
struct DividerDrag {
    tab: TabId,
    index: usize,
}

/// How wide the area around a divider that takes the mouse is.
const DIVIDER_GRIP: f32 = 7.;
pub const DEFAULT_TITLE: &str = "null-term";
pub const TITLE_BAR_HEIGHT: f32 = 40.;
const HELP: &str = "https://github.com/null-variable/null-term#readme";
const QUICK_HEADER_HEIGHT: f32 = 28.;
/// How long the programs in a worktree have to end before it is removed.
const END_TIME: Duration = Duration::from_secs(5);
/// How long a new agent has to take text. It may first ask whether to trust the directory.
const AGENT_START_TIME: Duration = Duration::from_secs(60);
/// What the window buttons of macOS take of the title bar.
const MAC_BUTTONS_WIDTH: f32 = 80.;
/// What always stays free in the title bar to drag the window with.
const WINDOW_GRIP: f32 = 40.;
/// Narrower windows open without the sidebar on the right, to leave room for the terminals.
const ROOM_FOR_PANEL: f32 = 1100.;
/// How far from the edges of a window without system decorations the mouse resizes it.
const RESIZE_GRIP: f32 = 5.;
/// Only until the first layout measures the pane.
const INITIAL_SIZE: GridSize = GridSize {
    cols: 80,
    rows: 24,
    cell_px: (8, 16),
};

/// The host name of the pane that forwards the port.
fn forward_name(host: &Host, forward: &str) -> String {
    format!("{FORWARD_HOST}{} {forward}", host.name)
}

/// Asks for the user's shell, in the directory of the pane `cwd_from`.
pub fn spawn_shell(target: SpawnTarget, cwd_from: Option<PaneId>) -> Request {
    Request::SpawnPane {
        target,
        cmd: None,
        cwd: None,
        cwd_from,
        host: None,
        env: Vec::new(),
        size: INITIAL_SIZE,
    }
}

pub struct Workspace {
    /// Its own, for what happens without one at hand.
    handle: AnyWindowHandle,
    client: Arc<Client>,
    id: WindowId,
    /// What the window was opened with.
    titlebar: Titlebar,
    tabs: Tabs,
    panes: HashMap<PaneId, PaneView>,
    broadcast: Option<Broadcast>,
    /// The agent that was last sent something.
    last_agent: Option<Receiver>,
    /// A pane this window opened, whose layout has not arrived yet.
    opening: Option<PaneId>,
    disconnected: bool,
    /// Whether a question about closing is open, which takes the keyboard from the window.
    asking: bool,
    /// Whether the user closed the window, which then goes away with its last tab.
    closing: bool,
    /// Has the keyboard while there are no tabs, so that shortcuts still work.
    no_tabs: FocusHandle,
    palette: Option<Overlay<Palette>>,
    host_form: Option<Overlay<HostForm>>,
    worktree_form: Option<Overlay<WorktreeForm>>,
    teleport_form: Option<Overlay<TeleportForm>>,
    /// Opened from the status bar.
    menu: Option<status_menu::OpenMenu>,
    session_menu: Option<session_menu::SessionMenu>,
    renaming: Option<session_menu::Renaming>,
    /// Whether the update's badge shows its details.
    update_open: bool,
    /// Makes the badge of an update smaller, after the user put it off.
    update_later: bool,
    /// What the window was last told to show behind it.
    backdrop: WindowBackgroundAppearance,
    /// What the user hid of the sidebar on the left.
    sidebar: Sidebar,
    panel: Option<Panel>,
    agent_panel: Entity<AgentPanel>,
    source_panel: Entity<SourcePanel>,
    files: files::Files,
    settings: Option<OpenSettingsScreen>,
    /// For the sidebar, read again when the settings change.
    hosts: Vec<Host>,
    /// Leaves only the hosts and Teleport nodes in the sidebar that match.
    host_search: Entity<TextInput>,
    /// Of the repository that the focused pane is in.
    branch: Option<String>,
    /// For the sidebar.
    repos: Vec<repos::Repo>,
    /// For the File Panel.
    folder: Option<Folder>,
    /// The directory that the user went to in the File Panel, and the one of the pane at the time.
    browsed: Option<(PathBuf, PathBuf)>,
    _folder_search: Task<()>,
    /// Until that one is done.
    finding_folder: bool,
    teleport_search: Option<(Lookup, Task<()>)>,
    /// The File Panels for hosts, by their names.
    remote_files: HashMap<String, Entity<RemoteFiles>>,
    /// The FTP server in the File Panel, until the user goes to another pane than this one.
    ftp: Option<(Host, Option<PaneId>)>,
}

/// What the sidebar on the right shows.
#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Files,
    Agent,
    Source(SourceView),
}

/// Has panes of a tab get what is typed into one of them.
struct Broadcast {
    tab: TabId,
    /// All of the tab, also later ones, if there is no choice.
    chosen: Option<Vec<PaneId>>,
    /// The panes on Teleport nodes and dangerous hosts that the user agreed to. Others there never
    /// take part.
    agreed: Vec<PaneId>,
}

/// Whether the pane only joins a broadcast after a question.
fn asks_to_broadcast(program: &Program, cx: &App) -> bool {
    program.is_teleport() || settings::is_dangerous(program, cx)
}

struct OpenSettingsScreen {
    focus: FocusHandle,
    /// What had the keyboard before.
    previous: Option<FocusHandle>,
    /// The names of all themes, and of the one in use.
    themes: (Vec<String>, String),
    page: Page,
    form: Entity<SettingsForm>,
    editor: Entity<ThemeEditor>,
    /// The paired agents, once the page about MCP asked for them.
    clients: Option<Vec<PairedClient>>,
}

struct Overlay<V> {
    view: Entity<V>,
    /// What had the keyboard before.
    previous: Option<FocusHandle>,
    _events: Subscription,
}

struct PaneView {
    view: Entity<TerminalView>,
    program: Program,
    /// Asked for attention in a hidden tab, which shows a mark until it is opened.
    attention: bool,
    /// What a program on the host wants to copy, until the user answers.
    copy_asked: Option<(Direction, String)>,
    /// The exit code and the milliseconds of the last command, if the shell tells.
    last_command: Option<(Option<i64>, u64)>,
    _focus: Subscription,
}

/// Whether there is no other window, besides the quick terminal.
fn is_last(window: &Window, cx: &App) -> bool {
    let own = window.window_handle();
    let mut others = cx.windows().into_iter().filter(|other| *other != own);
    !others.any(|other| {
        let other = other.downcast::<Workspace>();
        other.is_some_and(|other| other.read(cx).is_ok_and(|other| other.id != QUICK_WINDOW))
    })
}

impl Workspace {
    pub fn new(
        client: Arc<Client>,
        id: WindowId,
        titlebar: Titlebar,
        tabs: Vec<Tab>,
        programs: &Programs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_window_appearance(window, |_, _, cx| settings::apply(cx))
            .detach();
        cx.observe_global_in::<Settings>(window, |this, window, cx| {
            this.apply_looks(cx);
            this.show_title(window, cx);
            this.hosts = settings::hosts(cx);
            let hosts = &this.hosts;
            this.ftp.take_if(|(host, _)| !hosts.contains(host));
            this.find_remote_files(cx);
            if let Some(screen) = &mut this.settings {
                screen.themes = settings::themes(cx);
            }
        })
        .detach();
        cx.observe_global::<Update>(|_, cx| cx.notify()).detach();
        cx.observe_global::<Permissions>(|_, cx| cx.notify())
            .detach();
        cx.observe_global::<Transfers>(|_, cx| cx.notify()).detach();
        cx.observe_global::<Teleport>(|this, cx| {
            this.find_remote_files(cx);
            cx.notify();
        })
        .detach();
        if id == QUICK_WINDOW {
            cx.observe_window_activation(window, |this, window, cx| {
                let left = !window.is_window_active() && !this.asking;
                if left && settings::quick_terminal(cx).auto_hide {
                    quick::order(Order::Hide, cx);
                }
            })
            .detach();
        }
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| this.should_close(window, cx))
                .unwrap_or(true)
        });
        let has_room = window.viewport_size().width >= px(ROOM_FOR_PANEL);
        let source_panel = cx.new(|_| SourcePanel::new());
        cx.subscribe_in(
            &source_panel,
            window,
            |this, _, session: &ResumeSession, window, cx| {
                this.run_in(Some(session.dir.clone()), &session.command, window, cx)
                    .detach();
            },
        )
        .detach();
        cx.subscribe_in(
            &source_panel,
            window,
            |this, _, source: &FileSource, window, cx| {
                this.open_file(source.clone(), window, cx);
            },
        )
        .detach();
        let agent_panel = cx.new(|cx| AgentPanel::new(client.clone(), cx));
        cx.subscribe_in(
            &agent_panel,
            window,
            |this, panel, _: &LeavePanel, window, cx| {
                // Something else may have the keyboard by now.
                if panel.read(cx).is_typing(window, cx) {
                    this.show_active(window, cx);
                }
            },
        )
        .detach();
        cx.subscribe_in(
            &agent_panel,
            window,
            |this, _, resumed: &ResumeInTerminal, window, cx| {
                this.run_in(Some(resumed.root.clone()), &resumed.command, window, cx)
                    .detach();
            },
        )
        .detach();
        let host_search = cx.new(|cx| TextInput::new("Search hosts", cx));
        cx.subscribe(&host_search, |_, _, _: &TextChanged, cx| cx.notify())
            .detach();
        let mut this = Self {
            handle: window.window_handle(),
            client,
            id,
            titlebar,
            tabs: Tabs::default(),
            panes: HashMap::new(),
            opening: None,
            disconnected: false,
            asking: false,
            closing: false,
            no_tabs: cx.focus_handle(),
            palette: None,
            host_form: None,
            worktree_form: None,
            teleport_form: None,
            broadcast: None,
            last_agent: None,
            menu: None,
            session_menu: None,
            renaming: None,
            update_open: false,
            update_later: false,
            backdrop: WindowBackgroundAppearance::Opaque,
            sidebar: sidebar::last(cx),
            panel: (has_room && id != QUICK_WINDOW).then_some(Panel::Files),
            agent_panel,
            source_panel,
            files: files::Files::default(),
            settings: None,
            hosts: settings::hosts(cx),
            host_search,
            branch: None,
            repos: Vec::new(),
            folder: None,
            browsed: None,
            _folder_search: Task::ready(()),
            finding_folder: false,
            teleport_search: None,
            remote_files: HashMap::new(),
            ftp: None,
        };
        this.set_tabs(tabs, programs, window, cx);
        this
    }

    /// Takes every window's events. `None` means the connection is gone.
    pub fn handle_event(
        &mut self,
        event: &Option<Event>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            // The mux stays quiet about a hidden pane until its frame is fetched, on showing it.
            Some(Event::PaneDirty { pane }) => {
                let visible = self
                    .tabs
                    .active()
                    .is_some_and(|tab| tab.layout.panes().contains(pane));
                if visible {
                    self.fetch_frame(*pane, window, cx);
                }
            }
            Some(Event::TitleChanged { pane, title }) => {
                if let Some(pane) = self.panes.get_mut(pane) {
                    pane.program.title = title.clone();
                    self.show_title(window, cx);
                    cx.notify();
                }
            }
            Some(Event::ProcessChanged { pane: id, name }) => {
                if let Some(pane) = self.panes.get_mut(id) {
                    let has_ended = pane.program.name == "tsh" && name != "tsh";
                    pane.program.name = name.clone();
                    if has_ended {
                        teleport::refresh(cx);
                        if let Some(broadcast) = &mut self.broadcast {
                            broadcast.agreed.retain(|agreed| agreed != id);
                        }
                    }
                    self.apply_looks(cx);
                    self.show_title(window, cx);
                    cx.notify();
                }
            }
            Some(Event::CwdChanged { pane, cwd }) => {
                if let Some(pane) = self.panes.get_mut(pane) {
                    pane.program.cwd = Some(cwd.clone());
                    self.find_folder(cx);
                    self.apply_looks(cx);
                    self.show_title(window, cx);
                    cx.notify();
                }
            }
            // Arrives before the pane does, so `set_tabs` gets it with the programs.
            Some(Event::HostChanged { .. }) => {}
            Some(Event::SshChanged { pane, ssh }) => {
                if let Some(pane) = self.panes.get_mut(pane) {
                    pane.program.ssh = ssh.clone();
                    // It was about another host.
                    pane.copy_asked = None;
                    self.find_folder(cx);
                    cx.notify();
                }
            }
            Some(Event::EncodingChanged { pane, encoding }) => {
                if let Some(pane) = self.panes.get_mut(pane) {
                    pane.program.encoding = encoding.clone();
                    cx.notify();
                }
            }
            Some(Event::RecordingChanged { pane, file }) => {
                if let Some(pane) = self.panes.get_mut(pane) {
                    pane.program.recording = file.clone();
                    cx.notify();
                }
            }
            Some(Event::AgentChanged { pane: id, agent }) => {
                if let Some(pane) = self.panes.get_mut(id) {
                    pane.program.agent = agent.clone();
                    cx.notify();
                }
                let state = agent.as_ref().map(|agent| agent.state);
                if !matches!(state, None | Some(AgentState::Idle | AgentState::Running)) {
                    self.ask_attention(*id, cx);
                }
            }
            Some(Event::Bell { pane }) => {
                if self.panes.contains_key(pane) {
                    window.play_system_bell();
                    self.ask_attention(*pane, cx);
                }
            }
            Some(Event::CopyAsked {
                pane: id,
                direction,
                path,
            }) => {
                // Files of this computer need no copying.
                let pane = self.panes.get_mut(id);
                let is_remote = remote::is_remote(cx);
                if let Some(pane) = pane.filter(|pane| is_remote || pane.program.is_on_host()) {
                    pane.copy_asked = Some((*direction, path.clone()));
                    self.ask_attention(*id, cx);
                    cx.notify();
                }
            }
            Some(Event::Notify { pane, .. } | Event::Disconnected { pane, .. }) => {
                self.ask_attention(*pane, cx);
            }
            Some(Event::PermissionRequested(request)) => {
                if let Some(pane) = request.pane {
                    self.ask_attention(pane, cx);
                }
            }
            // `Permissions`, `Transfers` and `Chats` have them.
            Some(
                Event::PermissionResolved { .. }
                | Event::TransferChanged(_)
                | Event::ChatChanged { .. },
            ) => {}
            // Does not ask for attention, as every command would mark its tab.
            Some(Event::CommandFinished {
                pane,
                exit_code,
                duration_ms,
                ..
            }) => {
                if let Some(pane) = self.panes.get_mut(pane) {
                    pane.last_command = Some((*exit_code, *duration_ms));
                    // The command may have switched to another one.
                    self.find_folder(cx);
                    cx.notify();
                }
            }
            Some(Event::ClipboardStore { pane, text }) => {
                if self.panes.contains_key(pane) {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                }
            }
            // Layouts arrive through `set_tabs`, also after a pane exits.
            Some(
                Event::LayoutChanged { .. }
                | Event::Exited { .. }
                | Event::QuickToggled
                | Event::GuiAttached,
            ) => {}
            None => {
                self.disconnected = true;
                cx.notify();
            }
        }
        if let Some(event) = event
            && let Some(pane) = event.pane().and_then(|pane| self.panes.get(&pane))
        {
            let title = Some(pane.program.title.as_str()).filter(|title| !title.is_empty());
            let folder = pane.program.cwd.as_deref();
            notifications::show(event, title.unwrap_or(DEFAULT_TITLE), folder, cx);
        }
    }

    fn ask_attention(&mut self, pane: PaneId, cx: &mut Context<Self>) {
        let mut shown = self.tabs.active().into_iter();
        let is_shown = shown.any(|tab| tab.layout.panes().contains(&pane));
        if let Some(pane) = self.panes.get_mut(&pane).filter(|_| !is_shown) {
            pane.attention = true;
            cx.notify();
        }
    }

    /// Brings a pane to the front. Returns false if it is not in this window.
    pub fn reveal(&mut self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let found = self.tabs.focus(pane);
        if found {
            self.leave_file(cx);
            self.show_active(window, cx);
            window.activate_window();
        }
        found
    }

    /// What the next GUI needs to open this window the same way.
    pub fn state(&self, window: &Window, cx: &App) -> WindowState {
        let (mode, bounds) = match window.window_bounds() {
            WindowBounds::Windowed(bounds) => (WindowMode::Windowed, bounds),
            WindowBounds::Maximized(bounds) => (WindowMode::Maximized, bounds),
            WindowBounds::Fullscreen(bounds) => (WindowMode::Fullscreen, bounds),
        };
        let (origin, size) = (bounds.origin, bounds.size);
        WindowState {
            id: self.id,
            display: window.display(cx).map(|display| display.id().into()),
            mode,
            bounds: [origin.x, origin.y, size.width, size.height].map(f32::from),
            focused: self.tabs.focused(),
        }
    }

    /// Focuses what `state` found focused. Panes that are gone are skipped.
    pub fn restore_focus(
        &mut self,
        focused: &[PaneId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for pane in focused {
            self.tabs.focus(*pane);
        }
        self.show_active(window, cx);
    }

    /// Takes over this window's tabs. `programs` tells about the panes that are new to it.
    pub fn set_tabs(
        &mut self,
        tabs: Vec<Tab>,
        programs: &Programs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open: Vec<_> = tabs.iter().flat_map(|tab| tab.layout.panes()).collect();
        self.panes.retain(|pane, _| open.contains(pane));
        for pane in open {
            if !self.panes.contains_key(&pane) {
                let program = programs.get(&pane).cloned().unwrap_or_default();
                self.add_view(pane, program, window, cx);
            }
        }
        self.tabs.update(tabs);
        self.broadcast = self.broadcast.take().and_then(|mut broadcast| {
            let mut tabs = self.tabs.list().iter();
            let open = tabs.find(|tab| tab.id == broadcast.tab)?.layout.panes();
            if let Some(chosen) = &mut broadcast.chosen {
                chosen.retain(|pane| open.contains(pane));
            }
            let is_empty = broadcast.chosen.as_ref().is_some_and(Vec::is_empty);
            (!is_empty).then_some(broadcast)
        });
        if let Some(pane) = self.opening
            && self.tabs.focus(pane)
        {
            self.opening = None;
            self.leave_file(cx);
        }
        self.show_active(window, cx);
    }

    fn add_view(
        &mut self,
        pane: PaneId,
        program: Program,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let client = self.client.clone();
        let view = cx.new(|cx| TerminalView::new(client, pane, window, cx));
        // Clicking a pane focuses it without going through `show_active`.
        let focus = cx.on_focus_in(&view.focus_handle(cx), window, move |this, window, cx| {
            this.leave_file(cx);
            this.tabs.focus(pane);
            this.find_folder(cx);
            this.apply_looks(cx);
            this.show_title(window, cx);
            cx.notify();
        });
        let view = PaneView {
            view,
            program,
            attention: false,
            copy_asked: None,
            last_command: None,
            _focus: focus,
        };
        self.panes.insert(pane, view);
    }

    /// Call when something that the rules for the appearance look at may have changed.
    fn apply_looks(&self, cx: &mut Context<Self>) {
        for tab in self.tabs.list() {
            let targets = self.broadcast_targets(tab, cx);
            for id in tab.layout.panes() {
                if let Some(pane) = self.panes.get(&id) {
                    let look = settings::look(id == tab.focused, &pane.program, cx);
                    let danger = settings::is_dangerous(&pane.program, cx);
                    pane.view.update(cx, |view, cx| {
                        view.set_look(look, cx);
                        view.set_danger(danger);
                        // Nothing goes from a pane that takes no part to the others either.
                        let peers = targets.iter().filter(|_| targets.contains(&id));
                        let peers = peers.filter(|peer| **peer != id);
                        let peers = peers.filter_map(|peer| self.panes.get(peer));
                        view.set_peers(peers.map(|peer| peer.view.downgrade()).collect());
                    });
                }
            }
        }
    }

    /// The panes that share their input.
    fn broadcast_targets(&self, tab: &OpenTab, cx: &App) -> Vec<PaneId> {
        let broadcast = self.broadcast.as_ref();
        let Some(broadcast) = broadcast.filter(|broadcast| broadcast.tab == tab.id) else {
            return Vec::new();
        };
        let chosen = broadcast.chosen.as_ref();
        let is_target = |id: &PaneId| {
            let is_chosen = chosen.is_none_or(|chosen| chosen.contains(id));
            let pane = self.panes.get(id).filter(|_| is_chosen);
            pane.is_some_and(|pane| {
                let is_agreed =
                    !asks_to_broadcast(&pane.program, cx) || broadcast.agreed.contains(id);
                is_agreed && !pane.program.is_forward()
            })
        };
        tab.layout.panes().into_iter().filter(is_target).collect()
    }

    fn toggle_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.focused_pane() else {
            return;
        };
        let program = self.panes.get(&pane).map(|pane| &pane.program);
        let is_recorded = program.is_some_and(|program| program.recording.is_some());
        let request = if is_recorded {
            RecordingRequest::Stop { pane }
        } else {
            RecordingRequest::Start { pane }
        };
        let (reply, response) = oneshot::channel();
        self.client
            .request(Request::Recording(request), move |result| {
                let _ = reply.send(result);
            });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Err(error)) = response.await else {
                return;
            };
            let _ = this.update_in(cx, |_, window, cx| {
                let title = "Could not record the pane";
                let detail = error.to_string();
                drop(window.prompt(PromptLevel::Warning, title, Some(&detail), &["OK"], cx));
            });
        })
        .detach();
    }

    fn choose_recording(
        &mut self,
        prompt: &'static str,
        action: fn(PathBuf) -> Box<dyn Action>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let files = ipc::socket_path().and_then(|socket| mux::recordings(&socket));
        let files = files.unwrap_or_else(|error| {
            eprintln!("could not list the recordings: {error}");
            Vec::new()
        });
        let choices = files.into_iter().map(|(ended, file)| {
            let ended = ended.to_zoned_datetime(jiff::tz::TimeZone::system());
            let title = ended.strftime("%b %-d, %Y %H:%M:%S").to_string();
            (title, action(file))
        });
        let choices = choices.collect();
        self.open_palette(
            |cx| Palette::choose(prompt, "Recordings", choices, cx),
            window,
            cx,
        );
    }

    fn export_recording(&mut self, file: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let file = file.to_owned();
        let name = file.file_name().map(|name| name.to_string_lossy());
        let home = std::env::home_dir().unwrap_or_default();
        let chosen = cx.prompt_for_new_path(&home, name.as_deref());
        cx.spawn_in(window, async move |this, cx| {
            let Ok(chosen) = chosen.await else { return };
            let result = match chosen {
                Ok(None) => return,
                Ok(Some(to)) => {
                    let export = async move { mux::export_recording(&file, &to) };
                    let exported = cx.background_executor().spawn(export).await;
                    exported.map_err(|error| error.to_string())
                }
                Err(error) => Err(format!("{error:#}")),
            };
            let _ = this.update_in(cx, |_, window, cx| {
                let (level, title, detail) = match &result {
                    Ok(()) => (
                        PromptLevel::Info,
                        "The recording is exported",
                        "Known kinds of secrets are masked. Watch it once before you share it.",
                    ),
                    Err(error) => (
                        PromptLevel::Warning,
                        "Could not export the recording",
                        error.as_str(),
                    ),
                };
                drop(window.prompt(level, title, Some(detail), &["OK"], cx));
            });
        })
        .detach();
    }

    fn play_recording(&mut self, file: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let program = match std::env::current_exe() {
            Ok(program) => program.to_string_lossy().into_owned(),
            Err(error) => {
                eprintln!("could not find the path of null-term: {error}");
                return;
            }
        };
        let mut cmd = vec![program, "play".into(), file.to_string_lossy().into_owned()];
        if cfg!(windows) {
            // A program without a console of its own only gets that of the one that starts it.
            let start = ["cmd.exe", "/c", "start", "", "/b", "/wait"];
            cmd.splice(0..0, start.map(String::from));
        }
        let target = SpawnTarget::NewTab {
            window: Some(self.id),
        };
        let request = Request::SpawnPane {
            target,
            cmd: Some(cmd),
            cwd: None,
            cwd_from: None,
            host: None,
            env: Vec::new(),
            size: INITIAL_SIZE,
        };
        self.spawn(request, None, window, cx);
    }

    fn toggle_broadcast(&mut self, cx: &mut Context<Self>) {
        let active = self.tabs.active().map(|tab| tab.id);
        let old = self.broadcast.take().map(|broadcast| broadcast.tab);
        let tab = active.filter(|_| old != active);
        self.broadcast = tab.map(|tab| Broadcast {
            tab,
            chosen: None,
            agreed: Vec::new(),
        });
        self.apply_looks(cx);
        cx.notify();
    }

    /// Takes the focused pane out of the broadcast, or adds it.
    fn select_for_broadcast(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.active() else {
            return;
        };
        let (id, focused) = (tab.id, tab.focused);
        let program = self.panes.get(&focused).map(|pane| &pane.program);
        let Some(program) = program.filter(|program| !program.is_forward()) else {
            return;
        };
        let is_in = self.broadcast_targets(tab, cx).contains(&focused);
        if is_in || !asks_to_broadcast(program, cx) {
            self.change_broadcast(id, focused, cx);
            return;
        }
        let (title, detail) = if settings::is_dangerous(program, cx) {
            (
                "Broadcast to a dangerous host?",
                "What you type in the other panes goes to this host too. Pastes do not.",
            )
        } else {
            (
                "Broadcast to a Teleport node?",
                "What you type in the other panes goes to this node too.",
            )
        };
        self.asking = true;
        let answer = window.prompt(
            PromptLevel::Warning,
            title,
            Some(detail),
            &["Add", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.asking = false;
                if answer == Ok(0) {
                    this.change_broadcast(id, focused, cx);
                }
            });
        })
        .detach();
    }

    /// The panes of the tab that a broadcast by tag may reach, with the tags of their hosts.
    fn tagged_panes(&self, cx: &App) -> Vec<(PaneId, Vec<String>)> {
        let panes = self.tabs.active().map(|tab| tab.layout.panes());
        let tagged = panes.into_iter().flatten().filter_map(|id| {
            let program = &self.panes.get(&id)?.program;
            let is_open = !program.is_forward() && !asks_to_broadcast(program, cx);
            is_open.then(|| (id, settings::host_tags(program, cx).to_vec()))
        });
        tagged.collect()
    }

    fn choose_broadcast_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tagged = self.tagged_panes(cx).into_iter();
        let tags: std::collections::BTreeSet<_> = tagged.flat_map(|(_, tags)| tags).collect();
        let choices = tags.into_iter().map(|tag| {
            let action: Box<dyn Action> = Box::new(BroadcastToTag(tag.clone()));
            (tag, action)
        });
        let choices = choices.collect();
        self.open_palette(
            |cx| Palette::choose("Broadcast to hosts with a tag", "Tags in Tab", choices, cx),
            window,
            cx,
        );
    }

    fn broadcast_to_tag(&mut self, tag: &String, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.active().map(|tab| tab.id) else {
            return;
        };
        let tagged = self.tagged_panes(cx).into_iter();
        let chosen: Vec<_> = tagged
            .filter(|(_, tags)| tags.contains(tag))
            .map(|(id, _)| id)
            .collect();
        self.broadcast = (!chosen.is_empty()).then_some(Broadcast {
            tab,
            chosen: Some(chosen),
            agreed: Vec::new(),
        });
        self.apply_looks(cx);
        cx.notify();
    }

    /// Takes the pane out of the broadcast in its tab, or adds it.
    fn change_broadcast(&mut self, id: TabId, pane: PaneId, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.list().iter().find(|tab| tab.id == id) else {
            return;
        };
        let mut chosen = self.broadcast_targets(tab, cx);
        let old = self.broadcast.take().filter(|old| old.tab == id);
        let mut agreed = old.map(|old| old.agreed).unwrap_or_default();
        agreed.retain(|agreed| *agreed != pane);
        match chosen.iter().position(|chosen| *chosen == pane) {
            Some(index) => drop(chosen.remove(index)),
            None => {
                chosen.push(pane);
                let program = self.panes.get(&pane).map(|pane| &pane.program);
                if program.is_some_and(|program| asks_to_broadcast(program, cx)) {
                    agreed.push(pane);
                }
            }
        }
        self.broadcast = (!chosen.is_empty()).then_some(Broadcast {
            tab: id,
            chosen: Some(chosen),
            agreed,
        });
        self.apply_looks(cx);
        cx.notify();
    }

    /// Call after the active tab or its focused pane may have changed.
    fn show_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_looks(cx);
        if let Some(tab) = self.tabs.active() {
            for pane in tab.layout.panes() {
                self.fetch_frame(pane, window, cx);
                if let Some(pane) = self.panes.get_mut(&pane) {
                    pane.attention = false;
                }
            }
            if self.files.shown().is_some() {
                self.focus_file(window, cx);
            } else if let Some(pane) = self.panes.get(&tab.focused) {
                let focus = pane.view.focus_handle(cx);
                // The palette, the settings or the pane's find bar may have the keyboard.
                if !self.is_covered() && !focus.contains_focused(window, cx) {
                    window.focus(&focus, cx);
                }
            }
        } else if self.files.shown().is_some() {
            self.focus_file(window, cx);
        } else if !self.is_covered() {
            window.focus(&self.no_tabs, cx);
        }
        self.find_folder(cx);
        self.show_title(window, cx);
        cx.notify();
    }

    /// Call when the focused pane or the directory of any pane may have changed.
    fn find_folder(&mut self, cx: &mut Context<Self>) {
        self.find_remote_files(cx);
        let pane = self.focused_pane().and_then(|pane| self.panes.get(&pane));
        // The directory of a host is not one of this computer.
        let program = pane.map(|pane| &pane.program);
        let is_remote = remote::is_remote(cx);
        let program = program.filter(|program| program.host.is_none() && !is_remote);
        let dir = program.and_then(|program| program.cwd.clone());
        // While `ssh` runs, the directory may be one of the host.
        let local = program.filter(|program| program.ssh.is_empty());
        let local = local.and_then(|program| program.cwd.clone());
        let browsed = self.browsed.as_ref();
        let browsed = browsed.filter(|(_, from)| Some(from) == dir.as_ref());
        let browsed = browsed.map(|(to, _)| to.clone());
        let has_files = self.panel == Some(Panel::Files);
        let panes = self.tabs.list().iter().flat_map(|tab| tab.layout.panes());
        let dirs = panes.filter_map(|id| {
            let program = &self.panes.get(&id)?.program;
            let is_local = program.host.is_none() && program.ssh.is_empty() && !is_remote;
            Some((id, program.cwd.clone().filter(|_| is_local)?))
        });
        let dirs = dirs.collect();
        let focused = move || {
            let dir = dir?;
            let browsed = browsed.filter(|_| has_files);
            let folder = browsed.and_then(|browsed| read_folder(&browsed));
            let folder = folder.or_else(|| has_files.then(|| read_folder(&dir))?);
            Some((agent::worktree::branch(&dir), folder))
        };
        let agent_root = move || {
            let dir = local.filter(|dir| dir.is_dir())?;
            Some(agent::worktree::root(&dir).unwrap_or(&dir).to_owned())
        };
        let search = async move {
            let focused = focused().unwrap_or_default();
            (repos::find(dirs), focused, agent_root())
        };
        let search = cx.background_executor().spawn(search);
        let has_told = !self.waits_for_folder();
        self.finding_folder = true;
        self._folder_search = cx.spawn(async move |this, cx| {
            let (repos, (branch, folder), agent_root) = search.await;
            let _ = this.update(cx, |this, cx| {
                this.finding_folder = false;
                if folder.is_none() && this.panel == Some(Panel::Files) {
                    // The panel said that it is loading.
                    cx.notify();
                }
                this.source_panel
                    .update(cx, |panel, cx| panel.set_root(agent_root.clone(), cx));
                this.agent_panel
                    .update(cx, |panel, cx| panel.set_root(agent_root, has_told, cx));
                if this.branch != branch || this.folder != folder || this.repos != repos {
                    this.repos = repos;
                    this.branch = branch;
                    this.folder = folder;
                    cx.notify();
                }
            });
        });
    }

    /// Whether the focused pane is on this computer, but its shell has not told the directory. That
    /// comes with the first prompt, and never from a program without a shell.
    fn waits_for_folder(&self) -> bool {
        let pane = self.focused_pane().and_then(|pane| self.panes.get(&pane));
        pane.is_some_and(|pane| pane.program.host.is_none() && pane.program.cwd.is_none())
    }

    /// Why the File Panel has nothing to show.
    fn no_folder(&self) -> &'static str {
        if self.finding_folder {
            "Loading…"
        } else if self.waits_for_folder() {
            "This session has not told its folder yet."
        } else {
            "The folder of this session cannot be shown."
        }
    }

    /// The FTP server that the user opened, or else the host that the focused pane is on, also if
    /// the user typed `ssh` there.
    fn remote_host(&self, cx: &App) -> Option<Host> {
        if let Some((host, pane)) = &self.ftp
            && *pane == self.focused_pane()
        {
            return Some(host.clone());
        }
        let program = &self.panes.get(&self.focused_pane()?)?.program;
        if remote::is_remote(cx) {
            return self.host_from_there(remote::host(cx)?, program);
        }
        if let Some(name) = program.teleport_host() {
            return cx.try_global::<Teleport>()?.host(name);
        }
        let args = program.ssh.first();
        let typed = args.and_then(|args| Host::of_ssh(args, program.cwd.as_deref()));
        let first = if let Some(name) = &program.host {
            self.hosts.iter().find(|host| host.name == *name).cloned()?
        } else {
            let typed = typed.clone()?;
            let known = self.hosts.iter().find(|host| host.is_same_place(&typed));
            known.cloned().unwrap_or(typed)
        };
        // One that only runs a command leads nowhere.
        let hops = program.ssh.iter().skip(1);
        let hops: Vec<_> = hops.map_while(|args| Host::of_ssh(args, None)).collect();
        if hops.is_empty() {
            return Some(first);
        }
        let typed = typed.unwrap_or_else(|| first.clone());
        Some(first.through(&typed, &hops))
    }

    /// The host that a pane of another machine is on: that machine, or where its `ssh` leads.
    fn host_from_there(&self, there: Host, program: &Program) -> Option<Host> {
        let mut args = program.ssh.iter();
        let first = if let Some(name) = &program.host {
            args.next();
            let known = self.hosts.iter().find(|host| host.name == *name)?;
            // The keychain is not there.
            Some(Host {
                save_password: false,
                ..known.clone()
            })
        } else {
            let args = args.next();
            args.and_then(|args| Host::of_ssh(args, program.cwd.as_deref()))
        };
        let Some(first) = first else {
            return Some(there);
        };
        let hops = args.map_while(|args| Host::of_ssh(args, None));
        let hops: Vec<_> = std::iter::once(first).chain(hops).collect();
        Some(there.clone().through(&there, &hops))
    }

    /// Has a File Panel ready for the host of the focused pane, which connects along with `ssh`.
    fn find_remote_files(&mut self, cx: &mut Context<Self>) {
        if self.panel != Some(Panel::Files) {
            return;
        }
        let Some(host) = self.remote_host(cx) else {
            return;
        };
        let pane = self.focused_pane().and_then(|pane| self.panes.get(&pane));
        let Some(program) = pane.map(|pane| &pane.program) else {
            return;
        };
        let is_ftp = host.kind == HostKind::Ftp;
        let is_remote = remote::is_remote(cx);
        let runs_ssh = is_remote || !program.ssh.is_empty() || program.teleport_host().is_some();
        // Where a typed `ssh` runs is a directory of this computer.
        let cwd = program.cwd.clone();
        let is_there = is_remote || program.host.is_some();
        let cwd = cwd.filter(|_| is_there && host.sftp_command.is_none() && !is_ftp);
        let old = self.remote_files.get(&host.name);
        let old = old.filter(|old| *old.read(cx).host() == host).cloned();
        let files = old.unwrap_or_else(|| {
            let client = remote::files(cx).unwrap_or_else(|| self.client.clone());
            let name = host.name.clone();
            let files = cx.new(|cx| RemoteFiles::new(client, host, cwd.as_deref(), cx));
            cx.subscribe(&files, |this, files, copy: &OpenCopy, cx| {
                let source = FileSource::Remote {
                    host: files.read(cx).host().name.clone(),
                    path: copy.path.clone(),
                    local: copy.local.clone(),
                };
                let (handle, this) = (this.handle, cx.weak_entity());
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        this.update(cx, |this, cx| {
                            this.open_file_of(source, Some(files), window, cx);
                        })
                    });
                });
            })
            .detach();
            self.remote_files.insert(name, files.clone());
            cx.notify();
            files
        });
        if runs_ssh && !is_ftp {
            files.update(cx, RemoteFiles::follow);
        }
        if let Some(cwd) = cwd.filter(|_| is_remote) {
            files.update(cx, |files, cx| files.go_to(&cwd, cx));
        }
    }

    /// Shows a directory in the File Panel, until the pane goes to another one.
    pub fn browse(&mut self, to: PathBuf, cx: &mut Context<Self>) {
        let pane = self.focused_pane().and_then(|pane| self.panes.get(&pane));
        if let Some(from) = pane.and_then(|pane| pane.program.cwd.clone()) {
            self.browsed = Some((to, from));
            self.find_folder(cx);
        }
    }

    fn answer_copy(
        &mut self,
        pane: PaneId,
        is_allowed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asked = self.panes.get_mut(&pane);
        let Some((direction, path)) = asked.and_then(|pane| pane.copy_asked.take()) else {
            return;
        };
        cx.notify();
        if !is_allowed {
            return;
        }
        self.tabs.focus(pane);
        self.show_active(window, cx);
        self.show_panel(Some(Panel::Files), cx);
        let host = self.remote_host(cx);
        let files = host.and_then(|host| self.remote_files.get(&host.name).cloned());
        if let Some(files) = files {
            files.update(cx, |files, cx| files.copy_asked(direction, path, cx));
        }
    }

    /// Only the mouse answers, so that nobody allows something by typing on.
    fn copy_card(
        &self,
        id: PaneId,
        shades: &Shades,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let (direction, path) = self.panes.get(&id)?.copy_asked.as_ref()?;
        let (about, allow) = match direction {
            Direction::Download => (
                "A program on the host wants to send you this file.",
                "Save As…",
            ),
            Direction::Upload => (
                "A program on the host asks for files of yours, for this folder there.",
                "Choose Files…",
            ),
        };
        let allow = main_button("copy-allow", allow, shades)
            .debug_selector(|| "copy-allow".into())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.answer_copy(id, true, window, cx);
            }));
        let deny = button("copy-deny", "Deny", shades)
            .debug_selector(|| "copy-deny".into())
            .on_click(cx.listener(move |this, _, window, cx| {
                this.answer_copy(id, false, window, cx);
            }));
        let card = card(shades)
            .w_full()
            .max_w(px(460.))
            .occlude()
            .gap(px(8.))
            .child(text(12., shades.muted, about))
            .child(text(12., shades.foreground, path.clone()).whitespace_normal())
            .child(div().flex().gap(px(8.)).child(allow).child(deny));
        let place = div().absolute().left_0().right_0().bottom_0().p(px(12.));
        Some(place.flex().justify_center().child(card))
    }

    fn toggle_panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        self.show_panel((self.panel != Some(panel)).then_some(panel), cx);
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.hidden = !self.sidebar.hidden;
        sidebar::keep(&self.sidebar, cx);
        self.leave_hidden_search(window, cx);
        cx.notify();
    }

    /// The search field would keep the keyboard while nobody sees it, and shortcuts would not work.
    fn leave_hidden_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_hidden = self.sidebar.hidden || self.sidebar.folded.contains("Hosts");
        let search = self.host_search.read(cx).focus_handle(cx);
        if is_hidden && search.is_focused(window) {
            self.show_active(window, cx);
        }
    }

    fn show_panel(&mut self, panel: Option<Panel>, cx: &mut Context<Self>) {
        self.panel = panel;
        if panel != Some(Panel::Agent) {
            self.agent_panel.update(cx, |_, cx| cx.emit(LeavePanel));
        }
        self.show_source(cx);
        self.ftp = None;
        self.find_folder(cx);
        cx.notify();
    }

    /// Has the panel for the source know whether it is in view.
    fn show_source(&mut self, cx: &mut Context<Self>) {
        let view = match self.panel {
            Some(Panel::Source(view)) => Some(view),
            _ => None,
        };
        self.source_panel
            .update(cx, |panel, cx| panel.show(view, cx));
    }

    /// Shows the files of an FTP server, which has no terminal.
    fn open_ftp(&mut self, to: &Host, window: &mut Window, cx: &mut Context<Self>) {
        self.panel = Some(Panel::Files);
        self.show_source(cx);
        self.ftp = Some((to.clone(), self.focused_pane()));
        self.find_folder(cx);
        if let Some(files) = self.remote_files.get(&to.name).cloned() {
            files.update(cx, |files, cx| {
                if !files.is_connected() {
                    files.start(window, cx);
                }
            });
        }
        cx.notify();
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_some() {
            return;
        }
        let focus = cx.focus_handle();
        let previous = window.focused(cx);
        window.focus(&focus, cx);
        let form = cx.new(|cx| SettingsForm::new(focus.clone(), window, cx));
        self.settings = Some(OpenSettingsScreen {
            focus,
            page: Page::General,
            form,
            previous,
            themes: settings::themes(cx),
            editor: cx.new(ThemeEditor::new),
            clients: None,
        });
        cx.notify();
    }

    fn show_settings_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let Some(screen) = &mut self.settings else {
            return;
        };
        // What could not be saved is still there to fix.
        if !screen.form.update(cx, |form, cx| form.save_all(cx)) {
            return;
        }
        screen.page = page;
        screen
            .form
            .update(cx, |form, cx| form.show(page, window, cx));
        window.focus(&screen.focus, cx);
        if page == Page::Mcp {
            self.show_clients(cx);
        }
        cx.notify();
    }

    /// Reads the list of the page about MCP.
    fn show_clients(&mut self, cx: &mut Context<Self>) {
        let (reply, response) = oneshot::channel();
        self.client.request(Request::GetPairs, move |result| {
            let _ = reply.send(result);
        });
        cx.spawn(async move |this, cx| match response.await {
            Ok(Ok(Response::Pairs(clients))) => {
                let _ = this.update(cx, |this, cx| {
                    if let Some(screen) = &mut this.settings {
                        screen.clients = Some(clients);
                        cx.notify();
                    }
                });
            }
            Ok(Err(error)) => eprintln!("could not read the paired agents: {error}"),
            // The connection is gone, which arrives as an event.
            _ => {}
        })
        .detach();
    }

    fn unpair(&mut self, name: String, cx: &mut Context<Self>) {
        let (reply, response) = oneshot::channel();
        let request = Request::UnpairMcp { name: name.clone() };
        self.client.request(request, move |result| {
            let _ = reply.send(result);
        });
        cx.spawn(async move |this, cx| {
            match response.await {
                Ok(Ok(_)) => cx
                    .background_executor()
                    .spawn(async move { mcp::forget(&name) })
                    .detach(),
                // Also when it was removed elsewhere, so the list is read again.
                Ok(Err(error)) => eprintln!("could not remove the agent: {error}"),
                Err(_) => return,
            }
            let _ = this.update(cx, |this, cx| this.show_clients(cx));
        })
        .detach();
    }

    fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.settings.take().and_then(|screen| screen.previous);
        if let Some(previous) = previous {
            window.focus(&previous, cx);
        }
        // The pane that had the keyboard may be gone or hidden by now.
        self.show_active(window, cx);
    }

    fn settings_screen(
        &self,
        shades: &Shades,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let screen = self.settings.as_ref()?;
        let title = format!("Settings · {}", screen.page.title());
        let look = terminal_view::appearance(cx);
        let compared = screen.editor.read(cx).compared();
        let has_buttons = self.titlebar == Titlebar::Integrated
            && cfg!(target_os = "macos")
            && !window.is_fullscreen();
        let buttons = has_buttons.then(|| div().flex_none().w(px(MAC_BUTTONS_WIDTH - 14.)));
        let top = window_grip()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(TITLE_BAR_HEIGHT))
            .px(px(14.))
            .bg(shades.bar)
            .border_b_1()
            .border_color(shades.border)
            .children(buttons)
            .child(
                div()
                    .flex_1()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                button("settings-file", "Open config.toml", shades)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| settings::open(cx)),
            )
            .child(
                main_button("settings-done", "Done", shades)
                    .debug_selector(|| "settings-done".into())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, window, cx| {
                        let form = this.settings.as_ref().map(|screen| screen.form.clone());
                        let is_saved = |form: Entity<_>| form.update(cx, SettingsForm::save_all);
                        if form.is_none_or(is_saved) {
                            this.close_settings(window, cx);
                        }
                    })),
            );
        let keys = cx.listener(|this, event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "escape" {
                this.close_settings(window, cx);
            }
        });
        Some(
            div()
                .absolute()
                .inset_0()
                .track_focus(&screen.focus)
                .on_key_down(keys)
                .child(settings_screen(
                    &look,
                    shades,
                    top,
                    &screen.themes,
                    screen.page,
                    &screen.form,
                    &screen.editor,
                    screen.clients.as_deref(),
                    compared
                        .as_ref()
                        .map(|(name, look)| (name.as_str(), &**look)),
                )),
        )
    }

    /// In place of a title bar and a status bar.
    fn quick_header(&self, shades: &Shades, cx: &App) -> gpui::Div {
        let hotkey = settings::quick_terminal(cx).hotkey;
        let key = text(10.5, shades.muted, hotkey)
            .px(px(5.))
            .rounded(px(RADIUS))
            .border_1()
            .border_color(shades.border);
        let title = self.tabs.active().map(|tab| self.title(tab, cx));
        let title = title.unwrap_or_default();
        div()
            .debug_selector(|| "quick-header".into())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(QUICK_HEADER_HEIGHT))
            .px(px(14.))
            .bg(shades.bar)
            .border_b_1()
            .border_color(shades.border)
            .child(text(11.5, shades.muted, "Quick Terminal"))
            .child(key)
            .child(
                text(11.5, shades.muted, title)
                    .min_w_0()
                    .truncate()
                    .ml_auto(),
            )
    }

    fn show_title(&self, window: &mut Window, cx: &App) {
        if let Some(tab) = self.tabs.active() {
            window.set_window_title(&self.title(tab, cx));
        }
    }

    fn title(&self, tab: &OpenTab, cx: &App) -> String {
        if let Some(name) = &tab.name {
            return name.clone();
        }
        self.panes
            .get(&tab.focused)
            .map(|pane| {
                let Program {
                    title,
                    name,
                    cwd,
                    host,
                    ..
                } = &pane.program;
                let tab_bar = &pane.view.read(cx).look().tab_bar;
                let title = tab_bar.title(title, name, cwd.as_deref(), host.as_deref());
                if title.trim().is_empty() {
                    return bars::pane_name(pane);
                }
                title
            })
            .unwrap_or_else(|| DEFAULT_TITLE.into())
    }

    fn fetch_frame(&self, pane: PaneId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pane) = self.panes.get(&pane) {
            pane.view
                .update(cx, |view, cx| view.fetch_frame(window, cx));
        }
    }

    fn has_form(&self) -> bool {
        self.host_form.is_some()
            || self.worktree_form.is_some()
            || self.teleport_form.is_some()
            || self.renaming.is_some()
    }

    /// Whether something in front of the panes takes the keyboard.
    fn is_covered(&self) -> bool {
        self.palette.is_some()
            || self.has_form()
            || self.menu.is_some()
            || self.session_menu.is_some()
            || self.settings.is_some()
    }

    fn focused_pane(&self) -> Option<PaneId> {
        self.tabs.active().map(|tab| tab.focused)
    }

    fn open(&mut self, target: SpawnTarget, window: &mut Window, cx: &mut Context<Self>) {
        self.spawn(spawn_shell(target, self.focused_pane()), None, window, cx);
    }

    /// Offers to put null-term on a host that lacks it. Tells the user about other errors.
    fn open_remote(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let name = name.to_owned();
        cx.spawn_in(window, async move |this, cx| {
            let executor = cx.background_executor().clone();
            let host = name.clone();
            let opening = executor.spawn(async move {
                let error = remote::open(&host).err()?;
                // If this fails too, the first error tells more.
                Some((error, remote::missing(&host).ok().flatten()))
            });
            let Some((mut error, missing)) = opening.await else {
                return;
            };
            if let Some(platform) = missing {
                let answer = this.update_in(cx, |this, window, cx| {
                    this.asking = true;
                    let title = format!("Install null-term on {name}?");
                    let detail = "The host does not have this version. About 15 MB are copied to \
                                  ~/.local/share/null-term there, and nothing else is changed.";
                    let answers = ["Install", "Cancel"];
                    window.prompt(PromptLevel::Info, &title, Some(detail), &answers, cx)
                });
                let Ok(answer) = answer else { return };
                let answer = answer.await;
                let _ = this.update(cx, |this, _| this.asking = false);
                if answer != Ok(0) {
                    return;
                }
                let installing = executor.spawn(async move {
                    remote::install(&name, &platform)?;
                    remote::open(&name)
                });
                match installing.await {
                    Ok(()) => return,
                    Err(failed) => error = failed,
                }
            }
            let _ = this.update_in(cx, |_, window, cx| {
                let (title, detail) = ("Could not show the sessions", format!("{error:#}"));
                drop(window.prompt(PromptLevel::Warning, title, Some(&detail), &["OK"], cx));
            });
        })
        .detach();
    }

    fn connect(&mut self, to: &Host, window: &mut Window, cx: &mut Context<Self>) {
        // The sidebar keeps its order for now, so that nothing moves under the mouse.
        crate::recent::add(&to.name, cx);
        if to.kind == HostKind::Ftp {
            self.open_ftp(to, window, cx);
            return;
        }
        self.spawn_ssh(to, to.argv(), to.name.clone(), window, cx);
    }

    /// Each pane gets the command for its own host.
    fn insert_snippet(&self, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.active() else {
            return;
        };
        let mut panes = self.broadcast_targets(tab, cx);
        if !panes.contains(&tab.focused) {
            panes = vec![tab.focused];
        }
        for pane in panes.iter().filter_map(|id| self.panes.get(id)) {
            if pane.program.is_forward() {
                continue;
            }
            let server = self.server(&pane.program);
            // Only fails for zeros, which no name has.
            let server = shlex::try_quote(&server).unwrap_or_default();
            let command = command.replace("{{host}}", &server);
            pane.view
                .update(cx, |view, cx| view.type_command(&command, window, cx));
        }
    }

    /// The name of the computer that input for the program goes to.
    fn server(&self, program: &Program) -> String {
        let hop = program.ssh.iter().rev();
        let hop = hop.filter_map(|args| Host::of_ssh(args, None)).next();
        let name = program.host.as_deref();
        if let Some((_, _, node)) = name.and_then(teleport::split_host_name) {
            return node.into();
        }
        let known = self.hosts.iter().find(|host| Some(&*host.name) == name);
        match hop.as_ref().or(known) {
            Some(host) => host.server().into(),
            None => name.unwrap_or("localhost").into(),
        }
    }

    /// The panes of this window that forward the port.
    fn forwarding(&self, host: &Host, forward: &str) -> Vec<PaneId> {
        let name = forward_name(host, forward);
        let panes = self.panes.iter();
        let panes = panes.filter(|(_, pane)| pane.program.host.as_ref() == Some(&name));
        panes.map(|(id, _)| *id).collect()
    }

    fn toggle_forward(
        &mut self,
        ToggleForward { host, forward }: &ToggleForward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panes = self.forwarding(host, forward);
        if !panes.is_empty() {
            let request = Request::ClosePanes { panes, force: true };
            self.client.request(request, |_| {});
            return;
        }
        // The settings only have valid ones.
        if let Some(argv) = host.forward_argv(forward) {
            self.spawn_ssh(host, argv, forward_name(host, forward), window, cx);
        }
    }

    /// Opens a tab for an `ssh` to the host. `name` is what the pane gets as its host.
    fn spawn_ssh(
        &mut self,
        to: &Host,
        argv: Vec<String>,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The keychain is not on the host that `ssh` would run on.
        let has_password = to.uses_saved_password() && !remote::is_remote(cx);
        let env = match has_password.then(|| password::environment(to)) {
            Some(Ok(env)) => env,
            Some(Err(error)) => {
                // `ssh` asks in the terminal then.
                eprintln!("could not offer the saved password: {error:#}");
                Vec::new()
            }
            None => Vec::new(),
        };
        let target = SpawnTarget::NewTab {
            window: Some(self.id),
        };
        let request = Request::SpawnPane {
            target,
            cmd: Some(argv),
            cwd: None,
            cwd_from: None,
            host: Some(name),
            env,
            size: INITIAL_SIZE,
        };
        self.spawn(request, None, window, cx);
    }

    fn connect_node(&mut self, to: &ConnectNode, window: &mut Window, cx: &mut Context<Self>) {
        let teleport = teleport::get(cx);
        let (Some(program), Some(teleport::Status::LoggedIn(login))) =
            (teleport.program, teleport.status)
        else {
            return;
        };
        let logins = login.names();
        let name = match (&to.login, &logins[..]) {
            (Some(name), _) | (None, [name]) => name,
            (None, names) => {
                let choices = names.iter().map(|name| {
                    let action: Box<dyn Action> = Box::new(ConnectNode {
                        node: to.node.clone(),
                        login: Some(name.clone()),
                        stays: to.stays,
                    });
                    (format!("{name}@{}", to.node), action)
                });
                let choices = choices.collect();
                self.open_palette(
                    |cx| Palette::choose("Log in as", "Teleport", choices, cx),
                    window,
                    cx,
                );
                return;
            }
        };
        let host = teleport::host_name(&login.cluster, name, &to.node);
        if to.stays {
            self.open_remote(&host, window, cx);
            return;
        }
        let program = program.to_string_lossy();
        let request = Request::SpawnPane {
            target: SpawnTarget::NewTab {
                window: Some(self.id),
            },
            cmd: Some(teleport::connect_argv(
                &program,
                &login.cluster,
                name,
                &to.node,
            )),
            cwd: None,
            cwd_from: None,
            host: Some(host),
            env: Vec::new(),
            size: INITIAL_SIZE,
        };
        self.spawn(request, None, window, cx);
    }

    /// Lets the user choose from what `tsh` finds. For access to a node, `tsh ssh` does the rest in
    /// the pane: it asks for the reason, waits for the approval and connects.
    fn look_up(&mut self, lookup: Lookup, window: &mut Window, cx: &mut Context<Self>) {
        let teleport = teleport::get(cx);
        let Some(program) = teleport.program else {
            return;
        };
        if self.teleport_search.is_some() {
            return;
        }
        let search = async move {
            Ok::<_, anyhow::Error>(match lookup {
                Lookup::Access => {
                    let nodes = teleport::requestable(&program, &teleport.nodes)?;
                    let choices = nodes.into_iter().map(|node| {
                        let mut title = node.name.clone();
                        if !node.labels.is_empty() {
                            title += &format!(" ({})", node.labels.join(", "));
                        }
                        let action: Box<dyn Action> = Box::new(ConnectNode {
                            node: node.name,
                            login: None,
                            stays: false,
                        });
                        (title, action)
                    });
                    choices.collect::<Vec<_>>()
                }
                Lookup::Services => {
                    let services = teleport::services(&program)?.into_iter();
                    let choices = services.map(|service| {
                        let title = service.title();
                        (title, Box::new(OpenService(service)) as Box<dyn Action>)
                    });
                    choices.collect()
                }
            })
        };
        let (prompt, none, failed) = match lookup {
            Lookup::Access => (
                "Request access to a node",
                "There are no other nodes to request",
                "Could not look for nodes to request",
            ),
            Lookup::Services => (
                "Open a database or a Kubernetes cluster",
                "There are no databases or Kubernetes clusters",
                "Could not look for databases and Kubernetes clusters",
            ),
        };
        let search = cx.background_executor().spawn(search);
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = search.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.teleport_search = None;
                cx.notify();
                let (title, detail) = match result {
                    Ok(choices) if !choices.is_empty() => {
                        // Otherwise, the user went on to something else.
                        if !this.is_covered() {
                            this.open_palette(
                                |cx| Palette::choose(prompt, "Teleport", choices, cx),
                                window,
                                cx,
                            );
                        }
                        return;
                    }
                    Ok(_) => (none, None),
                    Err(error) => (failed, Some(format!("{error:#}"))),
                };
                // There is nothing to decide, so nobody waits for the answer.
                drop(window.prompt(PromptLevel::Info, title, detail.as_deref(), &["OK"], cx));
            });
        });
        self.teleport_search = Some((lookup, task));
        cx.notify();
    }

    fn open_service(
        &mut self,
        service: &teleport::Service,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let teleport = teleport::get(cx);
        let (Some(program), Some(teleport::Status::LoggedIn(login))) =
            (teleport.program, teleport.status)
        else {
            return;
        };
        let program = program.to_string_lossy();
        let (cluster, name) = (&login.cluster, &service.name);
        let target = SpawnTarget::NewTab {
            window: Some(self.id),
        };
        if service.kind != ServiceKind::Kubernetes {
            let on_port = service.kind == ServiceKind::DatabasePort;
            let input = teleport::database_input(&program, cluster, name, on_port);
            self.spawn(spawn_shell(target, None), Some(input), window, cx);
            return;
        }
        let request = Request::SpawnPane {
            target,
            cmd: Some(teleport::kubernetes_argv(&program, cluster, name)),
            cwd: None,
            cwd_from: None,
            // The shell in it hides `tsh`, and agents always have to ask there.
            host: Some(teleport::kubernetes_host_name(cluster, name)),
            env: Vec::new(),
            size: INITIAL_SIZE,
        };
        self.spawn(request, None, window, cx);
    }

    fn choose_cluster(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let teleport = teleport::get(cx);
        let Some(teleport::Status::LoggedIn(login)) = teleport.status else {
            return;
        };
        let others = teleport.clusters.into_iter();
        let others = others.filter(|name| *name != login.cluster);
        let choices = others.map(|name| {
            let action: Box<dyn Action> = Box::new(SwitchCluster(name.clone()));
            (name, action)
        });
        let choices = choices.collect();
        self.open_palette(
            |cx| Palette::choose("Switch to a cluster", "Teleport", choices, cx),
            window,
            cx,
        );
    }

    /// Asks where to log in, and whether to use the browser.
    fn ask_for_teleport_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_form() {
            return;
        }
        let (proxy, user) = match teleport::get(cx).status {
            Some(teleport::Status::LoggedIn(login)) => (Some(login.proxy), login.user),
            Some(teleport::Status::Expired { proxy, user }) => (Some(proxy), user),
            _ => (None, None),
        };
        let previous = window.focused(cx);
        let view = cx.new(|cx| TeleportForm::new(proxy, user, cx));
        let events = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            let previous = this.teleport_form.take().and_then(|form| form.previous);
            if let Some(previous) = previous {
                window.focus(&previous, cx);
            }
            this.show_active(window, cx);
            if let TeleportFormEvent::LogIn(options) = event {
                this.log_in_to_teleport(options, window, cx);
            }
        });
        window.focus(&view.focus_handle(cx), cx);
        self.teleport_form = Some(Overlay {
            view,
            previous,
            _events: events,
        });
        cx.notify();
    }

    fn switch_cluster(&mut self, cluster: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(teleport::Status::LoggedIn(login)) = teleport::get(cx).status {
            let options = teleport::LoginOptions {
                proxy: login.proxy,
                user: login.user,
                auth: None,
                cluster: Some(cluster.into()),
            };
            self.log_in_to_teleport(&options, window, cx);
        }
    }

    /// In a shell, which keeps what `tsh` said.
    fn log_in_to_teleport(
        &mut self,
        options: &teleport::LoginOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(program) = teleport::get(cx).program else {
            return;
        };
        let program = program.to_string_lossy();
        let input = teleport::login_input(&program, options);
        let target = SpawnTarget::NewTab {
            window: Some(self.id),
        };
        self.spawn(spawn_shell(target, None), Some(input), window, cx);
    }

    /// Opens a pane, and types `input` into it.
    fn spawn(
        &mut self,
        request: Request,
        input: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.spawn_pane(request, input, window, cx).detach();
    }

    /// Like `spawn`, and tells which pane it is.
    fn spawn_pane(
        &mut self,
        request: Request,
        input: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<PaneId>> {
        let (reply, response) = oneshot::channel();
        self.client.request(request, move |result| {
            let _ = reply.send(result);
        });
        cx.spawn_in(window, async move |this, cx| match response.await {
            Ok(Ok(Response::Pane(pane))) => {
                let _ = this.update_in(cx, |this, window, cx| {
                    if let Some(input) = input {
                        let data = input.into_bytes();
                        this.client
                            .request(Request::Input { pane, data }, |result| {
                                if let Err(error) = result {
                                    eprintln!("could not type the command: {error}");
                                }
                            });
                    }
                    if this.tabs.focus(pane) {
                        this.show_active(window, cx);
                    } else {
                        this.opening = Some(pane);
                    }
                });
                Some(pane)
            }
            Ok(Err(error)) => {
                eprintln!("could not open a pane: {error}");
                None
            }
            // The connection is gone, which arrives as an event.
            _ => None,
        })
    }

    fn open_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = SpawnTarget::NewTab {
            window: Some(self.id),
        };
        self.open(target, window, cx);
    }

    /// Asks which shell of this computer to open a tab with.
    fn choose_shell(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let search = cx.background_executor().spawn(async { shells::find() });
        cx.spawn_in(window, async move |this, cx| {
            let shells = search.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // The user went on to something else.
                if this.is_covered() {
                    return;
                }
                let choices = shells.into_iter().map(|shell| {
                    let action: Box<dyn Action> = Box::new(OpenShell(shell.clone()));
                    (shell.title, action)
                });
                let choices = choices.collect();
                this.open_palette(
                    |cx| Palette::choose("Open a tab with a shell", "Shells", choices, cx),
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    fn open_shell(&mut self, shell: &Shell, window: &mut Window, cx: &mut Context<Self>) {
        let target = SpawnTarget::NewTab {
            window: Some(self.id),
        };
        let mut request = spawn_shell(target, self.focused_pane());
        if let Request::SpawnPane { cmd, env, .. } = &mut request {
            *cmd = shell.cmd.clone();
            *env = shell.env.clone();
        }
        self.spawn(request, None, window, cx);
    }

    /// The window opens when the mux announces its tab.
    fn open_window(&self, cx: &App) {
        self.leave_quick(cx);
        let request = spawn_shell(SpawnTarget::NewTab { window: None }, self.focused_pane());
        self.client.request(request, |result| {
            if let Err(error) = result {
                eprintln!("could not open a window: {error}");
            }
        });
    }

    fn move_to_new_window(&self, cx: &App) {
        let Some(pane) = self.focused_pane() else {
            return;
        };
        self.leave_quick(cx);
        let target = SpawnTarget::NewTab { window: None };
        self.client
            .request(Request::MovePane { pane, target }, |result| {
                if let Err(error) = result {
                    eprintln!("could not move the pane: {error}");
                }
            });
    }

    /// The quick terminal shows over other apps without bringing null-term to the front, where a
    /// new window has to go.
    fn leave_quick(&self, cx: &App) {
        if self.id == QUICK_WINDOW {
            cx.activate(true);
        }
    }

    /// Closes the panes instead, after which the mux's layout closes the window. The last window
    /// leaves them running if the settings say so.
    fn should_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.files.has_unsaved(cx) {
            let this = cx.weak_entity();
            self.ask_about_files(window, cx, move |window, cx| {
                let closes = this.update(cx, |this, cx| this.should_close(window, cx));
                if closes.unwrap_or(true) {
                    window.remove_window();
                }
            });
            return false;
        }
        let tabs = self.tabs.list().iter();
        let panes: Vec<_> = tabs.flat_map(|tab| tab.layout.panes()).collect();
        if self.disconnected || panes.is_empty() {
            return true;
        }
        if settings::keeps_sessions(cx) && self.id != QUICK_WINDOW && is_last(window, cx) {
            quick::order(quick::Order::Leave, cx);
            return false;
        }
        self.closing = true;
        self.close(panes, window, cx);
        false
    }

    /// In place of the terminals while there are none.
    fn no_tabs(&self, shades: &Shades) -> impl IntoElement + use<> {
        div()
            .debug_selector(|| "no-tabs".into())
            .track_focus(&self.no_tabs)
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.))
            .child(text(13., shades.muted, "No open sessions"))
            .child(
                main_button("open-first-tab", "New Session", shades).on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(NewTab), cx);
                }),
            )
    }

    /// Whether the window goes away with its last tab.
    pub fn is_closing(&self) -> bool {
        self.closing
    }

    fn split(&mut self, dir: SplitDir, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.active() {
            let target = SpawnTarget::Split {
                pane: tab.focused,
                dir,
                ratio: 0.5,
            };
            self.open(target, window, cx);
        }
    }

    /// Tells the version.
    fn about(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.asking = true;
        let answer = window.prompt(
            PromptLevel::Info,
            &format!("null-term {}", env!("CARGO_PKG_VERSION")),
            Some("A GPU-native, AI-ready terminal."),
            &["OK", "Check for Updates"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.asking = false;
                if answer == Ok(1) {
                    update::check(cx);
                }
            });
        })
        .detach();
    }

    /// Asks first when a program other than a waiting shell would end.
    fn close(&self, panes: Vec<PaneId>, window: &mut Window, cx: &mut Context<Self>) {
        let (reply, response) = oneshot::channel();
        let request = Request::ClosePanes {
            panes: panes.clone(),
            force: false,
        };
        self.client.request(request, move |result| {
            let _ = reply.send(result);
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Err(error)) = response.await else {
                return;
            };
            if !matches!(error, MuxError::Busy { .. }) {
                let _ = this.update(cx, |this, _| this.closing = false);
                return;
            }
            let answer = this.update_in(cx, |this, window, cx| {
                this.asking = true;
                window.prompt(
                    PromptLevel::Warning,
                    "A program is still running. Close anyway?",
                    Some("Closing ends the program."),
                    &["Close", "Cancel"],
                    cx,
                )
            });
            let Ok(answer) = answer else { return };
            let answer = answer.await;
            let _ = this.update(cx, |this, _| {
                this.asking = false;
                this.closing &= answer == Ok(0);
                if answer == Ok(0) {
                    let force = true;
                    this.client
                        .request(Request::ClosePanes { panes, force }, |_| {});
                }
            });
        })
        .detach();
    }

    fn focus_side(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        let next = self
            .tabs
            .active()
            .and_then(|tab| neighbour(&tab.layout, tab.focused, side));
        if let Some(pane) = next {
            self.tabs.focus(pane);
            self.leave_file(cx);
            self.show_active(window, cx);
        }
    }

    /// The panes move when the mux announces the new layout.
    fn drag_divider(&self, event: &DragMoveEvent<DividerDrag>, cx: &App) {
        let &DividerDrag { tab, index } = event.drag(cx);
        let Some(tab) = self.tabs.active().filter(|active| active.id == tab) else {
            return;
        };
        let Some(divider) = dividers(&tab.layout).get(index).copied() else {
            return;
        };
        let at = event.event.position - event.bounds.origin;
        let size = event.bounds.size;
        let ratio = divider.ratio_at(at.x / size.width, at.y / size.height);
        if ratio.is_finite() && ratio != divider.ratio {
            let mut layout = tab.layout.clone();
            layout.set_ratio(index, ratio);
            // Fails only when a pane opened or closed meanwhile, and the next move tries again.
            self.client.request(
                Request::SetLayout {
                    tab: tab.id,
                    layout,
                },
                |_| {},
            );
        }
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.activate(index);
        self.leave_file(cx);
        self.show_active(window, cx);
    }

    fn cycle(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.tabs.cycle(step);
        self.leave_file(cx);
        self.show_active(window, cx);
    }

    fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
        } else {
            let pane = self.focused_pane().filter(|pane| {
                let pane = self.panes.get(pane);
                pane.is_some_and(|pane| !pane.program.is_forward())
            });
            let client = self.client.clone();
            self.open_palette(|cx| Palette::commands(client, pane, cx), window, cx);
        }
    }

    fn select_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_palette(Palette::themes, window, cx);
    }

    /// Asks which agent to run, and in which directory.
    fn new_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choices = self.new_agents("", |agent| Box::new(agent));
        self.open_palette(
            |cx| Palette::choose("Run an agent", "New Agent", choices, cx),
            window,
            cx,
        );
    }

    /// The agents that can be started, in each directory that is in use.
    fn new_agents(
        &self,
        prefix: &str,
        action: impl Fn(LaunchAgent) -> Box<dyn Action>,
    ) -> Vec<(String, Box<dyn Action>)> {
        let focused = self.focused_pane().and_then(|pane| self.panes.get(&pane));
        let here = focused
            .map(|pane| &pane.program)
            .filter(|program| program.host.is_none() && program.ssh.is_empty())
            .and_then(|program| program.cwd.clone());
        let mut dirs: Vec<_> = here.into_iter().map(|dir| (dir, None)).collect();
        for repo in &self.repos {
            match dirs.iter_mut().find(|(dir, _)| *dir == repo.root) {
                Some((_, branch)) => *branch = repo.branch.clone(),
                None => dirs.push((repo.root.clone(), repo.branch.clone())),
            }
        }
        let mut choices: Vec<(String, Box<dyn Action>)> = Vec::new();
        let mut add = |title: String, name: &str, dir| {
            let name = name.into();
            choices.push((
                format!("{prefix}{title}"),
                action(LaunchAgent { name, dir }),
            ));
        };
        for (dir, branch) in &dirs {
            let branch = branch.as_ref().map(|branch| format!(" ({branch})"));
            let place = short_path(dir) + &branch.unwrap_or_default();
            for name in agent::Rules::names() {
                add(format!("{name} in {place}"), name, Some(dir.clone()));
            }
        }
        if dirs.is_empty() {
            for name in agent::Rules::names() {
                add(name.into(), name, None);
            }
        }
        choices
    }

    /// Opens a tab, and runs the command in its shell, which stays once that has ended.
    fn run_in(
        &mut self,
        dir: Option<PathBuf>,
        command: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<PaneId>> {
        let target = SpawnTarget::NewTab {
            window: Some(self.id),
        };
        let mut request = spawn_shell(target, None);
        if let Request::SpawnPane { cwd, .. } = &mut request {
            *cwd = dir;
        }
        let input = (!command.is_empty()).then(|| format!("{command}\r"));
        self.spawn_pane(request, input, window, cx)
    }

    /// The selection or the last command of the focused pane.
    fn source(&self, cx: &App) -> Option<Source> {
        let from = self.focused_pane()?;
        let selected = self.panes.get(&from)?.view.read(cx).selected();
        let what = selected.map_or(Excerpt::LastCommand, Excerpt::Range);
        Some(Source { from, what })
    }

    /// Asks which agent to send to, the last one first. It can also be a new one.
    fn send_to_agent(&mut self, source: Source, window: &mut Window, cx: &mut Context<Self>) {
        let panes = self.tabs.list().iter().flat_map(|tab| tab.layout.panes());
        let mut agents: Vec<_> = panes
            .filter(|id| *id != source.from)
            .filter_map(|id| {
                let program = &self.panes.get(&id)?.program;
                let agent = program.agent.as_ref()?;
                // Pasting is off there.
                if settings::is_dangerous(program, cx) {
                    return None;
                }
                let name = agent.app.as_ref().unwrap_or(&program.name);
                let place = program.cwd.as_deref().map(short_path);
                let place = place.map(|place| format!(" in {place}"));
                let title = format!("{name}{}", place.unwrap_or_default());
                Some((Receiver::Pane(id), title))
            })
            .collect();
        let chats = crate::chats::all(cx).iter();
        let chats = chats.filter(|chat| !matches!(chat.state, ChatState::Failed(_)));
        agents.extend(chats.map(|chat| {
            let title = format!(
                "{} in the Agent Panel, {}",
                chat.name,
                short_path(&chat.root)
            );
            (Receiver::Chat(chat.id), title)
        }));
        agents.sort_by_key(|(id, _)| Some(*id) != self.last_agent);
        let running = agents.into_iter().map(|(id, title)| {
            let action: Box<dyn Action> = Box::new(SendTo(source, id));
            (title, action)
        });
        let mut choices: Vec<_> = running.collect();
        choices.extend(self.new_agents("New ", |agent| Box::new(SendToNew(source, agent))));
        self.open_palette(
            |cx| Palette::choose("Send to an agent", "Agents", choices, cx),
            window,
            cx,
        );
    }

    /// Starts the agent in a new tab, and sends to it once it takes text.
    fn send_to_new(
        &mut self,
        Source { from, what }: Source,
        agent: &LaunchAgent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let client = self.client.clone();
        let ask = move |request| {
            let (reply, response) = oneshot::channel();
            client.request(request, move |result| {
                let _ = reply.send(result);
            });
            response
        };
        let agent = agent.clone();
        cx.spawn_in(window, async move |this, cx| {
            // Without text there is no use in an agent.
            let mut result = match ask(Request::GetTextForAgent { from, what }).await {
                Ok(result) => result,
                // The mux is gone, which arrives as an event.
                Err(_) => return,
            };
            if result.is_ok() {
                let opened = this.update_in(cx, |this, window, cx| {
                    this.run_in(agent.dir, &agent.name, window, cx)
                });
                let Ok(opened) = opened else { return };
                let Some(to) = opened.await else { return };
                let step = Duration::from_millis(100);
                let mut waited = Duration::ZERO;
                loop {
                    let request = Request::SendToAgent { from, what, to };
                    let Ok(sent) = ask(request).await else { return };
                    result = sent;
                    match &result {
                        Err(MuxError::Busy { .. }) if waited < AGENT_START_TIME => {}
                        // The user closed it.
                        Err(MuxError::NotFound { .. }) => return,
                        _ => break,
                    }
                    cx.background_executor().timer(step).await;
                    waited += step;
                }
                if result.is_ok() {
                    let _ = this.update(cx, |this, _| this.last_agent = Some(Receiver::Pane(to)));
                }
            }
            if let Err(error) = result {
                let _ = this.update_in(cx, |_, window, cx| {
                    let title = "Could not send to the agent";
                    let detail = error.to_string();
                    drop(window.prompt(PromptLevel::Warning, title, Some(&detail), &["OK"], cx));
                });
            }
        })
        .detach();
    }

    fn send_to(
        &mut self,
        Source { from, what }: Source,
        to: Receiver,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (reply, response) = oneshot::channel();
        let request = match to {
            Receiver::Pane(to) => Request::SendToAgent { from, what, to },
            Receiver::Chat(_) => Request::GetTextForAgent { from, what },
        };
        self.client.request(request, move |result| {
            let _ = reply.send(result);
        });
        cx.spawn_in(window, async move |this, cx| {
            // Without an answer the mux is gone, which arrives as an event.
            let Ok(result) = response.await else { return };
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(response) => {
                    this.last_agent = Some(to);
                    match (to, response) {
                        (Receiver::Chat(chat), Response::Text(text)) => {
                            this.show_panel(Some(Panel::Agent), cx);
                            this.agent_panel
                                .update(cx, |panel, cx| panel.attach(chat, text, window, cx));
                        }
                        (Receiver::Pane(pane), _) => {
                            this.reveal(pane, window, cx);
                        }
                        _ => {}
                    }
                }
                Err(error) => {
                    let title = "Could not send to the agent";
                    let detail = error.to_string();
                    drop(window.prompt(PromptLevel::Warning, title, Some(&detail), &["OK"], cx));
                }
            });
        })
        .detach();
    }

    fn open_palette(
        &mut self,
        palette: impl FnOnce(&mut Context<Palette>) -> Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.palette.is_some() {
            self.close_palette(window, cx);
        }
        let previous = window.focused(cx);
        let view = cx.new(palette);
        let events = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.close_palette(window, cx);
            if let PaletteEvent::Run(action) = event {
                window.dispatch_action(action.boxed_clone(), cx);
            }
        });
        window.focus(&view.focus_handle(cx), cx);
        self.palette = Some(Overlay {
            view,
            previous,
            _events: events,
        });
        cx.notify();
    }

    fn close_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let previous = self.palette.take().and_then(|palette| palette.previous);
        if let Some(previous) = previous {
            window.focus(&previous, cx);
        }
        // The pane that had the keyboard may be gone or hidden by now.
        self.show_active(window, cx);
    }

    /// Changes `host`, or makes a new one.
    fn edit_host(&mut self, host: Option<Host>, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_form() {
            return;
        }
        let previous = window.focused(cx);
        let view = cx.new(|cx| HostForm::new(host, cx));
        let events = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            let previous = this.host_form.take().and_then(|form| form.previous);
            if let Some(previous) = previous {
                window.focus(&previous, cx);
            }
            this.show_active(window, cx);
            if let HostFormEvent::Connect(host) = event {
                this.connect(host, window, cx);
            }
        });
        window.focus(&view.focus_handle(cx), cx);
        self.host_form = Some(Overlay {
            view,
            previous,
            _events: events,
        });
        cx.notify();
    }

    /// Asks for a branch, and opens a tab in its worktree.
    fn add_worktree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_form() {
            return;
        }
        let pane = self.focused_pane();
        let is_focused = |repo: &&repos::Repo| pane.is_some_and(|pane| repo.panes.contains(&pane));
        let repo = self.repos.iter().find(is_focused);
        let from = repo.or(self.repos.first()).map(|repo| repo.root.clone());
        let previous = window.focused(cx);
        let view = cx.new(|cx| WorktreeForm::new(from, cx));
        let events = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            let previous = this.worktree_form.take().and_then(|form| form.previous);
            if let Some(previous) = previous {
                window.focus(&previous, cx);
            }
            this.show_active(window, cx);
            if let WorktreeFormEvent::Created { path, command } = event {
                this.run_in(Some(path.clone()), command, window, cx)
                    .detach();
            }
        });
        window.focus(&view.focus_handle(cx), cx);
        self.worktree_form = Some(Overlay {
            view,
            previous,
            _events: events,
        });
        cx.notify();
    }

    /// Asks first, then closes the panes of this window that are in the worktree and deletes it.
    fn remove_worktree(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let dir = root.clone();
            let check = async move { agent::worktree::has_changes(&dir) };
            let result = match cx.background_executor().spawn(check).await {
                Ok(has_changes) => {
                    let detail = if has_changes {
                        "It has changes that are not committed, which will be lost. Its tabs close, \
                         and files that Git ignores are deleted too."
                    } else {
                        "Its tabs close, and files that Git ignores are deleted too. Its branch \
                         stays."
                    };
                    let answer = this.update_in(cx, |this, window, cx| {
                        this.asking = true;
                        let title = format!("Remove the worktree {}?", short_path(&root));
                        let answers = ["Remove", "Cancel"];
                        window.prompt(PromptLevel::Warning, &title, Some(detail), &answers, cx)
                    });
                    let Ok(answer) = answer else { return };
                    let answer = answer.await;
                    let panes = this.update(cx, |this, _| {
                        this.asking = false;
                        let repo = this.repos.iter().find(|repo| repo.root == root);
                        repo.map(|repo| repo.panes.clone()).unwrap_or_default()
                    });
                    let (Ok(0), Ok(panes)) = (answer, panes) else {
                        return;
                    };
                    let request = Request::ClosePanes {
                        panes: panes.clone(),
                        force: true,
                    };
                    let _ = this.update(cx, |this, _| this.client.request(request, |_| {}));
                    // They could still write there, and Windows deletes no folder in use.
                    let step = Duration::from_millis(50);
                    let mut waited = Duration::ZERO;
                    let is_open = |this: &mut Self, _: &mut Context<Self>| {
                        panes.iter().any(|pane| this.panes.contains_key(pane))
                    };
                    while waited < END_TIME && this.update(cx, is_open).unwrap_or(false) {
                        cx.background_executor().timer(step).await;
                        waited += step;
                    }
                    if this.update(cx, is_open).unwrap_or(false) {
                        Err(std::io::Error::other("A program in it does not end."))
                    } else {
                        // Without `has_changes`, git refuses if there are some by now.
                        let remove =
                            async move { agent::worktree::remove(&root, has_changes) };
                        cx.background_executor().spawn(remove).await
                    }
                }
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                let _ = this.update_in(cx, |_, window, cx| {
                    let title = "Could not remove the worktree";
                    let detail = error.to_string();
                    // There is nothing to decide, so nobody waits for the answer.
                    drop(window.prompt(PromptLevel::Warning, title, Some(&detail), &["OK"], cx));
                });
            }
        })
        .detach();
    }

    /// In place of the one of the system.
    fn title_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let appearance = terminal_view::appearance(cx);
        let colors = &appearance.colors;
        let shades = Shades::new(colors);
        let is_fullscreen = window.is_fullscreen();
        let on_mac = cfg!(target_os = "macos");
        let mac_buttons =
            (on_mac && !is_fullscreen).then(|| window_grip().flex_none().w(px(MAC_BUTTONS_WIDTH)));
        let buttons = (!on_mac && !is_fullscreen).then(|| {
            let accent = colors.accent;
            let button = |id, name: &'static str, label, area| {
                div()
                    .id(id)
                    .role(Role::Button)
                    .aria_label(name)
                    .flex()
                    .flex_none()
                    .items_center()
                    .px_3()
                    .hover(move |button| button.text_color(rgb(accent)))
                    // Windows handles the clicks itself.
                    .window_control_area(area)
                    .child(label)
            };
            let minimize = button("minimize", "Minimize", "–", WindowControlArea::Min);
            let maximize = button("maximize", "Maximize", "□", WindowControlArea::Max);
            let close = button(
                "close-window",
                "Close Window",
                "×",
                WindowControlArea::Close,
            );
            if cfg!(windows) {
                return [minimize, maximize, close];
            }
            [
                minimize.on_click(|_, window, _| window.minimize_window()),
                maximize.on_click(|_, window, _| window.zoom_window()),
                close.on_click(cx.listener(|this, _, window, cx| {
                    if this.should_close(window, cx) {
                        window.remove_window();
                    }
                })),
            ]
        });
        div()
            .debug_selector(|| "title-bar".into())
            .flex()
            .flex_none()
            .h(px(TITLE_BAR_HEIGHT))
            .bg(shades.bar)
            .border_b_1()
            .border_color(shades.border)
            .text_size(px(12.5))
            .text_color(shades.muted)
            // Both sides are as wide, which keeps the box in the middle.
            .child(
                div()
                    .flex()
                    .flex_1()
                    .children(mac_buttons)
                    .child(self.sidebar_button(&shades))
                    .child(window_grip().flex_1().min_w(px(WINDOW_GRIP))),
            )
            .child(bars::command_box(&shades, window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .child(window_grip().flex_1().min_w(px(WINDOW_GRIP)))
                    .child(self.title_end(&shades, cx))
                    .children(buttons.into_iter().flatten()),
            )
    }
}

/// Moves the window like a title bar. Windows does it itself for this kind of area.
fn window_grip() -> gpui::Div {
    let grip = div().window_control_area(WindowControlArea::Drag);
    if cfg!(windows) {
        return grip;
    }
    grip.on_mouse_down(MouseButton::Left, |event: &MouseDownEvent, window, _| {
        if event.click_count != 2 {
            window.start_window_move();
        } else if cfg!(target_os = "macos") {
            window.titlebar_double_click();
        } else {
            window.zoom_window();
        }
    })
}

/// The edges that resize a window the system draws no frame for, which only happens on Linux.
fn resize_grips(window: &Window) -> Vec<gpui::Div> {
    let is_framed = matches!(window.window_decorations(), Decorations::Server);
    if is_framed || window.is_maximized() || window.is_fullscreen() {
        return Vec::new();
    }
    let grip = |edge| {
        div()
            .absolute()
            .occlude()
            .on_mouse_down(MouseButton::Left, move |_, window, _| {
                window.start_window_resize(edge);
            })
    };
    let side = px(RESIZE_GRIP);
    let corner = px(RESIZE_GRIP * 2.);
    let across = |edge| grip(edge).left_0().right_0().h(side).cursor_ns_resize();
    let along = |edge| grip(edge).top_0().bottom_0().w(side).cursor_ew_resize();
    let falling = |edge| grip(edge).size(corner).cursor_nwse_resize();
    let rising = |edge| grip(edge).size(corner).cursor_nesw_resize();
    // The corners lie over the sides.
    vec![
        across(ResizeEdge::Top).top_0(),
        across(ResizeEdge::Bottom).bottom_0(),
        along(ResizeEdge::Left).left_0(),
        along(ResizeEdge::Right).right_0(),
        falling(ResizeEdge::TopLeft).top_0().left_0(),
        falling(ResizeEdge::BottomRight).bottom_0().right_0(),
        rising(ResizeEdge::TopRight).top_0().right_0(),
        rising(ResizeEdge::BottomLeft).bottom_0().left_0(),
    ]
}

/// What the system shows behind a window with these panes.
fn backdrop(panes: &[(PaneId, Area, Arc<Appearance>)]) -> WindowBackgroundAppearance {
    let windows = panes.iter().map(|(_, _, look)| &look.window);
    let mut translucent = windows.filter(|window| window.opacity < 1.).peekable();
    if translucent.peek().is_none() {
        WindowBackgroundAppearance::Opaque
    } else if translucent.any(|window| window.blur) {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Transparent
    }
}

/// What is behind the text of a pane.
fn background(look: &Appearance) -> Background {
    let start = Hsla::from(rgb(look.colors.background));
    let background = match look.background.gradient_color {
        Some(end) => linear_gradient(
            look.background.gradient_angle,
            linear_color_stop(start, 0.),
            linear_color_stop(rgb(end), 1.),
        ),
        None => start.into(),
    };
    background.opacity(look.window.opacity)
}

const PANE_TITLE_HEIGHT: f32 = 26.;
/// Narrower panes have no room for buttons next to their title.
const PANE_ACTIONS_COLS: u16 = 60;

impl Workspace {
    /// Over the bottom right corner, so that an update does not resize the terminals.
    fn update_badge(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let status = update::status(cx);
        let command = matches!(status, Status::Available { .. }).then_some(update::UPGRADE_COMMAND);
        let has_panel = !matches!(
            status,
            Status::Updated(_) | Status::Checking | Status::Newest
        );
        let ends_sessions = update::ends_sessions(cx);
        let (label, details, version) = match status {
            Status::Idle => return None,
            Status::Checking => ("Checking for updates…".into(), "".into(), None),
            Status::Newest => (
                format!("v{} is the newest version", env!("CARGO_PKG_VERSION")),
                "".into(),
                None,
            ),
            Status::Available { version, notes } => (
                format!("Update available · v{version}"),
                notes,
                Some(version),
            ),
            Status::Updated(version) => (format!("Updated to v{version}"), "".into(), None),
            Status::Ready { version, notes, .. } => {
                (format!("Update ready · v{version}"), notes, Some(version))
            }
            Status::Failed(reason) => ("Update failed".into(), reason, None),
        };
        let appearance = terminal_view::appearance(cx);
        let colors = &appearance.colors;
        let (accent, foreground) = (rgb(colors.accent), rgb(colors.foreground));
        let small = self.update_later && version.is_some();
        let button = |id: &'static str, label: &'static str| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .debug_selector(move || id.into())
                .cursor_pointer()
                .hover(move |button| button.text_color(accent))
                .child(label)
        };
        let panel = (self.update_open && has_panel).then(|| {
            let main = match (command, &version) {
                (Some(command), _) => {
                    button("update-copy", "Copy Command").on_click(move |_, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(command.into()));
                    })
                }
                (None, Some(_)) => {
                    let label = if ends_sessions {
                        "End Sessions and Update"
                    } else {
                        "Restart to Update"
                    };
                    button("update-restart", label).on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(crate::gui::Restart), cx);
                    })
                }
                (None, None) => {
                    button("update-retry", "Try Again").on_click(cx.listener(|this, _, _, cx| {
                        this.update_open = false;
                        update::retry(cx);
                    }))
                }
            };
            let notes = version.clone().map(|version| {
                button("update-notes", "Release Notes")
                    .on_click(move |_, _, cx| cx.open_url(&update::release_url(&version)))
            });
            let later = button("update-later", "Later").on_click(cx.listener(|this, _, _, cx| {
                this.update_open = false;
                this.update_later = true;
                cx.notify();
            }));
            div()
                .debug_selector(|| "update-panel".into())
                .w(px(320.))
                .p(px(12.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .bg(rgb(colors.tab_bar))
                .border_1()
                .border_color(rgb(colors.border))
                .text_color(foreground)
                .children(version.map(|version| format!("null-term v{version}")))
                .children(
                    details
                        .lines()
                        .take(5)
                        .map(|line| div().child(line.to_owned())),
                )
                .children(command)
                .children(ends_sessions.then_some("This update ends all running sessions."))
                .child(
                    div()
                        .flex()
                        .gap(px(14.))
                        .child(main)
                        .children(notes)
                        .child(later),
                )
        });
        let badge = div()
            .id("update-badge")
            .role(Role::Button)
            .aria_label("Update")
            .debug_selector(|| "update-badge".into())
            .cursor_pointer()
            .px(px(if small { 5. } else { 10. }))
            .py(px(if small { 1. } else { 4. }))
            .bg(accent)
            .text_color(rgb(colors.background))
            .child(if small { "Update".into() } else { label })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.update_open = has_panel && !this.update_open;
                cx.notify();
            }));
        Some(
            div()
                .absolute()
                .right(px(8.))
                .bottom(px(bars::STATUS_BAR_HEIGHT + 8.))
                .occlude()
                .flex()
                .flex_col()
                .items_end()
                .gap(px(6.))
                .text_size(px(12.))
                .children(panel)
                .child(badge),
        )
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let appearance = terminal_view::appearance(cx);
        let colors = &appearance.colors;
        let places = self.tabs.active().map(|tab| places(&tab.layout));
        let places = places.into_iter().flatten().filter_map(|(id, at)| {
            let look = self.panes.get(&id)?.view.read(cx).look().clone();
            Some((id, at, look))
        });
        let places: Vec<_> = places.collect();
        let backdrop = backdrop(&places);
        if backdrop != self.backdrop {
            window.set_background_appearance(backdrop);
            self.backdrop = backdrop;
        }
        let divider = appearance.pane.divider;
        let divider_color = appearance.pane.divider_color.unwrap_or(colors.border);
        let shades = Shades::new(colors);
        let is_quick = self.id == QUICK_WINDOW;
        let focused = self.focused_pane();
        let is_split = places.len() > 1;
        let targets = self
            .tabs
            .active()
            .map(|tab| self.broadcast_targets(tab, cx));
        let targets = targets.unwrap_or_default();
        // Over everything else, so that moving the focus does not resize the terminals.
        let window_border = places.iter().find(|(id, ..)| Some(*id) == focused);
        let window_border = window_border.and_then(|(_, _, look)| {
            let border = &look.window.border;
            (border.width > 0.).then(|| {
                div()
                    .debug_selector(|| "window-border".into())
                    .absolute()
                    .inset_0()
                    .border(px(border.width))
                    .border_color(rgb(border.color.unwrap_or(look.colors.accent)))
            })
        });
        let mut problems = Vec::new();
        let mut pictures = Vec::new();
        for (_, _, look) in &places {
            pictures.push(picture::behind(look, window, cx).unwrap_or_else(|problem| {
                if !problems.contains(&problem) {
                    problems.push(problem);
                }
                None
            }));
        }
        let places = places.into_iter().zip(pictures);
        let panes = places.filter_map(|((id, at, look), picture)| {
            let pane = self.panes.get(&id)?;
            let PaneView { view, program, .. } = pane;
            let has_header = is_split || !is_quick;
            let title = has_header.then(|| {
                let Program {
                    title,
                    name,
                    cwd,
                    host,
                    ..
                } = program;
                let title = look
                    .pane
                    .title(title, name, cwd.as_deref(), host.as_deref());
                let title = Some(title).filter(|title| !title.trim().is_empty());
                let shades = Shades::new(&look.colors);
                let size = view.read(cx).size();
                let has_room = size.is_some_and(|size| size.cols >= PANE_ACTIONS_COLS);
                let has_actions = has_room && Some(id) == focused;
                bars::pane_header(pane, title, has_actions, &shades)
            });
            // Over the pane, so that moving the focus does not resize the terminal.
            let border = (is_split && Some(id) == focused).then(|| {
                let color = look.pane.focused_border_color;
                div()
                    .absolute()
                    .inset_0()
                    .border(px(look.pane.focused_border))
                    .border_color(rgb(color.unwrap_or(look.colors.accent)))
            });
            let pane = div()
                .absolute()
                .left(relative(at.x))
                .top(relative(at.y))
                .w(relative(at.width))
                .h(relative(at.height))
                .bg(background(&look))
                .border_color(rgb(divider_color))
                .when(at.x > 0., |pane| pane.border_l(px(divider)))
                .when(at.y > 0., |pane| pane.border_t(px(divider)))
                .children(picture)
                // Inside the border, so that the dividers do not fade.
                .child(
                    div()
                        .size_full()
                        .flex()
                        .flex_col()
                        .when(Some(id) != focused, |content| {
                            content.opacity(1. - look.pane.inactive_dim)
                        })
                        .children(title)
                        .child(div().flex_1().min_h_0().child(view.clone())),
                )
                .children(border)
                .when(targets.contains(&id), |pane| {
                    pane.child(
                        div()
                            .absolute()
                            .inset_0()
                            .border(px(2.))
                            .border_color(shades.yellow),
                    )
                })
                .children(self.copy_card(id, &Shades::new(&look.colors), cx))
                .children(permissions::request_card(
                    Some(id),
                    &self.client,
                    &look.font.family.clone().into(),
                    &Shades::new(&look.colors),
                    cx,
                ));
            Some(pane)
        });
        // Around the middle of the line, which is right of or below where the panes meet.
        let grip_size = DIVIDER_GRIP.max(divider);
        let grip_start = (divider - grip_size) / 2.;
        let grips = self.tabs.active().into_iter().flat_map(|tab| {
            let id = tab.id;
            let dividers = dividers(&tab.layout).into_iter().enumerate();
            dividers.map(move |(index, divider)| {
                let area = divider.area;
                let grip = div()
                    .id(("divider", index))
                    .absolute()
                    .occlude()
                    .on_drag(DividerDrag { tab: id, index }, |_, _, _, cx| {
                        cx.new(|_| Empty)
                    });
                match divider.dir {
                    SplitDir::Right => grip
                        .left(relative(area.x + area.width * divider.ratio))
                        .ml(px(grip_start))
                        .w(px(grip_size))
                        .top(relative(area.y))
                        .h(relative(area.height))
                        .cursor_col_resize(),
                    SplitDir::Down => grip
                        .top(relative(area.y + area.height * divider.ratio))
                        .mt(px(grip_start))
                        .h(px(grip_size))
                        .left(relative(area.x))
                        .w(relative(area.width))
                        .cursor_row_resize(),
                }
            })
        });
        let panes = div()
            .on_drag_move(cx.listener(|this, event, _, cx| this.drag_divider(event, cx)))
            .relative()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .children(panes)
            .children(grips)
            .children(self.tabs.active().is_none().then(|| self.no_tabs(&shades)));
        let center = self.center(panes, &shades, cx);
        let disconnected = "Lost the connection to the mux. Restart null-term to continue.";
        let notices = [
            settings::problem(cx),
            self.disconnected.then(|| disconnected.into()),
        ];
        let has_title_bar = self.titlebar == Titlebar::Integrated;
        let title_bar = has_title_bar.then(|| self.title_bar(window, cx));
        let quick_header = is_quick.then(|| self.quick_header(&shades, cx));
        // The Quick Terminal is small, and only needs it to choose between tabs.
        let has_sidebar = !self.sidebar.hidden && (!is_quick || self.tabs.list().len() > 1);
        let sidebar = has_sidebar.then(|| self.sidebar(&shades, cx));
        let right_sidebar = self.right_sidebar(&shades, cx);
        let status_bar = (!is_quick).then(|| self.status_bar(&shades, window, cx));
        let settings_screen = self.settings_screen(&shades, window, cx);
        div()
            .size_full()
            .flex()
            .flex_col()
            // Translucent panes would show it through.
            .when(backdrop == WindowBackgroundAppearance::Opaque, |window| {
                window.bg(rgb(colors.background))
            })
            .on_action(cx.listener(|this, _: &NewWindow, _, cx| this.open_window(cx)))
            .on_action(cx.listener(|this, _: &MoveToNewWindow, _, cx| this.move_to_new_window(cx)))
            .on_action(cx.listener(|_, _: &ToggleQuickTerminal, _, cx| {
                quick::order(Order::Toggle, cx);
            }))
            .on_action(cx.listener(|this, _: &NewTab, window, cx| this.open_tab(window, cx)))
            .on_action(cx.listener(|this, _: &ChooseShell, window, cx| {
                this.choose_shell(window, cx);
            }))
            .on_action(
                cx.listener(|this, OpenShell(shell): &OpenShell, window, cx| {
                    this.open_shell(shell, window, cx);
                }),
            )
            .on_action(cx.listener(|this, Connect(host): &Connect, window, cx| {
                this.connect(host, window, cx);
            }))
            .on_action(
                cx.listener(|this, OpenRemote(name): &OpenRemote, window, cx| {
                    this.open_remote(name, window, cx);
                }),
            )
            .on_action(cx.listener(|this, snippet: &InsertSnippet, window, cx| {
                this.insert_snippet(&snippet.0, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SuggestCommands, window, cx| {
                if this.palette.is_none() {
                    this.toggle_palette(window, cx);
                }
                if let Some(palette) = &this.palette {
                    palette.view.update(cx, Palette::begin_wish);
                }
            }))
            .on_action(cx.listener(|this, to: &InsertSuggestion, window, cx| {
                if let Some(pane) = this.panes.get(&to.pane) {
                    pane.view
                        .update(cx, |view, cx| view.type_command(&to.command, window, cx));
                }
            }))
            .on_action(cx.listener(|this, forward: &ToggleForward, window, cx| {
                this.toggle_forward(forward, window, cx);
            }))
            .on_action(cx.listener(|this, node: &ConnectNode, window, cx| {
                this.connect_node(node, window, cx);
            }))
            .on_action(cx.listener(|this, service: &OpenService, window, cx| {
                this.open_service(&service.0, window, cx);
            }))
            .on_action(cx.listener(|this, cluster: &SwitchCluster, window, cx| {
                this.switch_cluster(&cluster.0, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ClosePane, window, cx| {
                if let Some(file) = this.files.shown() {
                    this.close_file(file.clone(), window, cx);
                } else if let Some(tab) = this.tabs.active() {
                    this.close(vec![tab.focused], window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SplitRight, window, cx| {
                this.split(SplitDir::Right, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitDown, window, cx| {
                this.split(SplitDir::Down, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.cycle(1, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                this.cycle(-1, window, cx);
            }))
            .on_action(cx.listener(|this, tab: &ActivateTab, window, cx| {
                this.activate(tab.0, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusLeft, window, cx| {
                this.focus_side(Side::Left, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusRight, window, cx| {
                this.focus_side(Side::Right, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusUp, window, cx| {
                this.focus_side(Side::Up, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusDown, window, cx| {
                this.focus_side(Side::Down, window, cx);
            }))
            .on_action(cx.listener(|this, _: &TogglePalette, window, cx| {
                this.toggle_palette(window, cx);
            }))
            .on_action(
                cx.listener(|this, _: &AddHost, window, cx| this.edit_host(None, window, cx)),
            )
            .on_action(cx.listener(|this, _: &AddWorktree, window, cx| {
                this.add_worktree(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleBroadcast, _, cx| this.toggle_broadcast(cx)))
            .on_action(cx.listener(|this, _: &SelectForBroadcast, window, cx| {
                this.select_for_broadcast(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ChooseBroadcastTag, window, cx| {
                this.choose_broadcast_tag(window, cx);
            }))
            .on_action(cx.listener(|this, tag: &BroadcastToTag, _, cx| {
                this.broadcast_to_tag(&tag.0, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleRecording, window, cx| {
                this.toggle_recording(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ChooseRecording, window, cx| {
                let play = |file| Box::new(PlayRecording(file)) as Box<dyn Action>;
                this.choose_recording("Play a recording", play, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ChooseExport, window, cx| {
                let export = |file| Box::new(ExportRecording(file)) as Box<dyn Action>;
                this.choose_recording("Export a recording", export, window, cx);
            }))
            .on_action(
                cx.listener(|this, recording: &ExportRecording, window, cx| {
                    this.export_recording(&recording.0, window, cx);
                }),
            )
            .on_action(cx.listener(|this, recording: &PlayRecording, window, cx| {
                this.play_recording(&recording.0, window, cx);
            }))
            .on_action(cx.listener(|this, _: &NewAgent, window, cx| this.new_agent(window, cx)))
            .on_action(cx.listener(|this, agent: &LaunchAgent, window, cx| {
                this.run_in(agent.dir.clone(), &agent.name, window, cx)
                    .detach();
            }))
            .on_action(
                cx.listener(|this, SendToNew(source, agent): &SendToNew, window, cx| {
                    this.send_to_new(*source, agent, window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &SendToAgent, window, cx| {
                if let Some(source) = this.source(cx) {
                    this.send_to_agent(source, window, cx);
                }
            }))
            .on_action(cx.listener(|this, ask: &AskAgent, window, cx| {
                let (from, what) = (ask.pane, Excerpt::Command(ask.command));
                this.send_to_agent(Source { from, what }, window, cx);
            }))
            .on_action(
                cx.listener(|this, SendTo(source, to): &SendTo, window, cx| {
                    this.send_to(*source, *to, window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &SelectTheme, window, cx| {
                this.select_theme(window, cx);
            }))
            .on_action(cx.listener(|_, _: &NextTheme, _, cx| settings::cycle_theme(1, cx)))
            .on_action(cx.listener(|_, _: &PreviousTheme, _, cx| settings::cycle_theme(-1, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                this.open_settings(window, cx);
            }))
            .on_action(cx.listener(|_, _: &OpenSettingsFile, _, cx| settings::open(cx)))
            .on_action(cx.listener(|_, _: &OpenHelp, _, cx| cx.open_url(HELP)))
            .on_action(cx.listener(|this, _: &About, window, cx| this.about(window, cx)))
            .on_action(cx.listener(|this, _: &RenameTab, window, cx| {
                this.rename_active_tab(window, cx);
            }))
            .on_action(cx.listener(
                |this, OpenSettingsPage(page): &OpenSettingsPage, window, cx| {
                    this.show_settings_page(*page, window, cx);
                },
            ))
            .on_action(cx.listener(|this, Unpair(name): &Unpair, _, cx| {
                this.unpair(name.clone(), cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                this.toggle_sidebar(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleFilePanel, _, cx| {
                this.toggle_panel(Panel::Files, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleChanges, _, cx| {
                this.toggle_panel(Panel::Source(SourceView::Changes), cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleCommits, _, cx| {
                this.toggle_panel(Panel::Source(SourceView::Commits), cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleUsage, _, cx| {
                this.toggle_panel(Panel::Source(SourceView::Usage), cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleAgentPanel, _, cx| {
                this.toggle_panel(Panel::Agent, cx);
            }))
            .children(quick_header)
            .children(title_bar)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .children(sidebar)
                    .child(center)
                    .children(right_sidebar),
            )
            .children(notices.into_iter().flatten().chain(problems).map(|notice| {
                div()
                    .flex_none()
                    .px(px(14.))
                    .py(px(6.))
                    .bg(rgb(colors.foreground))
                    .text_color(rgb(colors.background))
                    .text_size(px(12.))
                    .child(notice)
            }))
            .children(status_bar)
            .children(self.update_badge(cx))
            .children(settings_screen)
            .children(window_border)
            .children(resize_grips(window))
            .children(self.status_menu(&shades, cx))
            .children(self.session_menu(&shades, cx))
            .children(self.rename_dialog(&shades, cx))
            .children(self.host_form.as_ref().map(|form| form.view.clone()))
            .children(self.worktree_form.as_ref().map(|form| form.view.clone()))
            .children(self.teleport_form.as_ref().map(|form| form.view.clone()))
            .children(self.palette.as_ref().map(|palette| palette.view.clone()))
            .children(permissions::request_card(
                None,
                &self.client,
                &appearance.font.family.clone().into(),
                &shades,
                cx,
            ))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{
        gui::{attach, connect},
        keymap,
        palette::shortcut,
        windows,
    };
    use config::{Command, Config};
    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, point};
    use mux_protocol::{SplitTree, TextPoint, TextRange};
    use std::{
        thread,
        time::{Duration, Instant},
    };

    /// Only a failing test waits this long. On a busy machine a shell can take over 20 seconds to
    /// start.
    const PATIENCE: Duration = Duration::from_secs(60);
    /// Where the first terminal starts.
    const TOP: f32 = TITLE_BAR_HEIGHT + PANE_TITLE_HEIGHT;
    const LEFT: f32 = bars::SIDEBAR_WIDTH;
    const RIGHT: f32 = crate::file_panel::WIDTH;

    fn key(on_mac: &'static str, elsewhere: &'static str) -> &'static str {
        if cfg!(target_os = "macos") {
            on_mac
        } else {
            elsewhere
        }
    }

    /// A shell that is still starting can count as busy.
    fn confirm_closing(cx: &mut VisualTestContext) {
        if cx.has_pending_prompt() {
            cx.simulate_prompt_answer("Close");
        }
    }

    /// Waits until the tabs hold this many panes each, with `focused` (tab, pane) in front.
    fn wait_for(
        workspace: &Entity<Workspace>,
        cx: &mut VisualTestContext,
        counts: &[usize],
        focused: (usize, usize),
    ) {
        let start = Instant::now();
        loop {
            cx.run_until_parked();
            confirm_closing(cx);
            let (shown, front) = cx.update(|window, cx| {
                let this = workspace.read(cx);
                let list = this.tabs.list();
                let shown: Vec<_> = list.iter().map(|tab| tab.layout.panes().len()).collect();
                let front = this.tabs.active().and_then(|active| {
                    let tab = list.iter().position(|tab| tab.id == active.id)?;
                    let panes = active.layout.panes();
                    let pane = panes.iter().position(|pane| *pane == active.focused)?;
                    let view = &this.panes.get(&active.focused)?.view;
                    let has_keys = view.focus_handle(cx).is_focused(window);
                    has_keys.then_some((tab, pane))
                });
                (shown, front)
            });
            if shown == counts && front == Some(focused) {
                return;
            }
            assert!(
                start.elapsed() < PATIENCE,
                "wanted {counts:?} {focused:?}, got {shown:?} {front:?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait_for_windows(cx: &mut TestAppContext, count: usize) -> Vec<AnyWindowHandle> {
        let start = Instant::now();
        loop {
            cx.run_until_parked();
            let windows = cx.windows();
            if windows.len() == count {
                return windows;
            }
            let open = windows.len();
            for window in windows {
                confirm_closing(&mut VisualTestContext::from_window(window, cx));
            }
            assert!(
                start.elapsed() < PATIENCE,
                "wanted {count} windows, got {open}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn enter(
        window: AnyWindowHandle,
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, VisualTestContext) {
        let workspace = window.downcast::<Workspace>().unwrap().root(cx).unwrap();
        let mut cx = VisualTestContext::from_window(window, cx);
        cx.update(|window, _| window.activate_window());
        (workspace, cx)
    }

    /// Call once the mux has ended. A layout that still has tabs would open the window again.
    fn remove_window(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
        let start = Instant::now();
        while !workspace.read_with(cx, |this, _| this.tabs.list().is_empty()) {
            assert!(start.elapsed() < PATIENCE, "the tabs are still there");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
    }

    /// Opens the GUI on a mux of its own.
    fn start(name: &str, cx: &mut TestAppContext) -> (Arc<Client>, thread::JoinHandle<()>) {
        // The mux answers from other threads.
        cx.executor().allow_parking();
        let socket = format!("nt-gui-{name}-{}.sock", std::process::id());
        let socket = std::env::temp_dir().join(socket);
        let listener = ipc::Listener::bind(&socket).unwrap();
        let path = socket.clone();
        let mux = thread::spawn(move || mux::serve(listener, path, PATIENCE));
        let (client, events) = connect(&socket).unwrap();
        let client = Arc::new(client);
        let state = attach(&client).unwrap();
        cx.update(|cx| {
            terminal_view::init(cx);
            crate::file_view::init(cx);
            keymap::init(cx);
            notifications::init(client.clone(), cx);
            crate::gui::handle_quitting(&client, cx);
            windows::open(client.clone(), state, events, cx);
        });
        (client, mux)
    }

    #[gpui::test]
    fn a_restart_brings_the_windows_back(cx: &mut TestAppContext) {
        let (client, mux) = start("restart", cx);
        let first = wait_for_windows(cx, 1)[0];
        let (workspace, mut in_first) = enter(first, cx);
        wait_for(&workspace, &mut in_first, &[1], (0, 0));
        in_first.simulate_keystrokes(key("cmd-d", "ctrl-shift-d"));
        wait_for(&workspace, &mut in_first, &[2], (0, 1));
        in_first.simulate_keystrokes(key("cmd-t", "ctrl-shift-t"));
        wait_for(&workspace, &mut in_first, &[2, 1], (1, 0));
        in_first.simulate_keystrokes(key("cmd-1", "alt-1"));
        wait_for(&workspace, &mut in_first, &[2, 1], (0, 1));
        in_first.simulate_resize(gpui::size(px(700.), px(500.)));
        let look = |workspace: &Entity<Workspace>, cx: &mut VisualTestContext| {
            cx.update(|window, cx| workspace.read(cx).state(window, cx))
        };
        let before = look(&workspace, &mut in_first);
        assert_eq!(before.bounds[2..], [700., 500.]);

        let mut restarted = cx.expect_restart();
        cx.update(|cx| quick::order(Order::Restart, cx));
        let start = Instant::now();
        while restarted.try_recv().unwrap().is_none() {
            assert!(start.elapsed() < PATIENCE, "it did not restart");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }

        // Stands in for the new process.
        let socket = format!("nt-gui-restart-{}.sock", std::process::id());
        let (next, events) = connect(&std::env::temp_dir().join(socket)).unwrap();
        let next = Arc::new(next);
        let state = attach(&next).unwrap();
        cx.update(|cx| windows::open(next.clone(), state, events, cx));
        let windows = wait_for_windows(cx, 2);
        let second = windows.into_iter().find(|window| *window != first).unwrap();
        let (restored, mut in_second) = enter(second, cx);
        wait_for(&restored, &mut in_second, &[2, 1], (0, 1));
        assert_eq!(look(&restored, &mut in_second), before);

        // The mux ends only for its last GUI.
        cx.update(|cx| cx.set_global(crate::gui::Restarting));
        client.request(Request::Detach, |_| {});
        let start = Instant::now();
        while !mux.is_finished() {
            assert!(start.elapsed() < PATIENCE, "the mux is still running");
            next.call(Request::Shutdown).ok();
            thread::sleep(Duration::from_millis(10));
        }
        mux.join().unwrap();
    }

    #[gpui::test]
    fn an_update_waits_for_the_user(cx: &mut TestAppContext) {
        let (client, mux) = start("update", cx);
        let first = wait_for_windows(cx, 1)[0];
        let (workspace, mut in_first) = enter(first, cx);
        wait_for(&workspace, &mut in_first, &[1], (0, 0));
        assert!(in_first.debug_bounds("update-badge").is_none());

        let (retry, mut retries) = futures::channel::mpsc::unbounded();
        in_first.update(|_, cx| {
            cx.set_global(Update {
                status: Status::Failed("no space".into()),
                retry,
                app: Some("/nowhere/null-term.app".into()),
            });
        });
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(name).expect(name);
            cx.simulate_click(bounds.center(), Modifiers::default());
            cx.run_until_parked();
        };
        click("update-badge", &mut in_first);
        click("update-retry", &mut in_first);
        assert!(retries.try_recv().is_ok());
        // Tells that it looks, and has nothing to open.
        in_first.update(|_, cx| assert_eq!(update::status(cx), Status::Checking));
        click("update-badge", &mut in_first);
        assert!(in_first.debug_bounds("update-panel").is_none());
        in_first.update(|_, cx| {
            update::check(cx);
            assert!(retries.try_recv().is_err(), "it already looks");
            cx.global_mut::<Update>().status = Status::Newest;
            update::check(cx);
            assert!(retries.try_recv().is_ok());
        });

        in_first.update(|_, cx| {
            cx.global_mut::<Update>().status = Status::Updated("9.0.0".into());
        });
        click("update-badge", &mut in_first);
        assert!(in_first.debug_bounds("update-panel").is_none());

        in_first.update(|_, cx| {
            cx.global_mut::<Update>().status = Status::Available {
                version: "9.0.0".into(),
                notes: "Faster.".into(),
            };
        });
        click("update-badge", &mut in_first);
        assert!(in_first.debug_bounds("update-restart").is_none());
        click("update-copy", &mut in_first);
        let copied = in_first.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(copied.as_deref(), Some(update::UPGRADE_COMMAND));
        click("update-badge", &mut in_first);

        in_first.update(|_, cx| {
            cx.global_mut::<Update>().status = Status::Ready {
                version: "9.0.0".into(),
                notes: "Faster.".into(),
                unpacked: "/nowhere/new.app".into(),
                speaks_to_mux: true,
            };
        });
        in_first.run_until_parked();
        let full = in_first.debug_bounds("update-badge").unwrap();
        assert!(in_first.debug_bounds("update-panel").is_none());
        click("update-badge", &mut in_first);
        assert!(in_first.debug_bounds("update-panel").is_some());
        click("update-later", &mut in_first);
        assert!(in_first.debug_bounds("update-panel").is_none());
        let small = in_first.debug_bounds("update-badge").unwrap();
        assert!(small.size.width < full.size.width);

        let mut restarted = in_first.expect_restart();
        click("update-badge", &mut in_first);
        click("update-restart", &mut in_first);
        let start = Instant::now();
        while restarted.try_recv().unwrap().is_none() {
            assert!(start.elapsed() < PATIENCE, "it did not restart");
            in_first.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn a_right_click_renames_and_closes_sessions(cx: &mut TestAppContext) {
        let (client, mux) = start("rename", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        cx.dispatch_action(NewTab);
        wait_for(&workspace, cx, &[1, 1], (1, 0));
        let choose = |item: &'static str, cx: &mut VisualTestContext| {
            let row = cx.debug_bounds("tab-0").unwrap().center();
            cx.simulate_mouse_down(row, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_up(row, MouseButton::Right, Modifiers::none());
            cx.run_until_parked();
            let item = cx.debug_bounds(item).expect("a menu").center();
            cx.simulate_click(item, Modifiers::none());
            cx.run_until_parked();
            assert!(cx.debug_bounds("session-menu").is_none());
        };
        let wait_for_name = |expected: Option<&str>, cx: &mut VisualTestContext| {
            let begin = Instant::now();
            loop {
                cx.run_until_parked();
                let name = workspace.read_with(cx, |this, _| this.tabs.list()[0].name.clone());
                if name.as_deref() == expected {
                    break;
                }
                assert!(begin.elapsed() < PATIENCE, "it is called {name:?}");
                thread::sleep(Duration::from_millis(10));
            }
        };

        // The menu is for the row under the mouse, not for the active session.
        choose("session-rename", cx);
        cx.simulate_input("  build ");
        cx.simulate_keystrokes("enter");
        wait_for_name(Some("build"), cx);
        let titles = workspace.read_with(cx, |this, cx| {
            let tabs = this.tabs.list().iter();
            tabs.map(|tab| this.title(tab, cx)).collect::<Vec<_>>()
        });
        assert_eq!(titles[0], "build");
        assert_ne!(titles[1], "build");
        assert!(cx.debug_bounds("rename-session").is_none());

        // Escape keeps the name, and an empty one goes back to the title.
        choose("session-rename", cx);
        cx.simulate_input("other");
        cx.simulate_keystrokes("escape");
        wait_for_name(Some("build"), cx);
        choose("session-rename", cx);
        cx.simulate_keystrokes(key("cmd-a", "ctrl-a"));
        cx.simulate_keystrokes("backspace enter");
        wait_for_name(None, cx);

        choose("session-close", cx);
        let begin = Instant::now();
        while workspace.read_with(cx, |this, _| this.tabs.list().len()) > 1 {
            cx.run_until_parked();
            confirm_closing(cx);
            assert!(begin.elapsed() < PATIENCE, "it did not close");
            thread::sleep(Duration::from_millis(10));
        }

        let button = cx.debug_bounds("open-settings").unwrap().center();
        cx.simulate_click(button, Modifiers::none());
        cx.run_until_parked();
        assert!(workspace.read_with(cx, |this, _| this.settings.is_some()));
        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn the_sidebar_shows_changes_and_commits(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-source-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let git = |arguments: &[&str]| {
            let mut git = std::process::Command::new("git");
            git.arg("-C").arg(&dir);
            git.args(["-c", "user.name=a", "-c", "user.email=a@b"]);
            git.args(["-c", "commit.gpgsign=false"]).args(arguments);
            assert!(git.status().unwrap().success());
        };
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-qm", "first"]);
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();

        let (client, mux) = start("source", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let id = workspace.read_with(cx, |this, _| this.id);
        let told = format!("printf '\\033]7;file://{}\\007'; exec cat", dir.display());
        let request = Request::SpawnPane {
            target: SpawnTarget::NewTab { window: Some(id) },
            cmd: Some(vec!["/bin/sh".into(), "-c".into(), told]),
            cwd: None,
            cwd_from: None,
            host: None,
            env: Vec::new(),
            size: INITIAL_SIZE,
        };
        let Ok(Response::Pane(pane)) = client.call(request) else {
            panic!("no pane");
        };
        wait_for(&workspace, cx, &[1, 1], (0, 0));
        let wait = |name: &'static str, cx: &mut VisualTestContext| {
            let begin = Instant::now();
            cx.run_until_parked();
            while cx.debug_bounds(name).is_none() {
                assert!(begin.elapsed() < PATIENCE, "no {name}");
                thread::sleep(Duration::from_millis(10));
                cx.run_until_parked();
            }
        };
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            wait(name, cx);
            let at = cx.debug_bounds(name).unwrap().center();
            cx.simulate_click(at, Modifiers::none());
            cx.run_until_parked();
        };
        workspace.update_in(cx, |this, window, cx| {
            this.tabs.focus(pane);
            this.show_active(window, cx);
        });
        let rows = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |this, cx| this.source_panel.read(cx).row_count())
        };

        // A file opens and closes with a click.
        click("panel-changes", cx);
        wait("source-file-0", cx);
        assert_eq!(rows(cx), 1);
        click("source-fold-0", cx);
        assert_eq!(rows(cx), 4, "the head and two lines");
        click("source-fold-0", cx);
        assert_eq!(rows(cx), 1);

        // An agent makes changes without the shell telling.
        std::fs::write(dir.join("b.txt"), "new\n").unwrap();
        let begin = Instant::now();
        while rows(cx) != 2 {
            assert!(begin.elapsed() < PATIENCE, "the new file is missing");
            cx.executor().advance_clock(Duration::from_secs(60));
            thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }

        click("panel-commits", cx);
        click("source-commit-0", cx);
        wait("source-file-0", cx);
        click("source-back", cx);
        wait("source-commit-0", cx);

        click("panel-usage", cx);
        wait("source-note", cx);
        // The button in the title bar closes whatever is open.
        click("toggle-panel", cx);
        assert!(cx.debug_bounds("source-panel").is_none());

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn files_open_in_place_of_the_terminals(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let git = |arguments: &[&str]| {
            let mut git = std::process::Command::new("git");
            git.arg("-C").arg(&dir);
            git.args(["-c", "user.name=a", "-c", "user.email=a@b"]);
            git.args(["-c", "commit.gpgsign=false"]).args(arguments);
            assert!(git.status().unwrap().success());
        };
        let path = dir.join("a.txt");
        let on_disk = || std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, "one\n").unwrap();
        image::RgbaImage::new(2, 2).save(dir.join("b.png")).unwrap();
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-qm", "first"]);

        let (client, mux) = start("files", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let id = workspace.read_with(cx, |this, _| this.id);
        let told = format!("printf '\\033]7;file://{}\\007'; exec cat", dir.display());
        let request = Request::SpawnPane {
            target: SpawnTarget::NewTab { window: Some(id) },
            cmd: Some(vec!["/bin/sh".into(), "-c".into(), told]),
            cwd: None,
            cwd_from: None,
            host: None,
            env: Vec::new(),
            size: INITIAL_SIZE,
        };
        let Ok(Response::Pane(pane)) = client.call(request) else {
            panic!("no pane");
        };
        wait_for(&workspace, cx, &[1, 1], (0, 0));
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            let begin = Instant::now();
            cx.run_until_parked();
            while cx.debug_bounds(name).is_none() {
                assert!(begin.elapsed() < PATIENCE, "no {name}");
                thread::sleep(Duration::from_millis(10));
                cx.run_until_parked();
            }
            let at = cx.debug_bounds(name).unwrap().center();
            cx.simulate_click(at, Modifiers::none());
            cx.run_until_parked();
        };
        let shown = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |this, cx| {
                let file = this.files.shown()?.read(cx);
                Some((file.content(cx), file.is_edited()))
            })
        };
        let text = |text: &str, is_edited| Some((("text", text.to_owned()), is_edited));
        let terminal_has_focus = |cx: &mut VisualTestContext| {
            workspace.update_in(cx, |this, window, cx| {
                let view = &this.panes[&pane].view;
                view.focus_handle(cx).contains_focused(window, cx)
            })
        };
        let save = key("cmd-s", "ctrl-s");
        let close = key("cmd-w", "ctrl-shift-w");
        workspace.update_in(cx, |this, window, cx| {
            this.tabs.focus(pane);
            this.show_active(window, cx);
        });

        // Typing goes to the file, not to the terminal behind it.
        click("local-file-a.txt", cx);
        assert_eq!(shown(cx), text("one\n", false));
        assert!(!terminal_has_focus(cx));
        cx.simulate_input("x");
        assert_eq!(shown(cx), text("xone\n", true));
        assert_eq!(on_disk(), "one\n");
        cx.simulate_keystrokes(save);
        cx.run_until_parked();
        assert_eq!(on_disk(), "xone\n");
        assert_eq!(shown(cx), text("xone\n", false));

        // What others write shows up, unless something is not saved.
        std::fs::write(&path, "two\n").unwrap();
        cx.executor().advance_clock(Duration::from_secs(4));
        cx.run_until_parked();
        assert_eq!(shown(cx), text("two\n", false));
        cx.simulate_keystrokes(key("cmd-a", "ctrl-a"));
        cx.simulate_input("mine");
        std::fs::write(&path, "three\n").unwrap();
        cx.executor().advance_clock(Duration::from_secs(4));
        cx.run_until_parked();
        assert_eq!(shown(cx), text("mine", true));
        cx.simulate_keystrokes(save);
        cx.run_until_parked();
        assert!(cx.debug_bounds("file-problem").is_some());
        assert_eq!(on_disk(), "three\n");
        click("file-replace", cx);
        assert_eq!(on_disk(), "mine");
        assert!(cx.debug_bounds("file-problem").is_none());

        // The terminals come back with their tab.
        click("file-tab-0", cx);
        assert_eq!(shown(cx), None);
        assert!(terminal_has_focus(cx));
        click("file-tab-1", cx);
        assert_eq!(shown(cx), text("mine", false));

        // Closing asks about what is not saved.
        cx.simulate_input("y");
        cx.simulate_keystrokes(close);
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(shown(cx).is_some_and(|(_, is_edited)| is_edited));
        cx.simulate_keystrokes(close);
        cx.simulate_prompt_answer("Don't Save");
        cx.run_until_parked();
        assert_eq!(shown(cx), None);
        assert!(cx.debug_bounds("file-tabs").is_none());
        assert!(terminal_has_focus(cx));
        assert_eq!(on_disk(), "mine");

        // Quitting asks as well.
        click("local-file-a.txt", cx);
        cx.simulate_input("z");
        let has_quit = std::rc::Rc::new(std::cell::Cell::new(false));
        for (answer, quits) in [("Cancel", false), ("Don't Save", true)] {
            let quit = has_quit.clone();
            cx.update(|_, cx| after_files(cx, move |_| quit.set(true)));
            cx.run_until_parked();
            assert!(cx.has_pending_prompt());
            cx.simulate_prompt_answer(answer);
            cx.run_until_parked();
            assert_eq!(has_quit.get(), quits);
        }

        click("local-file-b.png", cx);
        let kind = |cx: &mut VisualTestContext| shown(cx).map(|((kind, _), _)| kind);
        assert_eq!(kind(cx), Some("picture"));
        cx.simulate_keystrokes(close);
        cx.run_until_parked();

        // Changes are read-only, and lead to the file.
        click("panel-changes", cx);
        click("source-file-0", cx);
        assert_eq!(kind(cx), Some("changes"));
        cx.simulate_input("q");
        cx.simulate_keystrokes(save);
        cx.run_until_parked();
        assert_eq!(on_disk(), "mine");
        assert_eq!(kind(cx), Some("changes"));
        click("file-open", cx);
        assert_eq!(shown(cx), text("mine", false));

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn windows_open_and_close_on_their_own(cx: &mut TestAppContext) {
        let (client, mux) = start("windows", cx);
        let first = wait_for_windows(cx, 1)[0];
        let (workspace, mut in_first) = enter(first, cx);
        wait_for(&workspace, &mut in_first, &[1], (0, 0));
        in_first.simulate_keystrokes(key("cmd-n", "ctrl-shift-n"));
        let windows = wait_for_windows(cx, 2);
        let second = windows.into_iter().find(|window| *window != first).unwrap();
        let (other, mut in_second) = enter(second, cx);
        wait_for(&other, &mut in_second, &[1], (0, 0));
        in_second.simulate_keystrokes(key("cmd-t", "ctrl-shift-t"));
        wait_for(&other, &mut in_second, &[1, 1], (1, 0));
        wait_for(&workspace, &mut in_first, &[1], (0, 0));

        // A pane keeps its title in another window.
        let pane = workspace.update(cx, |this, _| this.tabs.active().unwrap().focused);
        let id = other.update(cx, |this, _| this.id);
        client
            .call(Request::Input {
                pane,
                data: b"printf '\\033]2;moved\\007'; cat\n".to_vec(),
            })
            .unwrap();
        let start = Instant::now();
        while workspace.update(cx, |this, _| this.panes[&pane].program.title != "moved") {
            assert!(
                start.elapsed() < PATIENCE,
                "the title did not arrive, the screen shows:\n{}",
                screen(&client, pane)
            );
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        client
            .call(Request::MovePane {
                pane,
                target: SpawnTarget::NewTab { window: Some(id) },
            })
            .unwrap();
        assert_eq!(wait_for_windows(cx, 1), [second]);
        wait_for(&other, &mut in_second, &[1, 1, 1], (1, 0));
        other.update(cx, |this, _| {
            assert_eq!(this.panes[&pane].program.title, "moved")
        });

        // The close button ends the window's programs, which the mux then reports.
        assert!(!in_second.simulate_close());
        wait_for_windows(cx, 0);
        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn quitting_asks_while_a_program_runs(cx: &mut TestAppContext) {
        let (client, mux) = start("quit-asks", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let pane = workspace.read_with(cx, |this, _| this.focused_pane().unwrap());
        let has_quit = std::rc::Rc::new(std::cell::Cell::new(false));
        let quit = |cx: &mut VisualTestContext| {
            let quit = has_quit.clone();
            cx.update(|_, cx| after_programs(&client, "Quit", cx, move |_| quit.set(true)));
            let start = Instant::now();
            while !has_quit.get() && !cx.has_pending_prompt() {
                assert!(start.elapsed() < PATIENCE, "nothing happened");
                cx.run_until_parked();
                thread::sleep(Duration::from_millis(10));
            }
        };

        // A shell that is still starting can count as busy, so only the text tells. The quotes keep
        // the echoed command from matching.
        let data = b"/bin/sh -c 'echo rea\"\"dy; exec cat'\r".to_vec();
        client.call(Request::Input { pane, data }).unwrap();
        wait_for_text(&client, pane, "ready", cx);
        #[cfg(target_os = "macos")]
        cx.update(|_, cx| assert!(!crate::gui::quits_at_once(&client, true, cx)));
        for (answer, quits) in [("Cancel", false), ("Quit", true)] {
            quit(cx);
            assert!(cx.has_pending_prompt());
            cx.simulate_prompt_answer(answer);
            cx.run_until_parked();
            assert_eq!(has_quit.get(), quits);
        }

        // A waiting shell is nothing to ask about.
        has_quit.set(false);
        let data = vec![3];
        client.call(Request::Input { pane, data }).unwrap();
        let start = Instant::now();
        while client.call(Request::CheckShutdown).is_err() {
            assert!(start.elapsed() < PATIENCE, "the shell is still busy");
            thread::sleep(Duration::from_millis(10));
        }
        quit(cx);
        assert!(has_quit.get() && !cx.has_pending_prompt());
        #[cfg(target_os = "macos")]
        cx.update(|_, cx| assert!(crate::gui::quits_at_once(&client, false, cx)));

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn closing_the_last_window_can_keep_its_sessions(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-keep-alive-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), "[mux]\nkeep_alive = true\n").unwrap();
        let (client, mux) = start("keep-alive", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let first = wait_for_windows(cx, 1)[0];
        let (workspace, mut in_first) = enter(first, cx);
        wait_for(&workspace, &mut in_first, &[1], (0, 0));
        in_first.simulate_keystrokes(key("cmd-n", "ctrl-shift-n"));
        let windows = wait_for_windows(cx, 2);
        let second = windows.into_iter().find(|window| *window != first).unwrap();
        let (other, mut in_second) = enter(second, cx);
        wait_for(&other, &mut in_second, &[1], (0, 0));

        // Only the last window stands for the whole app.
        assert!(!in_second.simulate_close());
        assert_eq!(wait_for_windows(cx, 1), [first]);

        assert!(!in_first.simulate_close());
        let pane = workspace.update(cx, |this, _| this.focused_pane().unwrap());
        let start = Instant::now();
        loop {
            cx.run_until_parked();
            let Response::State { panes, windows, .. } = client.call(Request::GetState).unwrap()
            else {
                panic!("not the state");
            };
            assert_eq!(panes.iter().map(|pane| pane.id).collect::<Vec<_>>(), [pane]);
            // Saved for the next start, just before the app quits.
            if windows.len() == 1 {
                break;
            }
            assert!(start.elapsed() < PATIENCE, "the window was not saved");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!workspace.update(cx, |this, _| this.is_closing()));

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn the_quick_terminal_keeps_its_programs_while_hidden(cx: &mut TestAppContext) {
        let (client, mux) = start("quick", cx);
        let first = wait_for_windows(cx, 1)[0];
        let (workspace, mut in_first) = enter(first, cx);
        wait_for(&workspace, &mut in_first, &[1], (0, 0));
        let show = |cx: &mut TestAppContext| {
            cx.update(|cx| quick::order(Order::Toggle, cx));
            let windows = wait_for_windows(cx, 2);
            let quick = windows.into_iter().find(|window| *window != first).unwrap();
            let (quick, mut in_quick) = enter(quick, cx);
            wait_for(&quick, &mut in_quick, &[1], (0, 0));
            let (id, pane) = quick.update(cx, |this, _| (this.id, this.focused_pane().unwrap()));
            assert_eq!(id, QUICK_WINDOW);
            (pane, in_quick)
        };
        let (pane, _) = show(cx);
        // As `null-term quick toggle` does.
        client.call(Request::ToggleQuick).unwrap();
        assert_eq!(wait_for_windows(cx, 1), [first]);
        assert!(cx.update(|cx| quick::has_tabs(cx)));

        // It is the same shell, and hides again when another window gets the keyboard.
        assert_eq!(show(cx).0, pane);
        enter(first, cx);
        assert_eq!(wait_for_windows(cx, 1), [first]);

        // A click on a notification of a hidden pane shows it.
        cx.update(|cx| quick::order(Order::Reveal(pane), cx));
        wait_for_windows(cx, 2);
        cx.update(|cx| quick::order(Order::Hide, cx));
        wait_for_windows(cx, 1);

        let (_, mut in_quick) = show(cx);
        in_quick.dispatch_action(MoveToNewWindow);
        let start = Instant::now();
        while cx.update(|cx| quick::has_tabs(cx)) {
            assert!(start.elapsed() < PATIENCE, "the pane did not move");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        let windows = wait_for_windows(cx, 2);
        let moved = windows.into_iter().find(|window| *window != first).unwrap();
        let (moved, _) = enter(moved, cx);
        moved.update(cx, |this, _| {
            assert_ne!(this.id, QUICK_WINDOW);
            assert_eq!(this.focused_pane(), Some(pane));
        });
        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    fn screen(client: &Client, pane: PaneId) -> String {
        let Ok(Response::Frame(frame)) = client.call(Request::GetFrame { pane, since: 0 }) else {
            return "nothing, the pane is gone".into();
        };
        let row = |row: &mux_protocol::Row| -> String {
            row.runs.iter().map(|run| run.text.as_str()).collect()
        };
        let rows: Vec<_> = frame.changed.iter().map(|(_, line)| row(line)).collect();
        rows.join("\n").trim_end().into()
    }

    /// Waits until the window has `text` as well, which comes later than in the mux.
    fn wait_until_shown(
        workspace: &Entity<Workspace>,
        pane: PaneId,
        text: &str,
        cx: &mut VisualTestContext,
    ) {
        let start = Instant::now();
        loop {
            let shown = workspace.read_with(cx, |this, cx| this.panes[&pane].view.read(cx).text());
            if shown.contains(text) {
                return;
            }
            assert!(start.elapsed() < PATIENCE, "{text} is not shown:\n{shown}");
            thread::sleep(Duration::from_millis(10));
            // Nothing else draws in tests, and the view fetches once per frame.
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
        }
    }

    /// Waits until the screen of `pane` shows `text`, and returns how far up it is scrolled.
    fn wait_for_text(client: &Client, pane: PaneId, text: &str, cx: &mut VisualTestContext) -> u32 {
        let start = Instant::now();
        loop {
            cx.run_until_parked();
            let request = Request::GetFrame { pane, since: 0 };
            let Ok(Response::Frame(frame)) = client.call(request) else {
                panic!("the pane is gone");
            };
            // In one piece, as a long line goes on in the next row.
            let runs = frame.changed.iter().flat_map(|(_, row)| &row.runs);
            let shown: String = runs.map(|run| run.text.as_str()).collect();
            if shown.contains(text) {
                return frame.scroll.offset;
            }
            assert!(
                start.elapsed() < PATIENCE,
                "{text} is not on screen:\n{}",
                screen(client, pane)
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[gpui::test]
    fn rules_follow_the_focused_pane_and_its_program(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-rules-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rules = r#"
            [[appearance.rules]]
            when.focused = false
            profile.font.size = 20
            [[appearance.rules]]
            when.process = "cat"
            profile.font.size = 30
        "#;
        std::fs::write(dir.join("config.toml"), rules).unwrap();
        let (client, mux) = start("rules", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        let sizes = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |this, cx| {
                let panes = this.tabs.active().unwrap().layout.panes();
                let size = |pane| this.panes[pane].view.read(cx).look().font.size;
                panes.iter().map(size).collect::<Vec<_>>()
            })
        };
        wait_for(&workspace, cx, &[1], (0, 0));
        assert_eq!(sizes(cx), [13.]);
        cx.simulate_keystrokes(key("cmd-d", "ctrl-shift-d"));
        wait_for(&workspace, cx, &[2], (0, 1));
        assert_eq!(sizes(cx), [20., 13.]);
        cx.simulate_keystrokes(key("cmd-alt-left", "ctrl-alt-left"));
        wait_for(&workspace, cx, &[2], (0, 0));
        assert_eq!(sizes(cx), [13., 20.]);

        // Windows does not tell which program has the terminal.
        if cfg!(unix) {
            let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
            let data = b"cat\r".to_vec();
            client.call(Request::Input { pane, data }).unwrap();
            let start = Instant::now();
            while sizes(cx) != [30., 20.] {
                assert!(
                    start.elapsed() < PATIENCE,
                    "the rule for cat did not apply, the screen shows:\n{}",
                    screen(&client, pane)
                );
                cx.run_until_parked();
                thread::sleep(Duration::from_millis(10));
            }
        }

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn notifications_lead_back_to_their_pane(cx: &mut TestAppContext) {
        let (client, mux) = start("notifications", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        cx.simulate_keystrokes(key("cmd-t", "ctrl-shift-t"));
        wait_for(&workspace, cx, &[1, 1], (1, 0));

        // The hidden tab is marked, but nothing pops up while the window is in front.
        let data = b"printf '\\033]9;done\\007'\r".to_vec();
        client.call(Request::Input { pane, data }).unwrap();
        let marked = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |this, _| this.panes[&pane].attention)
        };
        let start = Instant::now();
        while !marked(cx) {
            assert!(start.elapsed() < PATIENCE, "the tab is not marked");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        let finish = |cx: &mut VisualTestContext| {
            let event = Some(Event::CommandFinished {
                pane,
                command: "make".into(),
                exit_code: Some(0),
                duration_ms: 12_000,
            });
            workspace.update_in(cx, |this, window, cx| this.handle_event(&event, window, cx));
        };
        finish(cx);
        assert_eq!(cx.shown_system_notifications(), []);

        cx.deactivate_window();
        // Together these are the whole day.
        let dir = std::env::temp_dir().join(format!("nt-quiet-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let hours = |hours: &str, cx: &mut VisualTestContext| {
            let text = format!("[notifications]\nquiet_hours = \"{hours}\"");
            std::fs::write(dir.join("config.toml"), text).unwrap();
            cx.update(|_, cx| settings::init(dir.clone(), |_| {}, cx));
            finish(cx);
            cx.shown_system_notifications().len()
        };
        let shown = [hours("00:00-12:00", cx), hours("12:00-00:00", cx)];
        assert_eq!(shown[1], 1, "one of them is over, and the other is not");
        std::fs::remove_dir_all(&dir).unwrap();
        cx.update(|_, cx| settings::init(dir.clone(), |_| {}, cx));
        finish(cx);
        let shown = cx.shown_system_notifications();
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[0].body, "make");
        cx.simulate_system_notification_response(gpui::SystemNotificationResponse {
            tag: shown[0].tag.clone(),
            action_id: None,
        });
        wait_for(&workspace, cx, &[1, 1], (0, 0));
        assert!(!marked(cx));

        // An agent in a hidden tab marks it as well, and its row in the sidebar leads there.
        cx.simulate_keystrokes(key("cmd-t", "ctrl-shift-t"));
        wait_for(&workspace, cx, &[1, 1, 1], (2, 0));
        let event = Some(Event::AgentChanged {
            pane,
            agent: Some(mux_protocol::AgentStatus {
                state: AgentState::WaitingInput,
                app: Some("codex".into()),
                message: String::new(),
            }),
        });
        workspace.update_in(cx, |this, window, cx| this.handle_event(&event, window, cx));
        cx.run_until_parked();
        assert!(marked(cx));
        let row = cx.debug_bounds(format!("agent-{pane}").leak()).unwrap();
        cx.simulate_click(row.center(), gpui::Modifiers::default());
        wait_for(&workspace, cx, &[1, 1, 1], (0, 0));
        assert!(!marked(cx));

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn the_file_panel_works_in_a_window_of_a_host(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-there-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (first, second) = (dir.join("first"), dir.join("second"));
        for (folder, file) in [(&first, "one.txt"), (&second, "two.txt")] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join(file), "").unwrap();
        }
        std::fs::write(dir.join("new.txt"), "from here").unwrap();
        let there = Host {
            // Waits for the button, so that something can stand in for `ssh`.
            danger: true,
            ..Host::named("nt-there".into())
        };
        cx.executor().allow_parking();
        let files = remote::FileMux::start(dir.join("files")).unwrap();
        cx.update(|cx| remote::init(Some(there), files, cx));
        let (client, mux) = start("there", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let id = workspace.read_with(cx, |this, _| this.id);
        let told = format!("printf '\\033]7;file://{}\\007'; exec cat", first.display());
        let request = Request::SpawnPane {
            target: SpawnTarget::NewTab { window: Some(id) },
            cmd: Some(vec!["/bin/sh".into(), "-c".into(), told]),
            cwd: None,
            cwd_from: None,
            host: None,
            env: Vec::new(),
            size: INITIAL_SIZE,
        };
        let Ok(Response::Pane(pane)) = client.call(request) else {
            panic!("no pane");
        };
        let wait = |what: &str,
                    is_so: &dyn Fn(&mut VisualTestContext) -> bool,
                    cx: &mut VisualTestContext| {
            let begin = Instant::now();
            while !is_so(cx) {
                assert!(begin.elapsed() < PATIENCE, "{what}");
                thread::sleep(Duration::from_millis(10));
                cx.run_until_parked();
            }
        };
        let is_in = |folder: &std::path::Path, cx: &mut VisualTestContext| {
            workspace.read_with(cx, |this, _| {
                let pane = this.panes.get(&pane);
                pane.is_some_and(|pane| pane.program.cwd.as_deref() == Some(folder))
            })
        };
        wait("no folder", &|cx| is_in(&first, cx), cx);
        workspace.update_in(cx, |this, window, cx| {
            this.tabs.focus(pane);
            this.show_active(window, cx);
            this.show_panel(Some(Panel::Files), cx);
        });
        let servers = [
            "/usr/libexec/sftp-server",
            "/usr/lib/openssh/sftp-server",
            "/usr/lib/ssh/sftp-server",
            "/usr/libexec/openssh/sftp-server",
        ];
        let server = servers.iter().find(|path| PathBuf::from(path).exists());
        let server = server.expect("OpenSSH has an SFTP server").to_string();
        workspace.update(cx, |this, cx| {
            let files = this.remote_files.get("nt-there").expect("a panel").clone();
            files.update(cx, |files, _| files.set_argv(vec![server], None));
        });
        let shows =
            |name: &'static str| move |cx: &mut VisualTestContext| cx.debug_bounds(name).is_some();
        wait("no button", &shows("files-connect"), cx);
        let button = cx.debug_bounds("files-connect").unwrap().center();
        cx.simulate_click(button, Modifiers::none());
        wait(
            "not in the folder of the pane",
            &shows("remote-one.txt"),
            cx,
        );

        // The list goes along with the pane.
        let data = format!("\x1b]7;file://{}\x07\r", second.display()).into_bytes();
        client.call(Request::Input { pane, data }).unwrap();
        wait("did not follow", &shows("remote-two.txt"), cx);

        // Files come from this computer, through the mux of this process.
        let position = cx.debug_bounds("remote-files").unwrap().center();
        let paths = gpui::ExternalPaths([dir.join("new.txt")].into_iter().collect());
        cx.simulate_event(gpui::FileDropEvent::Entered { position, paths });
        cx.simulate_event(gpui::FileDropEvent::Submit { position });
        wait("not copied", &shows("remote-new.txt"), cx);
        let copied = std::fs::read(second.join("new.txt")).unwrap();
        assert_eq!(copied, b"from here");
        let Ok(Response::State { transfers, .. }) = client.call(Request::GetState) else {
            panic!("no state");
        };
        assert_eq!(transfers, []);
        assert_eq!(cx.update(|_, cx| crate::transfers::all(cx).len()), 1);

        // Programs there can ask for copies without another `ssh`.
        workspace.update_in(cx, |this, window, cx| {
            let event = Event::CopyAsked {
                pane,
                direction: mux_protocol::Direction::Download,
                path: "/etc/hosts".into(),
            };
            this.handle_event(&Some(event), window, cx);
            assert!(this.panes[&pane].copy_asked.is_some());
            // An `ssh` there leads on from there.
            let ssh = vec!["ssh".into(), "nt-next".into()];
            this.panes.get_mut(&pane).unwrap().program.ssh = vec![ssh];
            let host = this.remote_host(cx).unwrap();
            assert_eq!(host.name, "nt-there → ssh nt-next");
            let argv = host.sftp_argv();
            assert!(argv.contains(&"nt-there".to_owned()), "{argv:?}");
            assert!(argv.last().unwrap().contains("nt-next"), "{argv:?}");
        });

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn the_file_panel_works_on_a_host(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-remote-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (remote, local) = (dir.join("remote"), dir.join("local"));
        std::fs::create_dir_all(remote.join("sub")).unwrap();
        for index in 0..2000 {
            std::fs::write(remote.join(format!("sub/{index:04}")), "").unwrap();
        }
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(remote.join("old.txt"), "old").unwrap();
        std::fs::write(local.join("new.txt"), "first").unwrap();
        let settings = format!(
            "[[hosts]]\nname = 'nt-files'\ndirectory = '{}'",
            remote.display()
        );
        std::fs::write(dir.join("config.toml"), settings).unwrap();
        let (client, mux) = start("remote-files", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let id = workspace.read_with(cx, |this, _| this.id);
        let request = Request::SpawnPane {
            target: SpawnTarget::NewTab { window: Some(id) },
            cmd: Some(vec!["/bin/cat".into()]),
            cwd: None,
            cwd_from: None,
            host: Some("nt-files".into()),
            env: Vec::new(),
            size: INITIAL_SIZE,
        };
        let Ok(Response::Pane(pane)) = client.call(request) else {
            panic!("no pane");
        };
        let begin = Instant::now();
        while !workspace.read_with(cx, |this, _| this.panes.contains_key(&pane)) {
            assert!(begin.elapsed() < PATIENCE, "the pane did not arrive");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        workspace.update_in(cx, |this, window, cx| {
            this.tabs.focus(pane);
            this.show_active(window, cx);
        });
        // Stands in for `ssh`.
        let servers = [
            "/usr/libexec/sftp-server",
            "/usr/lib/openssh/sftp-server",
            "/usr/lib/ssh/sftp-server",
            "/usr/libexec/openssh/sftp-server",
        ];
        let server = servers.iter().find(|path| PathBuf::from(path).exists());
        let server = server.expect("OpenSSH has an SFTP server").to_string();
        workspace.update(cx, |this, cx| {
            let files = this.remote_files.get("nt-files").expect("a panel").clone();
            files.update(cx, |files, _| files.set_argv(vec![server], None));
        });

        let wait = |name: &'static str, is_there: bool, cx: &mut VisualTestContext| {
            let begin = Instant::now();
            cx.run_until_parked();
            while cx.debug_bounds(name).is_some() != is_there {
                assert!(begin.elapsed() < PATIENCE, "wanted {name}: {is_there}");
                thread::sleep(Duration::from_millis(10));
                cx.run_until_parked();
            }
        };
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            wait(name, true, cx);
            let bounds = cx.debug_bounds(name).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        let drop_file = |cx: &mut VisualTestContext| {
            let position = cx.debug_bounds("remote-files").unwrap().center();
            let paths = gpui::ExternalPaths([local.join("new.txt")].into_iter().collect());
            cx.simulate_event(gpui::FileDropEvent::Entered { position, paths });
            cx.simulate_event(gpui::FileDropEvent::Submit { position });
            cx.run_until_parked();
        };
        click("files-connect", cx);
        wait("remote-old.txt", true, cx);
        click("remote-sub", cx);
        wait("remote-old.txt", false, cx);
        // Only the rows that can be seen are drawn.
        wait("remote-0000", true, cx);
        assert!(cx.debug_bounds("remote-1999").is_none());
        let scroll = |lines: f32, cx: &mut VisualTestContext| {
            let position = cx.debug_bounds("remote-files").unwrap().center();
            cx.simulate_event(gpui::ScrollEvent {
                position,
                delta: gpui::ScrollDelta::Lines(gpui::point(0., lines)),
                ..Default::default()
            });
        };
        scroll(-100_000., cx);
        wait("remote-1999", true, cx);
        assert!(cx.debug_bounds("remote-0000").is_none());
        scroll(100_000., cx);
        click("remote-parent", cx);
        wait("remote-old.txt", true, cx);

        drop_file(cx);
        wait("remote-new.txt", true, cx);
        assert_eq!(std::fs::read(remote.join("new.txt")).unwrap(), b"first");
        // A file that is already there stays until the user says otherwise.
        std::fs::write(local.join("new.txt"), "second").unwrap();
        drop_file(cx);
        let begin = Instant::now();
        let existing = loop {
            cx.run_until_parked();
            let found = cx.update(|_, cx| {
                let mut all = crate::transfers::all(cx).iter();
                let found =
                    all.find(|one| matches!(one.state, mux_protocol::TransferState::Exists { .. }));
                found.map(|one| one.id)
            });
            if let Some(id) = found {
                break id;
            }
            assert!(
                begin.elapsed() < PATIENCE,
                "nobody asked about the old file"
            );
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(std::fs::read(remote.join("new.txt")).unwrap(), b"first");
        click(format!("transfer-replace-{existing}").leak(), cx);
        let begin = Instant::now();
        while std::fs::read(remote.join("new.txt")).unwrap_or_default() != b"second" {
            assert!(begin.elapsed() < PATIENCE, "the file was not replaced");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }

        // What failed can be tried again.
        let set_mode = |mode| {
            let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
            std::fs::set_permissions(&remote, mode).unwrap();
        };
        std::fs::remove_file(remote.join("new.txt")).unwrap();
        set_mode(0o500);
        drop_file(cx);
        let begin = Instant::now();
        let failed = loop {
            cx.run_until_parked();
            let found = cx.update(|_, cx| {
                let mut all = crate::transfers::all(cx).iter();
                let found =
                    all.find(|one| matches!(one.state, mux_protocol::TransferState::Failed { .. }));
                found.map(|one| one.id)
            });
            if let Some(id) = found {
                break id;
            }
            assert!(begin.elapsed() < PATIENCE, "the upload did not fail");
            thread::sleep(Duration::from_millis(10));
        };
        set_mode(0o700);
        click(format!("transfer-retry-{failed}").leak(), cx);
        let begin = Instant::now();
        while std::fs::read(remote.join("new.txt")).unwrap_or_default() != b"second" {
            assert!(begin.elapsed() < PATIENCE, "the file was not sent again");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }

        // Both files can stay, and one answer can be for all.
        wait("remote-new.txt", true, cx);
        drop_file(cx);
        let begin = Instant::now();
        let existing = loop {
            cx.run_until_parked();
            let found = cx.update(|_, cx| {
                let mut all = crate::transfers::all(cx).iter();
                let found =
                    all.find(|one| matches!(one.state, mux_protocol::TransferState::Exists { .. }));
                found.map(|one| one.id)
            });
            if let Some(id) = found {
                break id;
            }
            assert!(begin.elapsed() < PATIENCE, "nobody asked about the file");
            thread::sleep(Duration::from_millis(10));
        };
        click(format!("transfer-both-{existing}").leak(), cx);
        wait("remote-new (2).txt", true, cx);
        let names = ["new.txt", "new (2).txt"];
        for name in names {
            std::fs::write(local.join(name), "third").unwrap();
        }
        let drop_both = |cx: &mut VisualTestContext| {
            let position = cx.debug_bounds("remote-files").unwrap().center();
            let paths = names.iter().map(|name| local.join(name)).collect();
            let paths = gpui::ExternalPaths(paths);
            cx.simulate_event(gpui::FileDropEvent::Entered { position, paths });
            cx.simulate_event(gpui::FileDropEvent::Submit { position });
            cx.run_until_parked();
        };
        drop_both(cx);
        click("transfers-skip-all", cx);
        wait("transfers-skip-all", false, cx);
        for name in names {
            assert_eq!(std::fs::read(remote.join(name)).unwrap(), b"second");
        }
        // Only what changed after the file on the host replaces it.
        for (name, seconds) in names.into_iter().zip([4_000_000_000, 1_000_000_000]) {
            let time = std::time::UNIX_EPOCH + Duration::from_secs(seconds);
            let file = std::fs::File::options().write(true).open(local.join(name));
            file.unwrap().set_modified(time).unwrap();
        }
        drop_both(cx);
        click("transfers-replace-older", cx);
        let begin = Instant::now();
        while std::fs::read(remote.join(names[0])).unwrap_or_default() != b"third" {
            assert!(begin.elapsed() < PATIENCE, "the newer file was not sent");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        wait("transfers-skip-all", false, cx);
        assert_eq!(std::fs::read(remote.join(names[1])).unwrap(), b"second");
        drop_both(cx);
        click("transfers-replace-all", cx);
        let begin = Instant::now();
        while names
            .iter()
            .any(|name| std::fs::read(remote.join(name)).unwrap_or_default() != b"third")
        {
            assert!(begin.elapsed() < PATIENCE, "the files were not replaced");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }

        click("remote-old.txt", cx);
        click("files-download", cx);
        let saved = local.join("saved.txt");
        cx.simulate_new_path_selection(|_| Some(saved.clone()));
        let begin = Instant::now();
        while std::fs::read(&saved).unwrap_or_default() != b"old" {
            assert!(begin.elapsed() < PATIENCE, "the file did not arrive");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }

        let until = |what: &str,
                     cx: &mut VisualTestContext,
                     is_so: &dyn Fn(&mut VisualTestContext) -> bool| {
            let begin = Instant::now();
            while !is_so(cx) {
                assert!(begin.elapsed() < PATIENCE, "{what}");
                cx.executor().advance_clock(settings::SETTLE);
                cx.run_until_parked();
                thread::sleep(Duration::from_millis(10));
            }
        };
        let old = remote.join("old.txt");
        click("files-edit", cx);
        until("no editor opened", cx, &|cx| cx.opened_path().is_some());
        let copy = cx.opened_path().unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"old");
        for text in ["edited", "edited again"] {
            std::fs::write(&copy, text).unwrap();
            until("the save did not reach the host", cx, &|_| {
                std::fs::read(&old).unwrap_or_default() == text.as_bytes()
            });
        }
        until("the uploads stay in the list", cx, &|cx| {
            cx.update(|_, cx| {
                let mut all = crate::transfers::all(cx).iter();
                !all.any(|one| one.local == copy)
            })
        });
        // What somebody else wrote in the meantime stays until the user says otherwise.
        std::fs::write(&old, "written by somebody else").unwrap();
        std::fs::write(&copy, "mine").unwrap();
        until("nobody asked about the changed file", cx, &|cx| {
            cx.update(|_, cx| {
                let mut all = crate::transfers::all(cx).iter();
                all.any(|one| {
                    one.local == copy
                        && matches!(one.state, mux_protocol::TransferState::Exists { .. })
                })
            })
        });
        assert_eq!(std::fs::read(&old).unwrap(), b"written by somebody else");
        std::fs::remove_dir_all(copy.parent().unwrap()).unwrap();

        click("files-rename", cx);
        cx.simulate_input("2");
        cx.simulate_keystrokes("enter");
        wait("remote-old.txt2", true, cx);
        assert!(remote.join("old.txt2").exists());
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("nothing".into()));
        click("files-paste", cx);
        wait("files-problem", true, cx);
        std::fs::write(local.join("copied.txt"), "copied").unwrap();
        let paths = [local.join("copied.txt")].into_iter().collect();
        cx.write_to_clipboard(gpui::ClipboardItem {
            entries: vec![gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                paths,
            ))],
        });
        cx.deactivate_window();
        click("files-paste", cx);
        wait("remote-copied.txt", true, cx);
        let shown = cx.shown_system_notifications().pop().expect("it was told");
        assert_eq!(
            (&*shown.title, &*shown.body),
            ("Files copied", "copied.txt")
        );
        cx.update(|window, _| window.activate_window());
        assert!(cx.debug_bounds("files-problem").is_none());
        assert_eq!(std::fs::read(remote.join("copied.txt")).unwrap(), b"copied");
        click("files-folder", cx);
        cx.simulate_input("made");
        cx.simulate_keystrokes("enter");
        wait("remote-made", true, cx);
        assert!(remote.join("made").is_dir());
        click("remote-old.txt2", cx);
        click("files-mode", cx);
        cx.simulate_keystrokes("backspace backspace backspace");
        cx.simulate_input("600");
        cx.simulate_keystrokes("enter");
        let mode = || {
            use std::os::unix::fs::PermissionsExt;
            let data = std::fs::metadata(remote.join("old.txt2")).unwrap();
            data.permissions().mode() & 0o7777
        };
        let start = std::time::Instant::now();
        while mode() != 0o600 {
            assert!(start.elapsed().as_secs() < 10, "{:o}", mode());
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        click("remote-old.txt2", cx);
        click("files-delete", cx);
        assert!(remote.join("old.txt2").exists(), "it asks once more");
        click("files-delete", cx);
        wait("remote-old.txt2", false, cx);
        assert!(!remote.join("old.txt2").exists());

        // Both lists next to each other, with files dragged between them.
        workspace.update(cx, |this, cx| {
            let files = this.remote_files.get("nt-files").unwrap().clone();
            files.update(cx, |files, cx| files.browse_local(local.clone(), cx));
        });
        let drag = |from: &'static str, to: &'static str, cx: &mut VisualTestContext| {
            wait(from, true, cx);
            wait(to, true, cx);
            let from = cx.debug_bounds(from).unwrap().center();
            let to = cx.debug_bounds(to).unwrap().center();
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
            for at in [from + point(px(10.), px(0.)), to] {
                cx.simulate_mouse_move(at, MouseButton::Left, Modifiers::none());
            }
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
        };
        drag("local-saved.txt", "remote-files", cx);
        wait("remote-saved.txt", true, cx);
        assert_eq!(std::fs::read(remote.join("saved.txt")).unwrap(), b"old");
        std::fs::write(remote.join("fetched.txt"), "fetched").unwrap();
        click("files-refresh", cx);
        drag("remote-fetched.txt", "local-list", cx);
        wait("local-fetched.txt", true, cx);
        assert_eq!(
            std::fs::read(local.join("fetched.txt")).unwrap(),
            b"fetched"
        );
        click("files-local", cx);
        wait("local-list", false, cx);

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn the_file_panel_copies_without_sftp(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-no-sftp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (remote, local) = (dir.join("remote"), dir.join("local"));
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(local.join("sent"), "sent").unwrap();
        std::fs::write(dir.join("config.toml"), "[[hosts]]\nname = 'nt-scp'").unwrap();
        let (client, mux) = start("no-sftp", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let until = |what: &str,
                     cx: &mut VisualTestContext,
                     is_so: &dyn Fn(&mut VisualTestContext) -> bool| {
            let begin = Instant::now();
            cx.run_until_parked();
            while !is_so(cx) {
                assert!(begin.elapsed() < PATIENCE, "{what}");
                thread::sleep(Duration::from_millis(10));
                cx.run_until_parked();
            }
        };
        let id = workspace.read_with(cx, |this, _| this.id);
        let request = Request::SpawnPane {
            target: SpawnTarget::NewTab { window: Some(id) },
            cmd: Some(vec!["/bin/cat".into()]),
            cwd: None,
            cwd_from: None,
            host: Some("nt-scp".into()),
            env: Vec::new(),
            size: INITIAL_SIZE,
        };
        let Ok(Response::Pane(pane)) = client.call(request) else {
            panic!("no pane");
        };
        until("the pane did not arrive", cx, &|cx| {
            workspace.read_with(cx, |this, _| this.panes.contains_key(&pane))
        });
        workspace.update_in(cx, |this, window, cx| {
            this.tabs.focus(pane);
            this.show_active(window, cx);
        });
        workspace.update(cx, |this, cx| {
            let files = this.remote_files.get("nt-scp").expect("a panel").clone();
            let refuses = "echo 'subsystem request failed on channel 0' >&2; exit 255";
            let argv = ["sh", "-c", refuses].map(String::from).to_vec();
            let scp = ["sh", "-c"].map(String::from).to_vec();
            files.update(cx, |files, _| files.set_argv(argv, Some(scp)));
        });
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            until(name, cx, &|cx| cx.debug_bounds(name).is_some());
            let bounds = cx.debug_bounds(name).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        click("files-connect", cx);
        click("scp-upload", cx);
        cx.simulate_input("remote");
        cx.simulate_keystrokes("enter");
        until("it takes only full paths", cx, &|cx| {
            cx.debug_bounds("files-problem").is_some()
        });
        click("scp-upload", cx);
        cx.simulate_input(remote.to_str().unwrap());
        cx.simulate_keystrokes("enter");
        cx.simulate_path_prompt_response(|_| Some(vec![local.join("sent")]));
        until("the file did not reach the host", cx, &|_| {
            std::fs::read(remote.join("sent")).unwrap_or_default() == b"sent"
        });
        click("scp-download", cx);
        cx.simulate_input(remote.join("sent").to_str().unwrap());
        cx.simulate_keystrokes("enter");
        let saved = local.join("saved");
        cx.simulate_new_path_selection(|_| Some(saved.clone()));
        until("the file did not arrive", cx, &|_| {
            std::fs::read(&saved).unwrap_or_default() == b"sent"
        });

        // Programs on the host ask for the same, which waits for the user.
        let ask = |kind: &str, path: &Path| {
            let data = format!("\x1b]1337;NullTerm{kind}={}\x07\n", path.display());
            let data = data.into_bytes();
            client.call(Request::Input { pane, data }).unwrap();
        };
        ask("Get", &remote.join("sent"));
        click("copy-deny", cx);
        assert!(cx.debug_bounds("copy-allow").is_none());
        assert!(!cx.did_prompt_for_new_path());
        ask("Get", &remote.join("sent"));
        click("copy-allow", cx);
        let asked = local.join("asked");
        cx.simulate_new_path_selection(|_| Some(asked.clone()));
        until("the file asked for did not arrive", cx, &|_| {
            std::fs::read(&asked).unwrap_or_default() == b"sent"
        });
        ask("Put", &remote);
        click("copy-allow", cx);
        cx.simulate_path_prompt_response(|_| Some(vec![asked.clone()]));
        until("the file asked for did not reach the host", cx, &|_| {
            std::fs::read(remote.join("asked")).unwrap_or_default() == b"sent"
        });

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn the_file_panel_asks_about_host_keys(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-host-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let remote = dir.join("remote");
        std::fs::create_dir_all(&remote).unwrap();
        std::fs::write(remote.join("a.txt"), "").unwrap();
        let settings = format!(
            "[[hosts]]\nname = 'nt-key'\ndirectory = '{}'",
            remote.display()
        );
        std::fs::write(dir.join("config.toml"), settings).unwrap();
        let servers = [
            "/usr/libexec/sftp-server",
            "/usr/lib/openssh/sftp-server",
            "/usr/lib/ssh/sftp-server",
            "/usr/libexec/openssh/sftp-server",
        ];
        let server = servers.iter().find(|path| Path::new(path).exists());
        let server = server.expect("OpenSSH SFTP server");
        // Stands for `ssh` and the program that it asks.
        let (known, says) = (dir.join("known"), dir.join("says"));
        let script = format!(
            "#!/bin/sh\n[ -e '{known}' ] && exec {server}\n\
             [ \"$NULL_TERM_TRUSTED_KEY\" = SHA256:new ] && touch '{known}' && exit 255\n\
             [ -n \"$NULL_TERM_TRUSTED_KEY\" ] && cat '{says}' >&2\n\
             echo 'Host key verification failed.' >&2\nexit 255\n",
            known = known.display(),
            says = says.display(),
        );
        let ssh = dir.join("ssh");
        // Written by another process, as Linux runs no file that is still open for writing here.
        let written = std::process::Command::new("/bin/sh")
            .args(["-c", "printf %s \"$1\" > \"$2\" && chmod 700 \"$2\"", "sh"])
            .arg(script)
            .arg(&ssh)
            .status();
        assert!(written.unwrap().success());
        let (client, mux) = start("host-key", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let id = workspace.read_with(cx, |this, _| this.id);
        let request = Request::SpawnPane {
            target: SpawnTarget::NewTab { window: Some(id) },
            cmd: Some(vec!["/bin/cat".into()]),
            cwd: None,
            cwd_from: None,
            host: Some("nt-key".into()),
            env: Vec::new(),
            size: INITIAL_SIZE,
        };
        let Ok(Response::Pane(pane)) = client.call(request) else {
            panic!("no pane");
        };
        let begin = Instant::now();
        while !workspace.read_with(cx, |this, _| this.panes.contains_key(&pane)) {
            assert!(begin.elapsed() < PATIENCE, "the pane did not arrive");
            thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }
        workspace.update_in(cx, |this, window, cx| {
            this.tabs.focus(pane);
            this.show_active(window, cx);
        });
        workspace.update(cx, |this, cx| {
            let files = this.remote_files.get("nt-key").expect("a panel").clone();
            let argv = vec![ssh.to_str().unwrap().to_owned()];
            files.update(cx, |files, _| files.set_argv(argv, None));
        });
        let wait = |name: &'static str, cx: &mut VisualTestContext| {
            let begin = Instant::now();
            cx.run_until_parked();
            while cx.debug_bounds(name).is_none() {
                assert!(begin.elapsed() < PATIENCE, "{name}");
                thread::sleep(Duration::from_millis(10));
                cx.run_until_parked();
            }
        };
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            wait(name, cx);
            let bounds = cx.debug_bounds(name).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };

        // Without the key, there is only the reason.
        std::fs::write(&says, "").unwrap();
        click("files-connect", cx);
        wait("files-problem", cx);
        assert!(cx.debug_bounds("files-host-key").is_none());
        // A changed one cannot be trusted here.
        let changed = "SHA256:other.\nHost key for web has changed and\n";
        std::fs::write(&says, changed).unwrap();
        click("files-connect", cx);
        wait("files-host-key", cx);
        assert!(cx.debug_bounds("files-trust-key").is_none());
        let new = "The authenticity of host 'web' can't be established.\nis: SHA256:new\n";
        std::fs::write(&says, new).unwrap();
        click("files-connect", cx);
        click("files-refuse-key", cx);
        assert!(cx.debug_bounds("files-host-key").is_none());
        assert!(!known.exists());
        click("files-connect", cx);
        wait("files-trust-key", cx);
        assert!(cx.debug_bounds("files-connect").is_none());
        click("files-trust-key", cx);
        wait("remote-a.txt", cx);
        assert!(cx.debug_bounds("files-host-key").is_none());

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn the_file_panel_follows_a_typed_ssh(cx: &mut TestAppContext) {
        let (client, mux) = start("typed-ssh", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        workspace.update(cx, |this, cx| this.show_panel(Some(Panel::Files), cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("files-host").is_none());
        let pane = workspace.read_with(cx, |this, _| this.focused_pane().unwrap());
        let wait = |is_there: bool, cx: &mut VisualTestContext| {
            let begin = Instant::now();
            cx.run_until_parked();
            while cx.debug_bounds("files-host").is_some() != is_there {
                assert!(begin.elapsed() < PATIENCE, "wanted the panel: {is_there}");
                thread::sleep(Duration::from_millis(10));
                cx.run_until_parked();
            }
        };
        let input = |data: &str| {
            let data = data.into();
            client.call(Request::Input { pane, data }).unwrap();
        };
        // Never gets an answer, so it stays.
        let shell = r#"a=nt; printf \$a-a: >&2; sleep 20"#;
        input(&format!(
            "ssh -F /dev/null -o 'ProxyCommand=sh -c \"{shell}\"' nt-typed\r"
        ));
        wait(true, cx);
        // It connects by itself.
        assert!(cx.debug_bounds("files-connect").is_none());
        // An `ssh` on the host leads on to another one.
        wait_for_text(&client, pane, "nt-a:", cx);
        input("ssh nt-next\r");
        let begin = Instant::now();
        let is_there = |this: &Workspace, _: &App| {
            let mut names = this.remote_files.keys();
            names.any(|name| name.ends_with("nt-typed → ssh nt-next"))
        };
        while !workspace.read_with(cx, is_there) {
            assert!(begin.elapsed() < PATIENCE, "no panel for the next host");
            thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }
        input("\x03");
        wait(false, cx);

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn a_dangerous_host_asks_before_input(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-danger-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = r#"
            [[hosts]]
            name = "nt-web"
            danger = true
            tags = ["prod"]
            [[appearance.rules]]
            when.host_tag = "prod"
            profile.font.size = 20
        "#;
        std::fs::write(dir.join("config.toml"), settings).unwrap();
        let (client, mux) = start("danger", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let id = workspace.read_with(cx, |this, _| this.id);
        let request = Request::SpawnPane {
            target: SpawnTarget::NewTab { window: Some(id) },
            cmd: Some(vec!["/bin/cat".into()]),
            cwd: None,
            cwd_from: None,
            host: Some("nt-web".into()),
            env: Vec::new(),
            size: INITIAL_SIZE,
        };
        let Ok(Response::Pane(pane)) = client.call(request) else {
            panic!("no pane");
        };
        let start = Instant::now();
        while !workspace.read_with(cx, |this, _| this.panes.contains_key(&pane)) {
            assert!(start.elapsed() < PATIENCE, "the pane did not arrive");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        workspace.update_in(cx, |this, window, cx| {
            this.tabs.focus(pane);
            this.show_active(window, cx);
        });
        cx.run_until_parked();
        let size = workspace.read_with(cx, |this, cx| {
            this.panes[&pane].view.read(cx).look().font.size
        });
        assert_eq!(size, 20.);

        cx.simulate_input("refused");
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        cx.simulate_input("x");
        assert!(cx.has_pending_prompt(), "it asks again");
        cx.simulate_prompt_answer("Allow");
        cx.run_until_parked();

        let item = ClipboardItem::new_string("pasted".into());
        cx.update(|_, cx| cx.write_to_clipboard(item));
        cx.simulate_keystrokes(key("cmd-v", "ctrl-shift-v"));
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("OK");
        cx.run_until_parked();
        cx.simulate_input("agreed");
        assert!(!cx.has_pending_prompt());
        wait_for_text(&client, pane, "agreed", cx);
        let screen = screen(&client, pane);
        assert!(
            !screen.contains("refused") && !screen.contains("pasted"),
            "{screen}"
        );

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn broadcast_input_reaches_dangerous_hosts_only_when_asked(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-broadcast-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = "[[hosts]]\nname = \"nt-web\"\ndanger = true\ntags = [\"db\", \"live\"]\n\
                        [[hosts]]\nname = \"nt-db\"\ntags = [\"db\"]\n";
        std::fs::write(dir.join("config.toml"), settings).unwrap();
        let (client, mux) = start("broadcast", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let id = workspace.read_with(cx, |this, _| this.id);
        let spawn = |target, host: Option<&str>| {
            let request = Request::SpawnPane {
                target,
                cmd: Some(vec!["/bin/cat".into()]),
                cwd: None,
                cwd_from: None,
                host: host.map(Into::into),
                env: Vec::new(),
                size: INITIAL_SIZE,
            };
            let Ok(Response::Pane(pane)) = client.call(request) else {
                panic!("no pane");
            };
            pane
        };
        let from = spawn(SpawnTarget::NewTab { window: Some(id) }, None);
        let beside = |dir| SpawnTarget::Split {
            pane: from,
            dir,
            ratio: 0.5,
        };
        let peer = spawn(beside(SplitDir::Right), None);
        let danger = spawn(beside(SplitDir::Down), Some("nt-web"));
        let start = Instant::now();
        while !workspace.read_with(cx, |this, _| {
            [from, peer, danger]
                .iter()
                .all(|pane| this.panes.contains_key(pane))
        }) {
            assert!(start.elapsed() < PATIENCE, "the panes did not arrive");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        let focus = |pane, cx: &mut VisualTestContext| {
            workspace.update_in(cx, |this, window, cx| {
                this.tabs.focus(pane);
                this.show_active(window, cx);
            });
            cx.run_until_parked();
        };
        // What was sent to the pane before this has arrived once the mark has.
        let screen_after = |pane, mark: &str, cx: &mut VisualTestContext| {
            let data = mark.as_bytes().to_vec();
            client.call(Request::Input { pane, data }).unwrap();
            wait_for_text(&client, pane, mark, cx);
            screen(&client, pane)
        };
        // `cat` repeats a finished line, which would split what is typed in the meantime.
        let wait_for_answer = |pane, line: &str, cx: &mut VisualTestContext| {
            let start = Instant::now();
            loop {
                let shown = screen(&client, pane);
                if shown.replace('\n', "").matches(line).count() > 1 {
                    break;
                }
                assert!(start.elapsed() < PATIENCE, "no answer to {line}:\n{shown}");
                cx.run_until_parked();
                thread::sleep(Duration::from_millis(10));
            }
        };

        focus(from, cx);
        assert!(cx.debug_bounds("status-broadcast").is_none());
        cx.dispatch_action(ToggleBroadcast);
        cx.run_until_parked();
        assert!(cx.debug_bounds("status-broadcast").is_some());
        cx.simulate_input("typed");
        let item = ClipboardItem::new_string("pasted".into());
        cx.update(|_, cx| cx.write_to_clipboard(item));
        cx.simulate_keystrokes(key("cmd-v", "ctrl-shift-v"));
        for pane in [from, peer] {
            wait_for_text(&client, pane, "typedpasted", cx);
        }
        cx.simulate_keystrokes("enter");
        for pane in [from, peer] {
            wait_for_answer(pane, "typedpasted", cx);
        }
        cx.dispatch_action(InsertSnippet("to-{{host}}".into()));
        for pane in [from, peer] {
            wait_for_text(&client, pane, "to-localhost", cx);
        }
        let text = screen_after(danger, "m1", cx);
        assert!(
            !text.contains("typed") && !text.contains("pasted"),
            "{text}"
        );

        focus(danger, cx);
        cx.simulate_input("x");
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Allow");
        cx.run_until_parked();
        cx.simulate_input("only");
        wait_for_text(&client, danger, "only", cx);
        cx.dispatch_action(InsertSnippet("-{{host}}".into()));
        wait_for_text(&client, danger, "only-nt-web", cx);
        let text = screen_after(peer, "m2", cx);
        assert!(!text.contains("only"), "{text}");

        focus(from, cx);
        cx.dispatch_action(ToggleBroadcast);
        cx.run_until_parked();
        assert!(cx.debug_bounds("status-broadcast").is_none());
        cx.simulate_input("alone");
        wait_for_text(&client, from, "alone", cx);
        let text = screen_after(peer, "m3", cx);
        assert!(!text.contains("alone"), "{text}");

        // Only the chosen panes of the tab, and a dangerous one only if the user agrees.
        let third = spawn(beside(SplitDir::Right), Some("nt-db"));
        let start = Instant::now();
        while !workspace.read_with(cx, |this, _| this.panes.contains_key(&third)) {
            assert!(start.elapsed() < PATIENCE, "the pane did not arrive");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        for pane in [danger, peer, from] {
            focus(pane, cx);
            cx.dispatch_action(SelectForBroadcast);
            assert_eq!(cx.has_pending_prompt(), pane == danger);
            if pane == danger {
                cx.simulate_prompt_answer("Cancel");
            }
            cx.run_until_parked();
        }
        // On a line of its own, as the panes are too narrow for more.
        for pane in [from, peer, danger, third] {
            let data = b"m5\r".to_vec();
            client.call(Request::Input { pane, data }).unwrap();
            wait_for_answer(pane, "m5", cx);
        }
        cx.simulate_input("chosen");
        for pane in [from, peer] {
            wait_for_text(&client, pane, "chosen", cx);
        }
        for pane in [danger, third] {
            let text = screen_after(pane, "m4", cx);
            assert!(!text.contains("chosen"), "{text}");
        }
        for pane in [from, peer] {
            assert!(cx.debug_bounds("status-broadcast").is_some());
            focus(pane, cx);
            cx.dispatch_action(SelectForBroadcast);
            cx.run_until_parked();
        }
        assert!(cx.debug_bounds("status-broadcast").is_none());

        // By tag, which does not reach the dangerous host either.
        for (tag, expected) in [("db", vec![third]), ("live", vec![])] {
            cx.dispatch_action(BroadcastToTag(tag.into()));
            cx.run_until_parked();
            let targets = workspace.read_with(cx, |this, cx| {
                this.broadcast_targets(this.tabs.active().unwrap(), cx)
            });
            assert_eq!(targets, expected, "{tag}");
        }

        // Once agreed, the dangerous host gets what is typed, but no pastes.
        for pane in [from, danger] {
            let data = b"m6\r".to_vec();
            client.call(Request::Input { pane, data }).unwrap();
            wait_for_answer(pane, "m6", cx);
        }
        focus(danger, cx);
        cx.dispatch_action(SelectForBroadcast);
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Add");
        cx.run_until_parked();
        focus(from, cx);
        cx.dispatch_action(SelectForBroadcast);
        cx.run_until_parked();
        cx.simulate_keystrokes(key("cmd-v", "ctrl-shift-v"));
        cx.simulate_input("both");
        wait_for_text(&client, from, "pastedboth", cx);
        wait_for_text(&client, danger, "both", cx);
        let text = screen_after(danger, "m7", cx);
        assert!(!text.contains("pasted"), "{text}");
        // Leaving needs no answer.
        focus(danger, cx);
        cx.dispatch_action(SelectForBroadcast);
        assert!(!cx.has_pending_prompt());
        cx.run_until_parked();
        let targets = workspace.read_with(cx, |this, cx| {
            this.broadcast_targets(this.tabs.active().unwrap(), cx)
        });
        assert_eq!(targets, [from]);

        cx.dispatch_action(ChooseBroadcastTag);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("status-broadcast").is_some());

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn teleport_nodes_open_and_only_join_a_broadcast_when_asked(cx: &mut TestAppContext) {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("nt-teleport-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("tsh");
        let script = r#"#!/bin/sh
if [ "$1" = request ]; then
    echo '[{"Hostname": "web-1", "Labels": ""}, {"Hostname": "web-9", "Labels": "env=dev"}]'
    exit
fi
case "$1 $2" in
"db ls") echo '[{"metadata": {"name": "orders"}}]'; exit ;;
"kube ls") echo '[{"kube_cluster_name": "prod"}]'; exit ;;
esac
echo "$@"
exec cat
"#;
        std::fs::write(&program, script).unwrap();
        std::fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).unwrap();
        let (client, mux) = start("teleport", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        assert!(cx.debug_bounds("teleport-status").is_none());
        // Only an answer tells that something is missing.
        for checking in [true, false] {
            let teleport = Teleport {
                checking,
                ..Teleport::default()
            };
            cx.update(|_, cx| cx.set_global(teleport));
            cx.run_until_parked();
            assert_eq!(cx.debug_bounds("teleport-checking").is_some(), checking);
        }
        workspace.update(cx, |this, cx| {
            this.show_panel(Some(Panel::Files), cx);
            assert_eq!(this.no_folder(), "Loading…");
        });
        cx.run_until_parked();
        workspace.update(cx, |this, cx| {
            assert_ne!(this.no_folder(), "Loading…");
            this.show_panel(None, cx);
        });
        let login = teleport::Login {
            proxy: "tp.example.com:443".into(),
            user: Some("alice".into()),
            cluster: "main".into(),
            logins: vec!["me".into(), "root".into()],
            until: Some(jiff::Timestamp::now()),
        };
        let node = teleport::Node {
            name: "web-1".into(),
            labels: vec!["env=prod".into()],
            port: None,
        };
        let teleport = Teleport {
            program: Some(program),
            // Without the file, `ssh` ends before it looks for the node.
            ssh_config: Some(dir.join("missing")),
            clusters: vec!["main".into(), "leaf".into()],
            status: Some(teleport::Status::LoggedIn(login)),
            nodes: vec![node],
            ..Teleport::default()
        };
        cx.update(|_, cx| cx.set_global(teleport));
        cx.run_until_parked();
        assert!(cx.debug_bounds("teleport-status").is_some());

        let bounds = cx.debug_bounds("node-web-1").expect("no node");
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        let find = |cx: &mut VisualTestContext, is_wanted: &dyn Fn(PaneId, &Program) -> bool| {
            let start = Instant::now();
            loop {
                cx.run_until_parked();
                let found = workspace.read_with(cx, |this, _| {
                    let mut panes = this.panes.iter();
                    let found = panes.find(|(id, pane)| is_wanted(**id, &pane.program));
                    found.map(|(id, _)| *id)
                });
                if let Some(found) = found {
                    return found;
                }
                assert!(start.elapsed() < PATIENCE, "the pane did not arrive");
                thread::sleep(Duration::from_millis(10));
            }
        };
        let node = find(cx, &|_, program| program.is_teleport());
        wait_for_text(&client, node, "ssh --cluster=main me@web-1", cx);
        workspace.update(cx, |this, cx| {
            this.panel = Some(Panel::Files);
            this.find_remote_files(cx);
            let files = this
                .remote_files
                .get("tsh:main/me@web-1")
                .expect("no files");
            let target = files.read(cx).host().target.clone();
            assert_eq!(target.as_deref(), Some("me@web-1.main"));
            this.panel = None;
        });

        let request = Request::SpawnPane {
            target: SpawnTarget::Split {
                pane: node,
                dir: SplitDir::Right,
                ratio: 0.5,
            },
            cmd: Some(vec!["/bin/cat".into()]),
            cwd: None,
            cwd_from: None,
            host: None,
            env: Vec::new(),
            size: INITIAL_SIZE,
        };
        let Ok(Response::Pane(peer)) = client.call(request) else {
            panic!("no pane");
        };
        find(cx, &|id, _| id == peer);
        let focus = |pane, cx: &mut VisualTestContext| {
            workspace.update_in(cx, |this, window, cx| {
                this.tabs.focus(pane);
                this.show_active(window, cx);
            });
            cx.run_until_parked();
        };
        let targets = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |this, cx| {
                this.broadcast_targets(this.tabs.active().unwrap(), cx)
            })
        };
        focus(peer, cx);
        cx.dispatch_action(ToggleBroadcast);
        cx.run_until_parked();
        assert_eq!(targets(cx), [peer]);
        focus(node, cx);
        for (answer, expected) in [("Cancel", vec![peer]), ("Add", vec![node, peer])] {
            cx.dispatch_action(SelectForBroadcast);
            assert!(cx.has_pending_prompt());
            cx.simulate_prompt_answer(answer);
            cx.run_until_parked();
            assert_eq!(targets(cx), expected);
        }
        // Leaving needs no answer.
        cx.dispatch_action(SelectForBroadcast);
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        assert_eq!(targets(cx), [peer]);

        let old: Vec<_> = workspace.read_with(cx, |this, _| this.panes.keys().copied().collect());
        let bounds = cx.debug_bounds("teleport-cluster").expect("no cluster");
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        let shell = find(cx, &|id, _| !old.contains(&id));
        wait_for_text(
            &client,
            shell,
            "login --proxy=tp.example.com:443 --user=alice leaf",
            cx,
        );

        // A login asks for the way. The address is that of the last one.
        for (choice, expected) in [
            ("browser", "login --proxy=tp.example.com:443 --user=alice"),
            (
                "terminal",
                "login --proxy=tp.example.com:443 --user=alice --auth=local",
            ),
        ] {
            let old: Vec<_> =
                workspace.read_with(cx, |this, _| this.panes.keys().copied().collect());
            let bounds = cx.debug_bounds("teleport-status").expect("no status");
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
            let bounds = cx
                .debug_bounds(match choice {
                    "browser" => "teleport-form-browser",
                    _ => "teleport-form-terminal",
                })
                .expect("no form");
            cx.simulate_click(bounds.center(), Modifiers::none());
            let shell = find(cx, &|id, _| !old.contains(&id));
            wait_for_text(&client, shell, expected, cx);
            assert!(cx.debug_bounds("teleport-form").is_none());
        }
        // A cluster without a single sign-on is told apart before a tab opens. Another user than
        // the last one can log in.
        cx.update(|_, cx| cx.set_global(teleport::AskSignOn(|_| Ok(teleport::SignOn::Missing))));
        let old: Vec<_> = workspace.read_with(cx, |this, _| this.panes.keys().copied().collect());
        let bounds = cx.debug_bounds("teleport-status").expect("no status");
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("tab secondary-a");
        cx.simulate_input("bob");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("teleport-form-no-browser").is_some());
        assert!(cx.debug_bounds("teleport-form-browser").is_none());
        assert_eq!(
            workspace.read_with(cx, |this, _| this.panes.len()),
            old.len()
        );
        cx.simulate_keystrokes("enter");
        let shell = find(cx, &|id, _| !old.contains(&id));
        let expected = "login --proxy=tp.example.com:443 --user=bob --auth=local";
        wait_for_text(&client, shell, expected, cx);
        // Nothing opens without an address.
        let bounds = cx.debug_bounds("teleport-status").expect("no status");
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("secondary-a backspace enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("teleport-form-problem").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("teleport-form").is_none());

        let old: Vec<_> = workspace.read_with(cx, |this, _| this.panes.keys().copied().collect());
        let bounds = cx.debug_bounds("teleport-request").expect("no request");
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
        // The node, then the login.
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        let asked = find(cx, &|id, _| !old.contains(&id));
        wait_for_text(&client, asked, "ssh --cluster=main me@web-9", cx);

        let open = |query: &str, cx: &mut VisualTestContext| {
            let old: Vec<_> =
                workspace.read_with(cx, |this, _| this.panes.keys().copied().collect());
            let bounds = cx.debug_bounds("teleport-services").expect("no services");
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
            cx.simulate_input(query);
            cx.simulate_keystrokes("enter");
            find(cx, &|id, _| !old.contains(&id))
        };
        let database = open("orders", cx);
        let expected = "db connect --cluster=main orders --db-user=";
        wait_for_text(&client, database, expected, cx);
        let port = open("orders port", cx);
        wait_for_text(&client, port, "proxy db --tunnel --cluster=main orders", cx);
        let kubernetes = open("kubernetes", cx);
        wait_for_text(
            &client,
            kubernetes,
            "proxy kube --cluster=main --exec prod",
            cx,
        );
        // It counts as another machine, although a shell runs in it.
        workspace.read_with(cx, |this, _| {
            let program = &this.panes[&kubernetes].program;
            assert_eq!(program.teleport_host(), Some("tsh:main/prod"));
        });

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn the_status_bar_shows_and_stops_a_recording(cx: &mut TestAppContext) {
        let (client, mux) = start("record", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let wait_for_file = |is_recorded: bool, cx: &mut VisualTestContext| {
            let start = Instant::now();
            loop {
                cx.run_until_parked();
                let file = workspace.read_with(cx, |this, _| {
                    this.panes
                        .values()
                        .next()
                        .unwrap()
                        .program
                        .recording
                        .clone()
                });
                if file.is_some() == is_recorded {
                    return file;
                }
                assert!(start.elapsed() < PATIENCE, "the recording is {file:?}");
                thread::sleep(Duration::from_millis(10));
            }
        };

        assert!(cx.debug_bounds("status-recording").is_none());
        cx.dispatch_action(ToggleRecording);
        let file = wait_for_file(true, cx).unwrap();
        assert!(file.exists());
        let bounds = cx.debug_bounds("status-recording").unwrap();
        cx.simulate_click(bounds.center(), Modifiers::none());
        wait_for_file(false, cx);
        assert!(cx.debug_bounds("status-recording").is_none());

        let mut recording = std::fs::read_to_string(&file).unwrap();
        // Not hexadecimal, as the prompt can show such a host name.
        recording += "[99.0,\"o\",\"TOKEN=hunter2\"]\n";
        std::fs::write(&file, recording).unwrap();
        let exported = file.with_file_name("exported.cast");
        cx.dispatch_action(ExportRecording(file.clone()));
        cx.run_until_parked();
        cx.simulate_new_path_selection(|_| Some(exported.clone()));
        let start = Instant::now();
        while !cx.has_pending_prompt() {
            assert!(start.elapsed() < PATIENCE, "the export did not end");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        cx.simulate_prompt_answer("OK");
        let text = std::fs::read_to_string(&exported).unwrap();
        assert!(text.contains("TOKEN=***"), "{text}");
        assert!(!text.contains("hunter2"), "{text}");

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(file.parent().unwrap()).unwrap();
    }

    #[gpui::test]
    fn pasting_several_lines_asks_first(cx: &mut TestAppContext) {
        let (client, mux) = start("paste", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        let paste = |text: &str, cx: &mut VisualTestContext| {
            let item = ClipboardItem::new_string(text.into());
            cx.update(|_, cx| cx.write_to_clipboard(item));
            cx.simulate_keystrokes(key("cmd-v", "ctrl-shift-v"));
        };

        paste("echo refused\necho refused", cx);
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        paste("echo single; ", cx);
        assert!(!cx.has_pending_prompt());
        paste("echo first\necho agreed", cx);
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Paste");
        wait_for_text(&client, pane, "agreed", cx);

        let range = TextRange {
            start: TextPoint { line: 0, col: 0 },
            end: TextPoint { line: 23, col: 0 },
            block: false,
        };
        let Ok(Response::Text(text)) = client.call(Request::GetText { pane, range }) else {
            panic!("no text");
        };
        assert!(
            text.contains("single") && !text.contains("refused"),
            "{text:?}"
        );

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn screen_readers_get_the_screen_and_the_names_of_buttons(cx: &mut TestAppContext) {
        let (client, mux) = start("a11y", cx);
        let window = wait_for_windows(cx, 1)[0];
        let workspace = window.downcast::<Workspace>().unwrap().root(cx).unwrap();
        let cx = &mut VisualTestContext::from_window(window, cx);
        wait_for(&workspace, cx, &[1], (0, 0));
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        let data = b"echo spoken-$((40+2))\n".to_vec();
        client.call(Request::Input { pane, data }).unwrap();
        wait_for_text(&client, pane, "spoken-42", cx);

        cx.simulate_accessibility_activation();
        let start = Instant::now();
        loop {
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
                window.refresh();
            });
            cx.run_until_parked();
            let tree = cx.update(|window, _| window.debug_a11y_tree_json());
            let tree = tree.unwrap_or_default();
            let expected = ["spoken-42", "New Session", "Close Session", "New Host"];
            if expected.iter().all(|text| tree.contains(text)) {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(20), "{tree}");
            thread::sleep(Duration::from_millis(20));
        }

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn screen_readers_are_told_of_new_output(cx: &mut TestAppContext) {
        /// Whether a label says it, rather than the screen as a whole.
        fn says(tree: &serde_json::Value, text: &str) -> bool {
            let has = |key: &str, wanted: &str| {
                let value = tree.get(key).and_then(|value| value.as_str());
                value.is_some_and(|value| value.contains(wanted))
            };
            has("role", "Label") && has("value", text)
                || match tree {
                    serde_json::Value::Object(map) => map.values().any(|value| says(value, text)),
                    serde_json::Value::Array(list) => list.iter().any(|value| says(value, text)),
                    _ => false,
                }
        }

        let (client, mux) = start("a11y-news", cx);
        let window = wait_for_windows(cx, 1)[0];
        let workspace = window.downcast::<Workspace>().unwrap().root(cx).unwrap();
        let cx = &mut VisualTestContext::from_window(window, cx);
        wait_for(&workspace, cx, &[1], (0, 0));
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        cx.simulate_accessibility_activation();
        let until = |cx: &mut VisualTestContext, is_so: &dyn Fn(&str) -> bool| {
            let start = Instant::now();
            loop {
                cx.update(|window, cx| {
                    window.simulate_next_frame(cx);
                    window.refresh();
                });
                cx.run_until_parked();
                let tree = cx.update(|window, _| window.debug_a11y_tree_json());
                let tree = tree.unwrap_or_default();
                if is_so(&tree) {
                    break;
                }
                assert!(
                    start.elapsed() < Duration::from_secs(20),
                    "{tree}\nThe mux has:\n{}",
                    screen(&client, pane)
                );
                thread::sleep(Duration::from_millis(20));
            }
        };
        // The time stands still meanwhile, so that all of it comes before the first announcement.
        for name in ["first", "wide", "second"] {
            if name == "wide" {
                cx.simulate_resize(gpui::size(gpui::px(1500.), gpui::px(900.)));
            }
            let data = format!("echo {name}-$((40+2))\n").into_bytes();
            client.call(Request::Input { pane, data }).unwrap();
            until(cx, &|tree| tree.contains(&format!("{name}-42")));
        }
        cx.executor().advance_clock(Duration::from_secs(1));
        until(cx, &|tree| {
            says(&serde_json::from_str(tree).unwrap_or_default(), "second-42")
        });

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn the_find_bar_goes_past_the_newest_matches(cx: &mut TestAppContext) {
        let (client, mux) = start("find-many", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        // More than the mux tells at once, all but the first in few lines.
        let script = "clear; echo old-Z; i=0; while [ $i -lt 40 ]; do i=$((i+1)); \
                      printf 'Z%.0s' 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 \
                      21 22 23 24 25 26 27 28 29 30; echo; done; echo all-''shown\n";
        let data = script.into();
        client.call(Request::Input { pane, data }).unwrap();
        // Not in the command itself, which shows first.
        wait_for_text(&client, pane, "all-shown", cx);
        wait_until_shown(&workspace, pane, "all-shown", cx);
        cx.simulate_keystrokes(key("cmd-f", "ctrl-shift-f"));
        cx.simulate_input("Z");
        let current = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |this, cx| this.panes[&pane].view.read(cx).matches())
        };
        let until = |expected: (usize, usize), cx: &mut VisualTestContext| {
            let start = Instant::now();
            while current(cx) != expected {
                assert!(
                    start.elapsed() < PATIENCE,
                    "{:?}, not {expected:?}",
                    current(cx)
                );
                thread::sleep(Duration::from_millis(10));
                cx.update(|window, cx| window.simulate_next_frame(cx));
                cx.executor().advance_clock(Duration::from_millis(300));
                cx.run_until_parked();
            }
        };
        until((0, 1000), cx);
        cx.simulate_keystrokes("shift-enter");
        until((999, 1000), cx);
        cx.simulate_keystrokes("enter");
        let start = Instant::now();
        while current(cx).1 == 1000 {
            assert!(start.elapsed() < PATIENCE, "older ones come");
            thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }
        let (at, count) = current(cx);
        assert_eq!(at, 1000);
        assert!((1201..1300).contains(&count), "{count}");
        // They stay when the screen changes.
        let data = b"echo Z\n".to_vec();
        client.call(Request::Input { pane, data }).unwrap();
        // Only what is in view tells of a change.
        let to = mux_protocol::ScrollTo::Bottom;
        client.call(Request::Scroll { pane, to }).unwrap();
        until((1000 + 2, count + 2), cx);
        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn dragging_past_the_pane_keeps_scrolling(cx: &mut TestAppContext) {
        let (client, mux) = start("drag-scroll", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        let data = b"i=0; while [ $i -lt 300 ]; do i=$((i+1)); echo row-$i-; done\n".to_vec();
        client.call(Request::Input { pane, data }).unwrap();
        wait_for_text(&client, pane, "row-300-", cx);
        wait_until_shown(&workspace, pane, "row-300-", cx);
        let top = |cx: &mut VisualTestContext| {
            let selected =
                workspace.read_with(cx, |this, cx| this.panes[&pane].view.read(cx).selected());
            selected.map(|range| range.start.line)
        };
        let at = |y: f32| point(gpui::px(LEFT + 100.), gpui::px(y));
        cx.simulate_mouse_down(at(TOP + 60.), MouseButton::Left, Modifiers::none());
        // The pointer rests above the pane from now on.
        cx.simulate_mouse_move(at(1.), MouseButton::Left, Modifiers::none());
        let began = top(cx).unwrap();
        let start = Instant::now();
        while top(cx).unwrap() + 50 > began {
            assert!(start.elapsed() < PATIENCE, "{:?} of {began}", top(cx));
            thread::sleep(Duration::from_millis(5));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.executor().advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
        }
        cx.simulate_mouse_up(at(1.), MouseButton::Left, Modifiers::none());
        thread::sleep(Duration::from_millis(100));
        cx.run_until_parked();
        let ended = top(cx);
        for _ in 0..5 {
            thread::sleep(Duration::from_millis(10));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.executor().advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
        }
        assert_eq!(top(cx), ended);
        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn the_find_bar_moves_between_matches(cx: &mut TestAppContext) {
        let (client, mux) = start("find", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        let data = b"i=0; while [ $i -lt 300 ]; do i=$((i+1)); echo row-$i-; done\n".to_vec();
        client.call(Request::Input { pane, data }).unwrap();
        assert_eq!(wait_for_text(&client, pane, "row-300-", cx), 0);

        cx.simulate_keystrokes(key("cmd-f", "ctrl-shift-f"));
        cx.simulate_input("ROW-30-");
        assert!(wait_for_text(&client, pane, "row-30-", cx) > 0);
        // "row-30" is also found in "row-300-", which is newer.
        cx.simulate_keystrokes("backspace");
        thread::sleep(Duration::from_millis(200));
        cx.run_until_parked();
        cx.simulate_keystrokes("shift-enter");
        wait_for_text(&client, pane, "row-300-", cx);
        cx.simulate_keystrokes("enter");
        assert!(wait_for_text(&client, pane, "row-30-", cx) > 0);

        // A new layout leaves the keyboard with the bar, and closing the bar gives it back.
        let focused = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                let view = &workspace.read(cx).panes[&pane].view;
                view.focus_handle(cx).is_focused(window)
            })
        };
        workspace.update_in(cx, |this, window, cx| this.show_active(window, cx));
        assert!(!focused(cx));
        cx.simulate_keystrokes("escape");
        assert!(focused(cx));

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn the_palette_runs_commands(cx: &mut TestAppContext) {
        let (client, mux) = start("palette", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let toggle = key("cmd-shift-p", "ctrl-shift-p");
        let is_open =
            |cx: &mut VisualTestContext| workspace.read_with(cx, |this, _| this.palette.is_some());

        // The second match is "Split Down".
        cx.simulate_keystrokes(toggle);
        cx.simulate_input("split");
        cx.simulate_keystrokes("down enter");
        wait_for(&workspace, cx, &[2], (0, 1));
        assert!(!is_open(cx));
        workspace.read_with(cx, |this, _| {
            let layout = &this.tabs.active().unwrap().layout;
            let SplitTree::Split { dir, .. } = layout else {
                panic!("{layout:?}");
            };
            assert_eq!(*dir, SplitDir::Down);
        });

        // The palette keeps the keyboard when the layout changes, and then gives it back.
        cx.simulate_keystrokes(toggle);
        workspace.update_in(cx, |this, window, cx| this.show_active(window, cx));
        cx.simulate_input("focus up");
        cx.simulate_keystrokes("enter");
        wait_for(&workspace, cx, &[2], (0, 0));
        for close in ["escape", toggle] {
            cx.simulate_keystrokes(toggle);
            assert!(is_open(cx));
            cx.simulate_keystrokes(close);
            assert!(!is_open(cx));
            wait_for(&workspace, cx, &[2], (0, 0));
        }

        // A click outside closes it without reaching the pane below.
        cx.simulate_keystrokes(toggle);
        let size = cx.update(|window, _| window.viewport_size());
        cx.simulate_click(point(px(5.), size.height - px(20.)), Modifiers::none());
        assert!(!is_open(cx));
        wait_for(&workspace, cx, &[2], (0, 0));

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn the_status_bar_changes_a_session_or_all(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-status-menu-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        std::fs::write(&file, "# mine\n").unwrap();
        let (client, mux) = start("status-menu", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(name).expect(name);
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        let wait_for_own = |expected: Option<&str>, cx: &mut VisualTestContext| {
            let start = Instant::now();
            loop {
                cx.run_until_parked();
                let own = workspace.read_with(cx, |this, _| {
                    this.panes.values().next().unwrap().program.encoding.clone()
                });
                if own.as_deref() == expected {
                    return;
                }
                assert!(start.elapsed() < PATIENCE, "the encoding is {own:?}");
                thread::sleep(Duration::from_millis(10));
            }
        };

        click("status-encoding", cx);
        click("choice-EUC-KR", cx);
        assert!(cx.debug_bounds("status-menu").is_none());
        wait_for_own(Some("EUC-KR"), cx);
        click("status-text-size", cx);
        click("choice-18 px", cx);
        let size = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |this, cx| {
                this.panes
                    .values()
                    .next()
                    .unwrap()
                    .view
                    .read(cx)
                    .font_size()
            })
        };
        assert_eq!(size(cx), 18.);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "# mine\n");

        click("status-encoding", cx);
        click("menu-all", cx);
        click("choice-Shift_JIS", cx);
        wait_for_own(None, cx);
        click("status-text-size", cx);
        click("menu-all", cx);
        click("choice-16 px", cx);
        assert_eq!(size(cx), 16.);
        let saved = config::load(&dir).unwrap();
        assert_eq!(saved.terminal.encoding, "Shift_JIS");
        assert_eq!(saved.dark.font.size, 16.);

        // The terminal gets the keyboard back.
        click("status-encoding", cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("status-menu").is_none());
        wait_for(&workspace, cx, &[1], (0, 0));

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn an_ftp_server_opens_in_the_file_panel(cx: &mut TestAppContext) {
        let (server, port) = crate::ftp_server::Server::start(false);
        server.put("/home/hello.txt", b"hello");
        let dir = std::env::temp_dir().join(format!("nt-ftp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        std::fs::write(&file, "").unwrap();
        let (client, mux) = start("ftp", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let wait = |name: &'static str, is_there: bool, cx: &mut VisualTestContext| {
            let begin = Instant::now();
            cx.run_until_parked();
            while cx.debug_bounds(name).is_some() != is_there {
                assert!(begin.elapsed() < PATIENCE, "wanted {name}: {is_there}");
                thread::sleep(Duration::from_millis(10));
                cx.run_until_parked();
            }
        };
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            wait(name, true, cx);
            let bounds = cx.debug_bounds(name).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };

        click("new-host", cx);
        click("host-ftp", cx);
        cx.simulate_input("me@127.0.0.1");
        cx.simulate_keystrokes("tab");
        cx.simulate_input(&port.to_string());
        click("host-plain-ftp", cx);
        cx.simulate_keystrokes("enter");
        wait("files-plain-ftp", true, cx);
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("kind = \"ftp\""), "{saved}");
        assert!(saved.contains("allow_plain_ftp = true"), "{saved}");

        // Nothing is saved, so the panel asks, and again after a wrong password.
        wait("files-password", true, cx);
        cx.simulate_input("wrong");
        cx.simulate_keystrokes("enter");
        wait("files-problem", true, cx);
        click("files-connect", cx);
        cx.simulate_input("secret");
        cx.simulate_keystrokes("enter");
        wait("remote-hello.txt", true, cx);
        assert!(cx.debug_bounds("files-password").is_none());
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(!saved.contains("secret"), "{saved}");
        // A file opens in a tab, and every save goes back.
        let until = |what: &str,
                     cx: &mut VisualTestContext,
                     is_so: &dyn Fn(&mut VisualTestContext) -> bool| {
            let begin = Instant::now();
            cx.run_until_parked();
            while !is_so(cx) {
                assert!(begin.elapsed() < PATIENCE, "{what}");
                thread::sleep(Duration::from_millis(10));
                cx.executor().advance_clock(settings::SETTLE);
                cx.run_until_parked();
            }
        };
        let content = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |this, cx| {
                this.files.shown().map(|file| file.read(cx).content(cx).1)
            })
        };
        let open = |text: &str, cx: &mut VisualTestContext| {
            click("remote-hello.txt", cx);
            click("files-open", cx);
            until("the file did not open", cx, &|cx| {
                content(cx).as_deref() == Some(text)
            });
        };
        let is_there = |text: &str| server.get("/home/hello.txt").unwrap() == text.as_bytes();
        let save = key("cmd-s", "ctrl-s");
        let close = key("cmd-w", "ctrl-shift-w");
        // The question waits for what is still on its way.
        let answer = |answer: &str, cx: &mut VisualTestContext| {
            cx.simulate_keystrokes(close);
            until("nobody asked", cx, &|cx| cx.has_pending_prompt());
            cx.simulate_prompt_answer(answer);
            cx.run_until_parked();
        };
        let is_closed = |cx: &mut VisualTestContext| content(cx).is_none();
        open("hello", cx);
        cx.simulate_input("1");
        cx.simulate_keystrokes(save);
        until("the save did not reach the server", cx, &|_| {
            is_there("1hello")
        });
        // It closes on its own once the server has it.
        cx.simulate_input("2");
        answer("Save", cx);
        until("the file did not close", cx, &is_closed);
        assert!(is_there("12hello"));

        // What did not arrive is not lost without a question.
        open("12hello", cx);
        server
            .is_full
            .store(true, std::sync::atomic::Ordering::Relaxed);
        cx.simulate_input("3");
        cx.simulate_keystrokes(save);
        until("nobody told that it failed", cx, &|cx| {
            cx.debug_bounds("file-send-again").is_some()
        });
        // Nor once its line is gone from the list.
        cx.update(|_, cx| crate::transfers::clear(cx));
        answer("Cancel", cx);
        assert_eq!(content(cx).as_deref(), Some("312hello"));
        answer("Close Anyway", cx);
        until("the file did not close", cx, &is_closed);
        assert!(is_there("12hello"));

        // Given up means that the file comes from the server again.
        open("12hello", cx);
        cx.simulate_input("4");
        cx.simulate_keystrokes(save);
        until("nobody told that it failed", cx, &|cx| {
            cx.debug_bounds("file-send-again").is_some()
        });
        server
            .is_full
            .store(false, std::sync::atomic::Ordering::Relaxed);
        answer("Try Again", cx);
        until("the file did not close", cx, &is_closed);
        assert!(is_there("412hello"));

        // Somebody else wrote the file in the meantime.
        open("412hello", cx);
        server.put("/home/hello.txt", b"theirs");
        cx.simulate_input("5");
        cx.simulate_keystrokes(save);
        until("nobody told about the conflict", cx, &|cx| {
            cx.debug_bounds("file-send-anyway").is_some()
        });
        assert!(is_there("theirs"));
        answer("Overwrite", cx);
        until("the file did not close", cx, &is_closed);
        assert!(is_there("5412hello"));

        // It has no terminal, and its tab leads back to the files of the pane.
        wait_for(&workspace, cx, &[1], (0, 0));
        click("panel-files", cx);
        wait("remote-hello.txt", false, cx);

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn forwarded_ports_are_turned_on_and_off(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-forward-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Nothing answers there.
        let settings = "[[hosts]]\nname = \"nt-ports\"\ntarget = \"me@127.0.0.1\"\nport = 1\n\
                        forwards = [\"L 18080:localhost:80\", \"D 11080\"]\n";
        std::fs::write(dir.join("config.toml"), settings).unwrap();
        let (client, mux) = start("forward", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(name).expect(name);
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };

        cx.deactivate_window();
        click("forward-1", cx);
        wait_for(&workspace, cx, &[1, 1], (1, 0));
        let pane = workspace.read_with(cx, |this, _| {
            let host = &this.hosts[0];
            assert!(this.forwarding(host, &host.forwards[0]).is_empty());
            let panes = this.forwarding(host, &host.forwards[1]);
            assert_eq!(panes.len(), 1);
            assert!(this.panes[&panes[0]].program.is_forward());
            panes[0]
        });
        // What went wrong stays to be read, but does not count as on.
        wait_for_text(&client, pane, "The connection failed", cx);
        let start = Instant::now();
        while !workspace.read_with(cx, |this, _| this.panes[&pane].program.ssh.is_empty()) {
            assert!(start.elapsed() < Duration::from_secs(10));
            thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }
        while cx.shown_system_notifications().is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10), "nobody was told");
            thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }
        assert_eq!(cx.shown_system_notifications()[0].body, "nt-ports D 11080");
        click("forward-1", cx);
        wait_for(&workspace, cx, &[1], (0, 0));

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn the_sidebar_finds_hosts_by_name_and_tag(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-host-search-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let settings = "[[hosts]]\nname = 'nt-web'\ntags = ['prod', 'eu']\n\
                        [[hosts]]\nname = 'nt-db'\ntags = ['dev']";
        std::fs::write(dir.join("config.toml"), settings).unwrap();
        let (client, mux) = start("host-search", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let login = teleport::Login {
            proxy: "tp.example.com:443".into(),
            user: Some("alice".into()),
            cluster: "main".into(),
            logins: vec!["me".into()],
            until: None,
        };
        let node = |name: &str, label: &str| teleport::Node {
            name: name.into(),
            labels: vec![label.into()],
            port: None,
        };
        let teleport = Teleport {
            program: Some("tsh".into()),
            status: Some(teleport::Status::LoggedIn(login)),
            nodes: vec![node("t-1", "env=prod"), node("t-2", "env=dev")],
            ..Teleport::default()
        };
        cx.update(|_, cx| cx.set_global(teleport));
        cx.run_until_parked();
        let shown = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            ["saved-nt-web", "saved-nt-db", "node-t-1", "node-t-2"]
                .map(|name| cx.debug_bounds(name).is_some())
        };
        assert_eq!(shown(cx), [true; 4]);

        let bounds = cx.debug_bounds("host-search").expect("no search");
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.simulate_input("PROD");
        assert_eq!(shown(cx), [true, false, true, false]);
        cx.simulate_input(" eu web");
        assert_eq!(shown(cx), [true, false, false, false]);
        // On macOS, these keys send text to the terminal when that has the keyboard.
        cx.simulate_keystrokes(key("cmd-left", "home"));
        cx.simulate_input("web ");
        assert_eq!(shown(cx), [true, false, false, false]);
        cx.simulate_keystrokes(key("cmd-right", "end"));
        cx.simulate_input("x");
        assert_eq!(shown(cx), [false; 4]);
        cx.simulate_keystrokes("escape");
        assert_eq!(shown(cx), [true; 4]);
        // The keyboard is back in the terminal.
        cx.simulate_input("prod");
        assert_eq!(shown(cx), [true; 4]);

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn a_new_connection_is_saved_for_later(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-new-host-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        std::fs::write(&file, "# mine\n").unwrap();
        let (client, mux) = start("new-host", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(name).expect(name);
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        let is_open = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            workspace.read_with(cx, |this, _| this.host_form.is_some())
        };

        click("new-host", cx);
        // Nothing to connect to yet.
        cx.simulate_keystrokes("enter");
        assert!(is_open(cx));
        cx.simulate_input("me@nt-web");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("99999");
        click("host-save", cx);
        assert!(is_open(cx));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "# mine\n");

        cx.simulate_keystrokes("backspace tab");
        cx.simulate_input("nt-saved");
        click("host-save", cx);
        assert!(!is_open(cx));
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("# mine"), "{saved}");
        let host = workspace.read_with(cx, |this, _| {
            let mut hosts = this.hosts.iter();
            hosts.find(|host| host.name == "nt-saved").cloned()
        });
        let host = host.expect("the sidebar has the new host");
        assert_eq!(host.argv(), ["ssh", "-p", "9999", "me@nt-web"]);

        // The same name again is refused, and the terminal gets the keyboard back.
        cx.dispatch_action(AddHost);
        cx.simulate_input("nt-saved");
        click("host-save", cx);
        assert!(is_open(cx));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);
        cx.simulate_keystrokes("escape");
        assert!(!is_open(cx));
        wait_for(&workspace, cx, &[1], (0, 0));

        // Those in the settings come first. The click does not connect as well.
        click("edit-host-0", cx);
        assert!(is_open(cx));
        cx.simulate_input("2");
        click("host-save", cx);
        assert!(!is_open(cx));
        let host = workspace.read_with(cx, |this, _| this.hosts[0].clone());
        assert_eq!(host.name, "nt-saved");
        assert_eq!(host.argv(), ["ssh", "-p", "9999", "me@nt-web2"]);
        wait_for(&workspace, cx, &[1], (0, 0));

        click("edit-host-0", cx);
        click("host-delete", cx);
        assert!(is_open(cx));
        click("host-delete", cx);
        assert!(!is_open(cx));
        let left = std::fs::read_to_string(&file).unwrap();
        assert!(
            left.contains("# mine") && !left.contains("nt-saved"),
            "{left}"
        );

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn passwords_go_to_the_keychain_and_not_to_the_file(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-password-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        std::fs::write(&file, "").unwrap();
        let (client, mux) = start("password", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(name).expect(name);
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        let is_open = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            workspace.read_with(cx, |this, _| this.host_form.is_some())
        };
        let first = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            workspace.read_with(cx, |this, _| this.hosts[0].clone())
        };

        click("new-host", cx);
        cx.simulate_input("me@nt-secret");
        click("host-save-password", cx);
        // There is no password yet.
        click("host-save", cx);
        assert!(is_open(cx));
        cx.simulate_input(" hunter2");
        click("host-save", cx);
        assert!(!is_open(cx));
        let old = first(cx);
        assert!(old.uses_saved_password());
        assert_eq!(password::load(&old).unwrap(), " hunter2");
        let saved = std::fs::read_to_string(&file).unwrap();
        assert!(saved.contains("save_password = true"), "{saved}");
        assert!(!saved.contains("hunter2"), "{saved}");

        // Another address does not get the password.
        click("edit-host-0", cx);
        cx.simulate_input("2");
        click("host-save", cx);
        assert!(is_open(cx));
        cx.simulate_keystrokes("up");
        cx.simulate_input("other");
        click("host-save", cx);
        assert!(!is_open(cx));
        let new = first(cx);
        assert_eq!(password::load(&new).unwrap(), "other");
        assert!(password::load(&old).is_err());

        // Turning it off deletes the password, and so does deleting the host.
        click("edit-host-0", cx);
        click("host-save-password", cx);
        click("host-save", cx);
        assert!(!first(cx).uses_saved_password());
        assert!(password::load(&new).is_err());
        click("edit-host-0", cx);
        click("host-save-password", cx);
        cx.simulate_input("third");
        click("host-save", cx);
        assert_eq!(password::load(&new).unwrap(), "third");
        click("edit-host-0", cx);
        click("host-delete", cx);
        click("host-delete", cx);
        cx.run_until_parked();
        assert!(password::load(&new).is_err());

        // With a private key it is the passphrase, wherever the host leads.
        click("new-host", cx);
        cx.simulate_input("me@nt-key");
        cx.simulate_keystrokes("tab tab tab");
        cx.simulate_input("~/.ssh/nt-none");
        click("host-save-password", cx);
        cx.simulate_input("hunter2");
        click("host-save", cx);
        assert!(!is_open(cx));
        assert_eq!(first(cx).address(), "key:~/.ssh/nt-none");
        click("edit-host-0", cx);
        cx.simulate_input("2");
        click("host-save", cx);
        assert!(!is_open(cx));
        let moved = first(cx);
        assert_eq!(moved.target.as_deref(), Some("me@nt-key2"));
        assert_eq!(password::load(&moved).unwrap(), "hunter2");

        // A key from the file dialog. Closing the dialog keeps the old one.
        click("edit-host-0", cx);
        click("host-key-file", cx);
        cx.simulate_path_prompt_response(|_| None);
        click("host-save", cx);
        assert_eq!(first(cx).address(), "key:~/.ssh/nt-none");
        click("edit-host-0", cx);
        click("host-save-password", cx);
        click("host-key-file", cx);
        let key = std::env::home_dir().unwrap().join(".ssh/nt-picked");
        cx.simulate_path_prompt_response(|_| Some(vec![key]));
        click("host-save", cx);
        assert!(!is_open(cx));
        let picked = first(cx);
        assert_eq!(picked.identity_file.as_deref(), Some("~/.ssh/nt-picked"));
        assert!(password::load(&moved).is_err());
        click("edit-host-0", cx);
        click("host-delete", cx);
        click("host-delete", cx);
        cx.run_until_parked();
        assert!(password::load(&moved).is_err());

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn the_theme_editor_shows_changes_and_saves_them(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-theme-editor-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        std::fs::write(&file, "appearance.theme = \"null-dark\"\n").unwrap();
        let (client, mux) = start("theme-editor", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let red = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            workspace.read_with(cx, |this, cx| {
                let pane = this.panes.values().next().unwrap();
                pane.view.read(cx).look().colors.palette[1]
            })
        };
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(name).expect(name);
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        let old = red(cx);

        // Another theme next to the one in use changes no pane.
        let compared = |cx: &mut VisualTestContext| {
            workspace.read_with(cx, |this, cx| {
                let editor = &this.settings.as_ref().unwrap().editor;
                editor.read(cx).compared().map(|(name, _)| name)
            })
        };
        cx.dispatch_action(OpenSettings);
        click("page-ThemeEditor", cx);
        click("theme-compare", cx);
        let first = compared(cx).unwrap();
        assert_ne!(first, "null-dark");
        click("compare-next", cx);
        assert_ne!(compared(cx).unwrap(), first);
        click("compare-previous", cx);
        assert_eq!(compared(cx).unwrap(), first);
        assert_eq!(red(cx), old);
        click("theme-compare", cx);
        assert_eq!(compared(cx), None);
        cx.simulate_keystrokes("escape");

        // Closing the settings takes back what is not saved.
        cx.dispatch_action(OpenSettings);
        click("page-ThemeEditor", cx);
        click("swatch-1", cx);
        click("theme-shade", cx);
        assert_ne!(red(cx), old);
        click("theme-revert", cx);
        assert_eq!(red(cx), old);
        click("theme-shade", cx);
        let picked = red(cx);
        assert_ne!(picked, old);
        cx.simulate_keystrokes("escape");
        assert_eq!(red(cx), old);

        cx.dispatch_action(OpenSettings);
        click("page-ThemeEditor", cx);
        click("swatch-1", cx);
        click("theme-shade", cx);
        click("theme-copy", cx);
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        assert!(copied.unwrap().contains(&format!("#{picked:06x}")));
        click("theme-save", cx);
        cx.simulate_keystrokes("escape");
        assert_eq!(red(cx), picked);
        let saved = std::fs::read_to_string(&file).unwrap();
        assert_eq!(saved, "appearance.theme = \"null-dark-custom\"\n");
        assert_eq!(cx.update(|_, cx| settings::problem(cx)), None);

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn the_pages_of_the_settings_change_the_file(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-pages-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        std::fs::write(&file, "# mine\n").unwrap();
        let (client, mux) = start("pages", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(name).expect(name);
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        let saved = || std::fs::read_to_string(&file).unwrap();
        let size = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            workspace.read_with(cx, |this, cx| {
                let pane = this.panes.values().next().unwrap();
                pane.view.read(cx).look().font.size
            })
        };

        // Every setting of a page is in view.
        cx.simulate_resize(gpui::size(px(1280.), px(4000.)));
        cx.dispatch_action(OpenSettings);
        click("setting-mux.keep_alive", cx);
        assert_eq!(saved(), "# mine\n[mux]\nkeep_alive = true\n");
        click("reset-mux.keep_alive", cx);
        assert!(!saved().contains("keep_alive"), "{}", saved());
        assert!(cx.debug_bounds("reset-mux.keep_alive").is_none());

        // What is typed applies with Enter, and Escape takes it back.
        click("page-Font", cx);
        click("setting-font.size", cx);
        cx.simulate_keystrokes("secondary-a");
        cx.simulate_input("20");
        cx.simulate_keystrokes("enter");
        assert_eq!(size(cx), 20.);
        cx.simulate_input("5");
        cx.simulate_keystrokes("escape");
        assert_eq!(size(cx), 20.);
        assert!(cx.debug_bounds("settings-screen").is_some());

        // A font is chosen with the keyboard or the mouse, and the fallbacks are a list.
        let fonts = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|_, cx| terminal_view::appearance(cx).font.clone())
        };
        click("choose-font.family", cx);
        assert!(cx.debug_bounds("font-Test Sans").is_some());
        cx.simulate_input("mono");
        cx.run_until_parked();
        assert!(cx.debug_bounds("font-Test Sans").is_none());
        cx.simulate_keystrokes("enter");
        assert_eq!(fonts(cx).family, "Test Mono");
        assert!(cx.debug_bounds("font-picker").is_none());
        click("choose-font.fallback", cx);
        cx.simulate_keystrokes("down enter");
        click("choose-font.fallback", cx);
        click("font-Test Mono", cx);
        assert_eq!(fonts(cx).fallback, ["Test Sans", "Test Mono"]);
        click("choose-font.family", cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("font-picker").is_none());
        assert!(cx.debug_bounds("settings-screen").is_some());

        // A new profile looks the same until something in it changes.
        click("page-Appearance", cx);
        click("profile-add", cx);
        assert!(cx.debug_bounds("setting-problem").is_some());
        click("profile-name", cx);
        cx.simulate_input("work");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("setting-problem").is_none());
        assert!(saved().contains("profile = \"work\""), "{}", saved());
        assert_eq!(size(cx), 20.);
        // Escape keeps the name.
        click("profile-rename", cx);
        cx.simulate_input("shop");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-screen").is_some());
        assert!(saved().contains("profile = \"work\""), "{}", saved());
        click("profile-rename", cx);
        assert!(cx.debug_bounds("profile-delete").is_none());
        cx.simulate_input("shop");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(saved().contains("profile = \"workshop\""), "{}", saved());
        // Another profile takes the question back.
        click("profile-delete", cx);
        click("setting-appearance.profile-default", cx);
        assert!(cx.debug_bounds("profile-rename").is_none());
        assert!(cx.debug_bounds("profile-delete").is_none());
        click("setting-appearance.profile-workshop", cx);
        click("profile-delete", cx);
        assert!(saved().contains("workshop"), "{}", saved());
        click("profile-delete", cx);
        assert!(!saved().contains("workshop"), "{}", saved());
        assert!(cx.debug_bounds("setting-problem").is_none());
        assert!(
            cx.debug_bounds("setting-appearance.profile-workshop")
                .is_none()
        );
        assert_eq!(size(cx), 20.);
        click("page-Font", cx);

        // A mistake stays on the page until it is fixed.
        click("setting-font.size", cx);
        cx.simulate_keystrokes("secondary-a");
        cx.simulate_input("1000");
        click("page-CursorAndWindow", cx);
        assert!(cx.debug_bounds("setting-problem").is_some());
        click("settings-done", cx);
        assert!(cx.debug_bounds("setting-font.size").is_some());
        cx.simulate_keystrokes("secondary-a");
        cx.simulate_input("21");
        click("page-CursorAndWindow", cx);
        assert_eq!(size(cx), 21.);
        click("setting-cursor.shape-bar", cx);
        assert!(saved().contains("shape = \"bar\""), "{}", saved());

        // An entry of a list is added, changed and removed.
        click("page-Shell", cx);
        click("snippets-add", cx);
        cx.simulate_input("disk");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("entry-problem").is_some());
        click("snippets-field-1", cx);
        cx.simulate_input("df -h");
        click("entry-save", cx);
        let snippets = |cx: &mut VisualTestContext| {
            let snippets = cx.update(|_, cx| settings::snippets(cx).to_vec());
            snippets
                .into_iter()
                .map(|it| (it.name, it.command))
                .collect::<Vec<_>>()
        };
        assert_eq!(snippets(cx), [("disk".into(), "df -h".into())]);
        click("snippets-edit-0", cx);
        cx.simulate_input("s");
        // Leaving the page saves it too.
        click("page-Agents", cx);
        assert_eq!(snippets(cx), [("disks".into(), "df -h".into())]);
        click("page-Shell", cx);
        click("snippets-remove-0", cx);
        assert_eq!(snippets(cx), []);

        // A key goes from one action to another, and back with a reset.
        click("page-Keymap", cx);
        let new_tab = key("cmd-t", "ctrl-shift-t");
        click("key-tab::next", cx);
        cx.simulate_keystrokes("a");
        cx.run_until_parked();
        assert!(cx.debug_bounds("key-problem").is_some());
        click("key-tab::next", cx);
        cx.simulate_keystrokes(new_tab);
        cx.executor().advance_clock(crate::keymap_editor::NEXT_KEY);
        cx.run_until_parked();
        let shown = |action: &dyn gpui::Action, cx: &mut VisualTestContext| {
            cx.update(|window, cx| shortcut(action, window, cx))
        };
        assert!(shown(&NewTab, cx).is_none());
        assert!(shown(&NextTab, cx).is_some());
        assert_eq!(workspace.read_with(cx, |this, _| this.tabs.list().len()), 1);
        click("key-reset-tab::next", cx);
        assert!(shown(&NewTab, cx).is_some());
        assert!(!saved().contains("tab::"), "{}", saved());
        click("key-tab::new", cx);
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();
        assert!(shown(&NewTab, cx).is_none());
        click("key-tab::new", cx);
        cx.simulate_keystrokes(new_tab);
        cx.executor().advance_clock(crate::keymap_editor::NEXT_KEY);
        cx.run_until_parked();
        assert!(shown(&NewTab, cx).is_some());
        assert!(
            cx.debug_bounds("key-reset-tab::new").is_none(),
            "{}",
            saved()
        );

        // Keys that follow each other are one shortcut.
        click("key-tab::next", cx);
        cx.simulate_keystrokes("ctrl-a");
        cx.run_until_parked();
        assert!(cx.debug_bounds("key-hint").is_some());
        cx.simulate_keystrokes("c");
        cx.executor().advance_clock(crate::keymap_editor::NEXT_KEY);
        cx.run_until_parked();
        assert!(cx.debug_bounds("key-hint").is_none());
        assert!(saved().contains("\"ctrl-a c\""), "{}", saved());
        click("key-reset-tab::next", cx);
        assert!(!saved().contains("ctrl-a"), "{}", saved());
        // Leaving the page does not wait for another key.
        click("key-tab::next", cx);
        cx.simulate_keystrokes("ctrl-a");
        click("page-Shell", cx);
        assert!(saved().contains("\"ctrl-a\""), "{}", saved());
        click("page-Keymap", cx);
        click("key-reset-tab::next", cx);

        // A key can type text, and mistakes in it are explained.
        click("texts-add", cx);
        cx.simulate_input("ctrl-a g");
        click("texts-field-1", cx);
        cx.simulate_input("git status \\x");
        click("entry-save", cx);
        assert!(cx.debug_bounds("entry-problem").is_some());
        cx.simulate_keystrokes("backspace");
        cx.simulate_input("r");
        click("entry-save", cx);
        let last = cx.update(|_, cx| settings::key_bindings(cx).unwrap().pop().unwrap());
        assert_eq!(last.key, "ctrl-a g");
        assert_eq!(last.command, Command::SendText("git status \r".into()));
        click("texts-remove-0", cx);
        assert!(!saved().contains("send_text"), "{}", saved());

        // Only the app knows which keys there are.
        click("page-QuickTerminal", cx);
        let before = saved();
        click("setting-quick_terminal.hotkey", cx);
        cx.simulate_keystrokes("secondary-a");
        cx.simulate_input("alt-moon");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(cx.debug_bounds("setting-problem").is_some());
        assert_eq!(saved(), before);
        cx.simulate_keystrokes("escape escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-screen").is_none());

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn themes_show_while_selected_and_stay_once_chosen(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-themes-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        std::fs::write(&file, "appearance.theme = \"null-dark\" # mine\n").unwrap();
        let (client, mux) = start("themes", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let background = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let pane = workspace.read_with(cx, |this, cx| {
                let pane = this.panes.values().next().unwrap();
                pane.view.read(cx).look().colors.background
            });
            let window = cx.update(|_, cx| terminal_view::appearance(cx).colors.background);
            assert_eq!(pane, window);
            pane
        };
        let (dark, light) = (0x0f1117, 0xf7f8fa);
        let open = |cx: &mut VisualTestContext| {
            cx.simulate_keystrokes(key("cmd-shift-p", "ctrl-shift-p"));
            cx.simulate_input("theme select");
            cx.simulate_keystrokes("enter");
        };

        // It starts at the current theme, which is followed by the light one.
        open(cx);
        assert_eq!(background(cx), dark);
        cx.simulate_keystrokes("down");
        assert_eq!(background(cx), light);
        cx.simulate_keystrokes("escape");
        assert_eq!(background(cx), dark);

        open(cx);
        cx.simulate_input("null-light");
        assert_eq!(background(cx), light);
        cx.simulate_keystrokes("enter");
        assert!(workspace.read_with(cx, |this, _| this.palette.is_none()));
        assert_eq!(background(cx), light);
        let saved = std::fs::read_to_string(&file).unwrap();
        assert_eq!(saved, "appearance.theme = \"null-light\" # mine\n");

        // Before the first theme comes the last one that works.
        std::fs::create_dir_all(dir.join("themes")).unwrap();
        std::fs::write(dir.join("themes/broken.toml"), "kind = 3").unwrap();
        cx.dispatch_action(PreviousTheme);
        assert_eq!(background(cx), dark);
        cx.dispatch_action(PreviousTheme);
        cx.run_until_parked();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert_eq!(saved, "appearance.theme = \"null-color-blind\" # mine\n");
        assert_eq!(cx.update(|_, cx| settings::problem(cx)), None);
        cx.dispatch_action(NextTheme);
        assert_eq!(background(cx), dark);

        // Opening the settings file leaves a file as it is, and creates a missing one.
        let saved = std::fs::read_to_string(&file).unwrap();
        cx.dispatch_action(OpenSettingsFile);
        assert_eq!(cx.opened_path(), Some(file.clone()));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), saved);
        std::fs::remove_file(&file).unwrap();
        cx.dispatch_action(OpenSettingsFile);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "");

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn links_open_with_the_modifier_held(cx: &mut TestAppContext) {
        let (client, mux) = start("links", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        let script = "printf '\\033[H\\033[Jhttps://exam''ple.com/a\\n'; exec cat\r";
        let data = script.into();
        client.call(Request::Input { pane, data }).unwrap();
        wait_for_text(&client, pane, "https://example.com/a", cx);

        let at = point(px(LEFT + 60.), px(TOP + 20.));
        cx.simulate_click(at, Modifiers::none());
        assert_eq!(cx.opened_url(), None);
        let held = cx.update(|_, cx| Modifiers::secondary_key(cx));
        cx.simulate_mouse_move(at, None, Modifiers::none());
        cx.simulate_modifiers_change(held);
        let start = Instant::now();
        while cx.opened_url().is_none() {
            assert!(start.elapsed() < PATIENCE, "the link did not open");
            cx.run_until_parked();
            cx.simulate_click(at, held);
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(cx.opened_url().unwrap(), "https://example.com/a");

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn the_font_size_changes_in_one_pane(cx: &mut TestAppContext) {
        let (client, mux) = start("zoom", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        cx.simulate_keystrokes(key("cmd-d", "ctrl-shift-d"));
        wait_for(&workspace, cx, &[2], (0, 1));
        let panes = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().layout.panes());

        let rows = |pane| match client.call(Request::GetFrame { pane, since: 0 }) {
            Ok(Response::Frame(frame)) => frame.changed.len(),
            other => panic!("{other:?}"),
        };
        let wait = |cx: &mut VisualTestContext, what: &str, done: &dyn Fn() -> bool| {
            let start = Instant::now();
            loop {
                cx.run_until_parked();
                if done() {
                    return;
                }
                assert!(start.elapsed() < PATIENCE, "{what}");
                thread::sleep(Duration::from_millis(10));
            }
        };
        wait(cx, "the panes differ", &|| rows(panes[0]) == rows(panes[1]));
        let normal = rows(panes[0]);
        for _ in 0..5 {
            cx.simulate_keystrokes(key("cmd-=", "ctrl-="));
        }
        wait(cx, "the text did not grow", &|| rows(panes[1]) < normal);
        assert_eq!(rows(panes[0]), normal);
        cx.simulate_keystrokes(key("cmd-0", "ctrl-0"));
        wait(cx, "the size was not reset", &|| rows(panes[1]) == normal);
        for _ in 0..5 {
            cx.simulate_keystrokes(key("cmd--", "ctrl--"));
        }
        wait(cx, "the text did not shrink", &|| rows(panes[1]) > normal);
        assert_eq!(rows(panes[0]), normal);

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn keys_can_be_released_or_send_text(cx: &mut TestAppContext) {
        let (client, mux) = start("keys", cx);
        cx.update(|cx| {
            let mut keys = Config::default().keybindings;
            let split = key("cmd-d", "ctrl-shift-d");
            for (key, command) in [
                (split, Command::Action("none".into())),
                ("f5", Command::SendText("echo se''nt\r".into())),
            ] {
                let key = key.into();
                keys.push(config::KeyBinding { key, command });
            }
            keymap::apply(keymap::load(&keys, cx).unwrap(), cx);
        });
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        cx.simulate_keystrokes(key("cmd-d", "ctrl-shift-d"));
        cx.simulate_keystrokes("f5");
        wait_for_text(&client, pane, "sent", cx);
        wait_for(&workspace, cx, &[1], (0, 0));
        cx.update(|window, cx| {
            assert_eq!(shortcut(&SplitRight, window, cx), None);
            assert!(shortcut(&SplitDown, window, cx).is_some());
        });

        // The find bar keeps the keyboard to itself.
        cx.simulate_keystrokes(key("cmd-f", "ctrl-shift-f"));
        let input = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let range = TextRange {
                start: TextPoint { line: 0, col: 0 },
                end: TextPoint { line: 23, col: 0 },
                block: false,
            };
            match client.call(Request::GetText { pane, range }) {
                Ok(Response::Text(text)) => text.matches("se''nt").count(),
                other => panic!("{other:?}"),
            }
        };
        let before = input(cx);
        cx.simulate_keystrokes("f5");
        thread::sleep(Duration::from_millis(200));
        assert_eq!(input(cx), before);

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn ctrl_c_copies_a_selection_unless_turned_off(cx: &mut TestAppContext) {
        // Ctrl+C always goes to the program there.
        if cfg!(target_os = "macos") {
            return;
        }
        let (client, mux) = start("ctrl-c", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        // Clearing with 2J instead would move the command into the scrollback, as the first line.
        let script = "trap '' INT; printf '\\033[H\\033[Jsel''ected\\n'; exec cat\r";
        let data = script.into();
        client.call(Request::Input { pane, data }).unwrap();
        wait_for_text(&client, pane, "selected", cx);
        let select_and_press = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            // On the first line. Dragging in the padding above it would scroll.
            let at = |x: f32| point(gpui::px(LEFT + x), gpui::px(TOP + 20.));
            cx.simulate_mouse_down(at(1.), MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(at(200.), MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(at(200.), MouseButton::Left, Modifiers::none());
            cx.simulate_keystrokes("ctrl-c");
        };
        let clipboard = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()))
        };

        cx.update(|_, cx| terminal_view::set_copy_on_ctrl_c(false, cx));
        select_and_press(cx);
        wait_for_text(&client, pane, "^C", cx);
        assert_eq!(clipboard(cx), None);

        cx.update(|_, cx| terminal_view::set_copy_on_ctrl_c(true, cx));
        let start = Instant::now();
        while clipboard(cx).is_none_or(|text| !text.contains("selected")) {
            assert!(start.elapsed() < PATIENCE, "nothing was copied");
            select_and_press(cx);
            thread::sleep(Duration::from_millis(10));
        }

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn a_click_lets_an_agent_read_another_pane(cx: &mut TestAppContext) {
        use std::io::{BufRead, BufReader, Write};
        let (client, mux) = start("permission", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let target = workspace.read_with(cx, |this, _| this.focused_pane().unwrap());

        let file = std::env::temp_dir().join(format!("nt-permission-{}", std::process::id()));
        let script = format!(
            "printf %s \"$NULL_TERM_PANE_TOKEN\" > '{0}.new'; mv '{0}.new' '{0}'; exec cat",
            file.display()
        );
        let mut request = spawn_shell(SpawnTarget::NewTab { window: None }, None);
        if let Request::SpawnPane {
            cmd, target: place, ..
        } = &mut request
        {
            *cmd = Some(vec!["/bin/sh".into(), "-c".into(), script]);
            *place = SpawnTarget::Split {
                pane: target,
                dir: SplitDir::Right,
                ratio: 0.5,
            };
        }
        client.call(request).unwrap();
        let begin = Instant::now();
        let token = loop {
            if let Ok(token) = std::fs::read_to_string(&file) {
                break token;
            }
            assert!(begin.elapsed() < PATIENCE, "the pane left no token");
            thread::sleep(Duration::from_millis(10));
        };
        std::fs::remove_file(&file).unwrap();

        let socket = format!("nt-gui-permission-{}.sock", std::process::id());
        let stream = ipc::open_mcp(&std::env::temp_dir().join(socket), token).unwrap();
        let mut agent = BufReader::new(stream);
        for message in [
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1" },
            }}),
            serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            serde_json::json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
                "name": "read_pane", "arguments": { "pane": target },
            }}),
        ] {
            writeln!(agent.get_mut(), "{message}").unwrap();
        }
        let begin = Instant::now();
        let allow = loop {
            cx.run_until_parked();
            if let Some(allow) = cx.debug_bounds("permission-once") {
                break allow;
            }
            assert!(begin.elapsed() < PATIENCE, "no card");
            thread::sleep(Duration::from_millis(10));
        };
        cx.simulate_click(allow.center(), gpui::Modifiers::default());
        let mut answer = String::new();
        for _ in 0..2 {
            answer.clear();
            agent.read_line(&mut answer).unwrap();
        }
        let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["result"]["structuredContent"]["pane"], target);
        let begin = Instant::now();
        while cx.debug_bounds("permission-card").is_some() {
            assert!(begin.elapsed() < PATIENCE, "the card stays");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }

        // The same from a notification, while another app is in front.
        cx.deactivate_window();
        let call = serde_json::json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
            "name": "read_pane", "arguments": { "pane": target },
        }});
        writeln!(agent.get_mut(), "{call}").unwrap();
        let begin = Instant::now();
        let shown = loop {
            cx.run_until_parked();
            if let Some(shown) = cx.shown_system_notifications().pop() {
                break shown;
            }
            assert!(begin.elapsed() < PATIENCE, "no notification");
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(shown.actions.len(), 2);
        cx.simulate_system_notification_response(gpui::SystemNotificationResponse {
            tag: shown.tag.clone(),
            action_id: Some(shown.actions[0].id.clone()),
        });
        cx.run_until_parked();
        let mut answer = String::new();
        agent.read_line(&mut answer).unwrap();
        let answer: serde_json::Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["result"]["structuredContent"]["pane"], target);
        let begin = Instant::now();
        while !cx.dismissed_system_notifications().contains(&shown.tag) {
            assert!(begin.elapsed() < PATIENCE, "the notification stays");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        remove_window(&workspace, cx);
    }

    #[gpui::test]
    fn a_click_pairs_an_agent_outside_of_null_term(cx: &mut TestAppContext) {
        let (client, mux) = start("pair", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));

        let (sender, answer) = std::sync::mpsc::channel();
        let request = Request::PairMcp {
            name: "editor".into(),
            config: "/some/mcp.json".into(),
        };
        client.request(request, move |result| {
            let _ = sender.send(result);
        });
        let begin = Instant::now();
        let allow = loop {
            cx.run_until_parked();
            if let Some(allow) = cx.debug_bounds("permission-once") {
                break allow;
            }
            assert!(begin.elapsed() < PATIENCE, "no card");
            thread::sleep(Duration::from_millis(10));
        };
        assert!(cx.debug_bounds("permission-session").is_none());
        cx.simulate_click(allow.center(), gpui::Modifiers::default());
        let answer = answer.recv_timeout(PATIENCE).unwrap();
        assert!(matches!(answer, Ok(Response::Text(_))), "{answer:?}");

        // The settings list it, and a click there ends it.
        cx.dispatch_action(OpenSettings);
        cx.run_until_parked();
        let page = cx.debug_bounds("page-Mcp").unwrap();
        cx.simulate_click(page.center(), gpui::Modifiers::default());
        let begin = Instant::now();
        let remove = loop {
            cx.run_until_parked();
            if let Some(remove) = cx.debug_bounds("unpair-0") {
                break remove;
            }
            assert!(begin.elapsed() < PATIENCE, "not listed");
            thread::sleep(Duration::from_millis(10));
        };
        assert!(cx.debug_bounds("preview-notice").is_none());
        cx.simulate_click(remove.center(), gpui::Modifiers::default());
        while cx.debug_bounds("unpair-0").is_some() {
            assert!(begin.elapsed() < PATIENCE, "still listed");
            thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }
        assert!(cx.debug_bounds("mcp-page").is_some());
        let left = client.call(Request::GetPairs).unwrap();
        assert!(
            matches!(&left, Response::Pairs(pairs) if pairs.is_empty()),
            "{left:?}"
        );

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        remove_window(&workspace, cx);
    }

    #[gpui::test]
    fn the_sidebar_hides_and_its_parts_fold(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-fold-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("config.toml"), "[[hosts]]\nname = 'nt-web'").unwrap();
        let (client, mux) = start("fold", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(name).expect(name);
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        assert!(cx.debug_bounds("tab-0").is_some());
        click("fold-Sessions", cx);
        assert!(cx.debug_bounds("tab-0").is_none());
        assert!(cx.debug_bounds("new-host").is_some());

        // The terminal takes the room, and what is folded stays so.
        click("toggle-sidebar", cx);
        assert!(cx.debug_bounds("sidebar").is_none());
        cx.simulate_keystrokes(key("cmd-b", "ctrl-shift-b"));
        cx.run_until_parked();
        assert!(cx.debug_bounds("sidebar").is_some());
        assert!(cx.debug_bounds("tab-0").is_none());
        click("fold-Sessions", cx);
        assert!(cx.debug_bounds("tab-0").is_some());

        // A hidden search field does not keep the keyboard.
        let search = workspace.read_with(cx, |this, cx| this.host_search.read(cx).focus_handle(cx));
        for hide in ["fold-Hosts", "toggle-sidebar"] {
            click("host-search", cx);
            assert!(cx.update(|window, _| search.is_focused(window)));
            click(hide, cx);
            assert!(cx.debug_bounds("host-search").is_none());
            assert!(!cx.update(|window, _| search.is_focused(window)), "{hide}");
            click(hide, cx);
        }

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        remove_window(&workspace, cx);
    }

    #[gpui::test]
    fn panels_and_settings_open_and_close(cx: &mut TestAppContext) {
        let (client, mux) = start("panels", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(name).expect(name);
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        assert!(cx.debug_bounds("status-bar").is_some());
        assert!(cx.debug_bounds("sidebar").is_some());
        assert!(cx.debug_bounds("file-panel").is_some());
        click("panel-agent", cx);
        assert!(cx.debug_bounds("agent-panel").is_some());
        assert!(cx.debug_bounds("file-panel").is_none());
        click("toggle-panel", cx);
        assert!(cx.debug_bounds("right-sidebar").is_none());
        click("toggle-panel", cx);
        assert!(cx.debug_bounds("file-panel").is_some());
        click("panel-agent", cx);
        // There is none in the settings.
        assert!(cx.debug_bounds("agent-start-0").is_none());

        cx.simulate_keystrokes(key("cmd-,", "ctrl-,"));
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-screen").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("settings-screen").is_none());
        // The terminal has the keyboard again.
        wait_for(&workspace, cx, &[1], (0, 0));

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn suggested_commands_are_typed_but_not_run(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-suggest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("agent.py");
        let answer = r#"[{\"command\": \"echo one\", \"about\": \"First\"},
            {\"command\": \"echo t''wo\", \"about\": \"Second\", \"risk\": \"network\"}]"#;
        let answer = answer.replace('\n', " ");
        let agent = ECHO_AGENT.replace("\"You said \" + text", &format!("\"{answer}\""));
        assert_ne!(agent, ECHO_AGENT);
        std::fs::write(&script, agent).unwrap();
        let (client, mux) = start("suggest", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let pane = workspace.read_with(cx, |this, _| this.focused_pane().unwrap());

        // Hidden without an agent.
        cx.dispatch_action(TogglePalette);
        cx.simulate_input("# say two");
        cx.run_until_parked();
        assert!(cx.debug_bounds("suggestion").is_none());
        cx.simulate_keystrokes("escape");

        let config = format!(
            "[[acp_agents]]\nname = 'Echo'\ncommand = ['python3', '{}']",
            script.display()
        );
        std::fs::write(dir.join("config.toml"), config).unwrap();
        let begin = Instant::now();
        while cx.update(|_, cx| settings::acp_agents(cx).is_empty()) {
            assert!(begin.elapsed() < PATIENCE, "the settings do not change");
            thread::sleep(Duration::from_millis(10));
            cx.executor().advance_clock(Duration::from_secs(1));
            cx.run_until_parked();
        }
        // Stands in for a shell that marks its prompts.
        let data = r#"exec sh -c "printf '\033]133;A\007rea''dy> '; exec cat""#;
        let data = format!("{data}\r").into_bytes();
        client.call(Request::Input { pane, data }).unwrap();
        wait_for_text(&client, pane, "ready>", cx);
        let is_open =
            |cx: &mut VisualTestContext| workspace.read_with(cx, |this, _| this.palette.is_some());
        let begin = Instant::now();
        while !workspace.read_with(cx, |this, cx| {
            this.panes[&pane].view.read(cx).is_at_free_prompt()
        }) {
            assert!(begin.elapsed() < PATIENCE, "the prompt is not seen");
            thread::sleep(Duration::from_millis(10));
            // Nothing else draws in tests, and the view fetches once per frame.
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
        }
        cx.simulate_input("#");
        cx.run_until_parked();
        assert!(is_open(cx));
        cx.simulate_input("say two");
        cx.run_until_parked();
        assert!(cx.debug_bounds("suggestion").is_some());
        assert!(cx.debug_bounds("suggest-0").is_none());
        cx.simulate_keystrokes("enter");
        let begin = Instant::now();
        while cx.debug_bounds("suggest-1").is_none() {
            assert!(begin.elapsed() < PATIENCE, "nothing is suggested");
            thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert!(workspace.read_with(cx, |this, _| this.palette.is_none()));
        wait_for_text(&client, pane, "echo t''wo", cx);
        assert!(!screen(&client, pane).contains("\ntwo"));
        // Only at the start of the line.
        cx.simulate_input("#");
        wait_for_text(&client, pane, "echo t''wo#", cx);
        assert!(!is_open(cx));

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Repeats what it is told, and ends when told to quit.
    const ECHO_AGENT: &str = r#"
import json, sys

def send(**message):
    print(json.dumps({"jsonrpc": "2.0", **message}), flush=True)

for line in sys.stdin:
    message = json.loads(line)
    method = message.get("method")
    if method == "initialize":
        can = {"loadSession": True, "sessionCapabilities": {"list": {}}}
        send(id=message["id"], result={"protocolVersion": 1, "agentCapabilities": can})
    elif method == "session/list":
        session = {"sessionId": "s", "cwd": message["params"]["cwd"], "title": "Old work"}
        send(id=message["id"], result={"sessions": [session]})
    elif method == "session/load":
        send(id=message["id"], result={})
    elif method == "session/new":
        send(id=message["id"], result={"sessionId": "s"})
    elif method == "session/prompt":
        text = message["params"]["prompt"][0]["text"]
        if text == "quit":
            sys.exit()
        content = {"type": "text", "text": "You said " + text}
        update = {"sessionUpdate": "agent_message_chunk", "content": content}
        send(method="session/update", params={"sessionId": "s", "update": update})
        send(id=message["id"], result={"stopReason": "end_turn"})
"#;

    #[gpui::test]
    fn the_agent_panel_talks_with_an_agent(cx: &mut TestAppContext) {
        use mux_protocol::{ChatEntry, ChatState};

        let dir = std::env::temp_dir().join(format!("nt-agent-panel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("agent.py");
        std::fs::write(&script, ECHO_AGENT).unwrap();
        let config = format!(
            "[[acp_agents]]\nname = 'Echo'\ncommand = ['python3', '{}']\n\
             resume = 'echo again-{{{{session}}}}'",
            script.display()
        );
        std::fs::write(dir.join("config.toml"), config).unwrap();
        let (client, mux) = start("agent-panel", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let wait = |name: &'static str, is_there: bool, cx: &mut VisualTestContext| {
            let begin = Instant::now();
            cx.run_until_parked();
            while cx.debug_bounds(name).is_some() != is_there {
                assert!(begin.elapsed() < PATIENCE, "wanted {name}: {is_there}");
                thread::sleep(Duration::from_millis(10));
                cx.run_until_parked();
            }
        };
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            wait(name, true, cx);
            let bounds = cx.debug_bounds(name).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        let is_typing = |cx: &mut VisualTestContext| {
            workspace.update_in(cx, |this, window, cx| {
                this.agent_panel.read(cx).is_typing(window, cx)
            })
        };

        click("panel-agent", cx);
        click("agent-start-0", cx);
        // Only there once the agent waits for a prompt.
        wait("agent-send", true, cx);
        click("agent-input", cx);
        assert!(is_typing(cx));
        cx.simulate_input("hello");
        cx.simulate_keystrokes("enter");
        let answer = ChatEntry::Agent("You said hello".into());
        let begin = Instant::now();
        loop {
            cx.run_until_parked();
            let chat = cx.update(|_, cx| crate::chats::all(cx)[0].clone());
            if chat.state == ChatState::Ready && chat.entries.last() == Some(&answer) {
                assert_eq!(chat.entries[0], ChatEntry::User("hello".into()));
                break;
            }
            assert!(begin.elapsed() < PATIENCE, "{chat:?}");
            thread::sleep(Duration::from_millis(10));
        }

        // The terminal gets the keyboard back, and the conversation stays.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!is_typing(cx));
        click("agent-input", cx);
        click("panel-files", cx);
        assert!(!is_typing(cx));
        click("panel-agent", cx);

        // The last command goes along with a message, once the user has seen it.
        let from = workspace.read_with(cx, |this, _| this.focused_pane().unwrap());
        let data = r#"exec sh -c "printf '\033]133;A\007> \033]133;B\007x\r\n\033]133;C;cmdline_url=make\007broken\r\n\033]133;D;2\007\033]133;A\007> \033]133;B\007'; exec cat""#;
        let data = format!("{data}\r").into_bytes();
        client.call(Request::Input { pane: from, data }).unwrap();
        let begin = Instant::now();
        while !workspace.read_with(cx, |this, _| {
            matches!(this.panes[&from].last_command, Some((Some(2), _)))
        }) {
            assert!(begin.elapsed() < PATIENCE, "the command did not end");
            thread::sleep(Duration::from_millis(10));
            cx.run_until_parked();
        }
        cx.dispatch_action(SendToAgent);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        wait("agent-attached", true, cx);
        click("agent-detach", cx);
        wait("agent-attached", false, cx);
        cx.dispatch_action(SendToAgent);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        wait("agent-attached", true, cx);
        assert!(is_typing(cx));
        // The user can change it first. Enter starts a line there.
        click("agent-attached-text", cx);
        assert!(is_typing(cx));
        for _ in 0..20 {
            cx.simulate_keystrokes("down");
        }
        cx.simulate_keystrokes("enter");
        cx.simulate_input("한국x");
        cx.simulate_keystrokes("backspace left enter up home");
        cx.simulate_input(">");
        click("agent-input", cx);
        cx.simulate_input("why");
        cx.simulate_keystrokes("enter");
        wait("agent-attached", false, cx);
        let begin = Instant::now();
        loop {
            cx.run_until_parked();
            let chat = cx.update(|_, cx| crate::chats::all(cx)[0].clone());
            let is_sent = chat.entries.iter().any(|entry| {
                matches!(entry, ChatEntry::User(text) if text.starts_with("why\n\n")
                    && text.contains("$ make") && text.ends_with("(exit code 2)\n>한\n국"))
            });
            if is_sent && chat.state == ChatState::Ready {
                break;
            }
            assert!(begin.elapsed() < PATIENCE, "{chat:?}");
            thread::sleep(Duration::from_millis(10));
        }

        click("agent-input", cx);
        cx.simulate_input("quit");
        cx.simulate_keystrokes("enter");
        wait("agent-failed", true, cx);
        assert!(!is_typing(cx));
        click("agent-close", cx);
        wait("agent-start-0", true, cx);
        assert!(cx.update(|_, cx| crate::chats::all(cx).is_empty()));

        // An earlier session goes on here, and then in a terminal.
        click("agent-earlier-0", cx);
        click("agent-session-0", cx);
        wait("agent-send", true, cx);
        let old: Vec<_> = workspace.read_with(cx, |this, _| this.panes.keys().copied().collect());
        click("agent-terminal", cx);
        let begin = Instant::now();
        let pane = loop {
            cx.run_until_parked();
            let new = workspace.read_with(cx, |this, _| {
                this.panes.keys().copied().find(|pane| !old.contains(pane))
            });
            if let Some(pane) = new {
                break pane;
            }
            assert!(begin.elapsed() < PATIENCE, "no terminal opens");
            thread::sleep(Duration::from_millis(10));
        };
        wait_for_text(&client, pane, "again-s", cx);
        assert!(cx.update(|_, cx| crate::chats::all(cx).is_empty()));

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn comments_on_changes_go_to_the_agent(cx: &mut TestAppContext) {
        use mux_protocol::{ChatEntry, ChatState};

        let dir = std::env::temp_dir().join(format!("nt-review-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(&repo)
            .status();
        assert!(git.unwrap().success());
        std::fs::write(repo.join("new.txt"), "one\ntwo\n").unwrap();
        let script = dir.join("agent.py");
        std::fs::write(&script, ECHO_AGENT).unwrap();
        let config = format!(
            "[[acp_agents]]\nname = 'Echo'\ncommand = ['python3', '{}']",
            script.display()
        );
        std::fs::write(dir.join("config.toml"), config).unwrap();
        let (client, mux) = start("review", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        let data = format!(
            "printf '\\033]7;file://{}\\007'; exec cat\r",
            repo.display()
        );
        let data = data.into_bytes();
        client.call(Request::Input { pane, data }).unwrap();
        let begin = Instant::now();
        while workspace.read_with(cx, |this, cx| {
            this.agent_panel.read(cx).root.as_ref() != Some(&repo)
        }) {
            assert!(begin.elapsed() < PATIENCE, "the directory did not arrive");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            let begin = Instant::now();
            cx.run_until_parked();
            while cx.debug_bounds(name).is_none() {
                assert!(begin.elapsed() < PATIENCE, "no {name}");
                thread::sleep(Duration::from_millis(10));
                cx.run_until_parked();
            }
            let bounds = cx.debug_bounds(name).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
        };
        let is_typing = |cx: &mut VisualTestContext| {
            workspace.update_in(cx, |this, window, cx| {
                this.agent_panel.read(cx).is_typing(window, cx)
            })
        };

        click("panel-agent", cx);
        click("agent-start-0", cx);
        click("agent-input", cx);
        click("agent-review", cx);
        // The field for messages is hidden.
        assert!(!is_typing(cx));
        // Below the name of the file and what is new about it.
        click("review-line-3", cx);
        assert!(is_typing(cx));
        cx.simulate_input("dropped");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!is_typing(cx));
        assert!(cx.debug_bounds("review-send").is_none());
        click("review-line-3", cx);
        cx.simulate_input("why");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert!(!is_typing(cx));
        click("review-send", cx);
        let answer = "You said Please address these review comments on the changes:\n\n\
                      new.txt:2\n> two\nwhy";
        let answer = ChatEntry::Agent(answer.into());
        let begin = Instant::now();
        loop {
            cx.run_until_parked();
            let chat = cx.update(|_, cx| crate::chats::all(cx)[0].clone());
            if chat.state == ChatState::Ready && chat.entries.last() == Some(&answer) {
                break;
            }
            assert!(begin.elapsed() < PATIENCE, "{chat:?}");
            thread::sleep(Duration::from_millis(10));
        }
        // Back in the conversation.
        assert!(cx.debug_bounds("agent-input").is_some());

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn the_sidebar_lists_the_tabs(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-tab-bar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = "appearance.profiles.default.window.titlebar = \"native\"\n\
                      appearance.profiles.default.tab_bar = \
                      { title = \"here: {cwd_short}\" }";
        std::fs::write(dir.join("config.toml"), config).unwrap();
        let (client, mux) = start("tab-bar", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let title = cx.window_title().unwrap();
        assert!(title.starts_with("here: "), "{title}");
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        let data = b"printf '\\033]7;file:///a/moved\\007'; exec cat\r".to_vec();
        client.call(Request::Input { pane, data }).unwrap();
        let start = Instant::now();
        while cx.window_title().unwrap() != "here: moved" {
            assert!(start.elapsed() < PATIENCE, "the directory did not arrive");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }

        cx.simulate_keystrokes(key("cmd-t", "ctrl-shift-t"));
        wait_for(&workspace, cx, &[1, 1], (1, 0));
        let click = |name: &'static str, cx: &mut VisualTestContext| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(name).expect(name);
            cx.simulate_click(bounds.center(), Modifiers::none());
        };
        // The system has a title bar here.
        assert!(cx.debug_bounds("title-bar").is_none());
        click("tab-0", cx);
        wait_for(&workspace, cx, &[1, 1], (0, 0));
        click("tab-1", cx);
        wait_for(&workspace, cx, &[1, 1], (1, 0));
        click("new-tab", cx);
        wait_for(&workspace, cx, &[1, 1, 1], (2, 0));

        let repo = dir.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        let data = format!(
            "printf '\\033]7;file://{}\\007'; exec cat\r",
            repo.display()
        );
        let data = data.into_bytes();
        client.call(Request::Input { pane, data }).unwrap();
        let start = Instant::now();
        while cx.debug_bounds("workspace-repo").is_none() {
            assert!(start.elapsed() < PATIENCE, "the repository is not listed");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        click("tab-0", cx);
        wait_for(&workspace, cx, &[1, 1, 1], (0, 0));
        click("workspace-repo", cx);
        wait_for(&workspace, cx, &[1, 1, 1], (2, 0));
        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn tabs_open_with_another_shell(cx: &mut TestAppContext) {
        let (client, mux) = start("other-shell", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));

        cx.dispatch_action(OpenShell(Shell::local("sh".into(), "/bin/sh")));
        wait_for(&workspace, cx, &[1, 1], (1, 0));
        let pane = workspace.read_with(cx, |this, _| this.focused_pane().unwrap());
        let data = b"echo \"<$SHELL>\"\r".to_vec();
        client.call(Request::Input { pane, data }).unwrap();
        let begin = Instant::now();
        loop {
            let search = Request::Search {
                pane,
                pattern: "</bin/sh>".into(),
                regex: false,
                case: true,
                from: None,
                dir: mux_protocol::SearchDir::Forward,
            };
            if let Response::Matches(matches) = client.call(search).unwrap()
                && !matches.is_empty()
            {
                break;
            }
            assert!(begin.elapsed() < PATIENCE, "the shell did not answer");
            std::thread::sleep(Duration::from_millis(10));
        }
        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn agents_start_and_get_the_last_command(cx: &mut TestAppContext) {
        let (client, mux) = start("send-agent", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let from = workspace.read_with(cx, |this, _| this.focused_pane().unwrap());

        // No agent runs yet, but a new one can get it.
        cx.dispatch_action(SendToAgent);
        cx.run_until_parked();
        assert!(workspace.read_with(cx, |this, _| this.palette.is_some()));
        cx.simulate_keystrokes("escape");

        cx.dispatch_action(NewAgent);
        cx.run_until_parked();
        assert!(workspace.read_with(cx, |this, _| this.palette.is_some()));
        cx.simulate_keystrokes("escape");

        // Stands in for an agent.
        let name = r#"sh -c "stty -echo -icanon; printf '\033[?2004h\033]7501;state=idle:app=demo\007'; cat -v""#;
        let demo = LaunchAgent {
            name: name.into(),
            dir: None,
        };
        // Nothing starts without text to send.
        let what = Excerpt::LastCommand;
        let source = Source { from, what };
        cx.dispatch_action(SendToNew(source, demo.clone()));
        let start = Instant::now();
        while !cx.has_pending_prompt() {
            assert!(start.elapsed() < PATIENCE, "there is no text yet");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        cx.simulate_prompt_answer("OK");
        wait_for(&workspace, cx, &[1], (0, 0));

        cx.dispatch_action(demo.clone());
        wait_for(&workspace, cx, &[1, 1], (1, 0));
        let to = workspace.read_with(cx, |this, _| this.focused_pane().unwrap());
        let wait_until =
            |cx: &mut VisualTestContext, what: &str, is_so: &dyn Fn(&Workspace) -> bool| {
                let start = Instant::now();
                while !workspace.read_with(cx, |this, _| is_so(this)) {
                    assert!(start.elapsed() < PATIENCE, "{what}");
                    cx.run_until_parked();
                    thread::sleep(Duration::from_millis(10));
                }
            };
        wait_until(cx, "the agent did not start", &|this| {
            this.panes[&to].program.agent.is_some()
        });

        workspace.update_in(cx, |this, window, cx| this.reveal(from, window, cx));
        let data = r#"exec sh -c "printf '\033]133;A\007> \033]133;B\007x\r\n\033]133;C;cmdline_url=make\007broken\r\n\033]133;D;2\007\033]133;A\007> \033]133;B\007'; exec cat""#;
        let data = format!("{data}\r").into_bytes();
        client.call(Request::Input { pane: from, data }).unwrap();
        wait_until(cx, "the command did not end", &|this| {
            matches!(this.panes[&from].last_command, Some((Some(2), _)))
        });
        let start = Instant::now();
        let button = loop {
            if let Some(button) = cx.debug_bounds("ask-agent") {
                break button;
            }
            assert!(start.elapsed() < PATIENCE, "there is no button");
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        };
        cx.simulate_click(button.center(), Modifiers::default());
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        // The user goes on in the agent.
        wait_for(&workspace, cx, &[1, 1], (1, 0));
        let wait_for_command = |cx: &mut VisualTestContext, to: PaneId| {
            let start = Instant::now();
            loop {
                let range = mux_protocol::TextRange {
                    start: mux_protocol::TextPoint { line: 0, col: 0 },
                    end: mux_protocol::TextPoint {
                        line: u32::MAX,
                        col: u16::MAX,
                    },
                    block: false,
                };
                let text = client.call(Request::GetText { pane: to, range }).unwrap();
                if matches!(&text, Response::Text(text) if text.contains("$ make") && text.contains("(exit code 2)"))
                {
                    break;
                }
                assert!(start.elapsed() < PATIENCE, "the agent got {text:?}");
                thread::sleep(Duration::from_millis(10));
                // The window tries again while the agent starts.
                cx.executor().advance_clock(Duration::from_millis(10));
                cx.run_until_parked();
            }
        };
        wait_for_command(cx, to);

        workspace.update_in(cx, |this, window, cx| this.reveal(from, window, cx));
        cx.dispatch_action(SendToNew(source, demo));
        wait_for(&workspace, cx, &[1, 1, 1], (2, 0));
        let new = workspace.read_with(cx, |this, _| this.focused_pane().unwrap());
        wait_for_command(cx, new);
        wait_until(cx, "the new agent is not the last one", &|this| {
            this.last_agent == Some(Receiver::Pane(new))
        });

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }

    #[gpui::test]
    fn a_new_worktree_opens_in_a_tab(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-new-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let commit = "git init -q && git -c user.name=nt -c user.email=nt@localhost \
                      -c commit.gpgsign=false commit -q --allow-empty -m first";
        let mut git = std::process::Command::new("sh");
        assert!(
            git.args(["-c", commit])
                .current_dir(&repo)
                .status()
                .unwrap()
                .success()
        );

        let (client, mux) = start("new-tree", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        let is_open = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            workspace.read_with(cx, |this, _| this.worktree_form.is_some())
        };
        // Without a repository, there is nothing to create.
        cx.dispatch_action(AddWorktree);
        assert!(is_open(cx));
        assert!(cx.debug_bounds("worktree-create").is_none());
        cx.simulate_keystrokes("escape");
        assert!(!is_open(cx));

        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        let data = format!(
            "printf '\\033]7;file://{}\\007'; exec cat\r",
            repo.display()
        );
        let data = data.into_bytes();
        client.call(Request::Input { pane, data }).unwrap();
        let wait_for_part = |name: &'static str, cx: &mut VisualTestContext| {
            let start = Instant::now();
            loop {
                cx.run_until_parked();
                if let Some(bounds) = cx.debug_bounds(name) {
                    return bounds;
                }
                assert!(start.elapsed() < PATIENCE, "{name} does not show");
                thread::sleep(Duration::from_millis(10));
            }
        };
        let add = wait_for_part("new-worktree", cx);
        cx.simulate_click(add.center(), Modifiers::none());
        assert!(is_open(cx));
        cx.simulate_input("a..b");
        cx.simulate_keystrokes("enter");
        let start = Instant::now();
        let has_problem = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            workspace.read_with(cx, |this, cx| {
                let form = this.worktree_form.as_ref().expect("the form stays open");
                form.view.read(cx).has_problem()
            })
        };
        while !has_problem(cx) {
            assert!(start.elapsed() < PATIENCE, "the name is not refused");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!dir.join("repo-worktrees").exists());

        cx.simulate_keystrokes("backspace backspace backspace backspace");
        cx.simulate_input("feat/x");
        cx.simulate_keystrokes("tab");
        cx.simulate_input(
            r#"git branch --show-current; printf '\033]7;file://%s\007' "$PWD"; exec cat"#,
        );
        cx.simulate_keystrokes("enter");
        wait_for(&workspace, cx, &[1, 1], (1, 0));
        assert!(!is_open(cx));
        assert!(dir.join("repo-worktrees/feat-x/.git").exists());
        let pane = workspace.read_with(cx, |this, _| this.tabs.active().unwrap().focused);
        wait_for_text(&client, pane, "feat/x", cx);

        let tree = dir.join("repo-worktrees/feat-x");
        std::fs::write(tree.join("new"), "text").unwrap();
        for answer in ["Cancel", "Remove"] {
            let remove = wait_for_part("remove-workspace-feat-x", cx);
            assert!(cx.debug_bounds("remove-workspace-repo").is_none());
            cx.simulate_click(remove.center(), Modifiers::none());
            let start = Instant::now();
            while !cx.has_pending_prompt() {
                assert!(start.elapsed() < PATIENCE, "removing did not ask");
                cx.run_until_parked();
                thread::sleep(Duration::from_millis(10));
            }
            assert!(tree.join("new").exists());
            cx.simulate_prompt_answer(answer);
            cx.run_until_parked();
        }
        let start = Instant::now();
        while tree.exists() {
            assert!(start.elapsed() < PATIENCE, "the worktree is still there");
            cx.executor().advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!cx.has_pending_prompt());
        wait_for(&workspace, cx, &[1], (0, 0));
        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn panes_of_a_split_have_titles(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-pane-title-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = "appearance.profiles.default.pane.title = \"{process}\"";
        std::fs::write(dir.join("config.toml"), config).unwrap();
        let (client, mux) = start("pane-title", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        assert!(cx.debug_bounds("pane-title").is_some());

        cx.simulate_keystrokes(key("cmd-d", "ctrl-shift-d"));
        wait_for(&workspace, cx, &[2], (0, 1));
        let title = cx.debug_bounds("pane-title").unwrap();
        assert_eq!(title.size.height, px(PANE_TITLE_HEIGHT));
        // The terminals get the rest of the height.
        let (height, scale) =
            cx.update(|window, _| (window.viewport_size().height, window.scale_factor()));
        let room = f32::from(height) - TOP - bars::STATUS_BAR_HEIGHT;
        let start = Instant::now();
        loop {
            let Response::State { panes, .. } = client.call(Request::GetState).unwrap() else {
                panic!("expected the state");
            };
            let fits = panes.iter().all(|pane| {
                let used = f32::from(pane.size.rows) * f32::from(pane.size.cell_px.1) / scale;
                room - 60. < used && used <= room
            });
            if panes.len() == 2 && fits {
                break;
            }
            assert!(start.elapsed() < PATIENCE, "{room} pixels, but {panes:?}");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn a_bar_of_the_app_can_replace_the_title_bar(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-titlebar-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (titlebar, is_shown) in [("hidden", false), ("integrated", true)] {
            let config = format!("[appearance.profiles.default]\nwindow.titlebar = \"{titlebar}\"");
            std::fs::write(dir.join("config.toml"), config).unwrap();
            let (client, mux) = start(&format!("titlebar-{titlebar}"), cx);
            cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
            let window = wait_for_windows(cx, 1)[0];
            let (workspace, mut cx) = enter(window, cx);
            let cx = &mut cx;
            wait_for(&workspace, cx, &[1], (0, 0));
            assert_eq!(cx.update(|_, cx| settings::problem(cx)), None);
            let bar = cx.debug_bounds("title-bar");
            assert_eq!(bar.is_some(), is_shown);
            if let Some(bar) = bar {
                assert_eq!(bar.origin, point(px(0.), px(0.)));
                let command_box = cx.debug_bounds("command-box").unwrap();
                cx.simulate_click(command_box.center(), Modifiers::none());
                cx.run_until_parked();
                assert!(workspace.read_with(cx, |this, _| this.palette.is_some()));
                cx.simulate_keystrokes("escape");
                assert!(workspace.read_with(cx, |this, _| this.palette.is_none()));
            }

            client.call(Request::Shutdown).unwrap();
            mux.join().unwrap();
            remove_window(&workspace, cx);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn the_padding_can_have_its_own_color(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-padding-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = "appearance.profiles.default.window = \
                      { padding = [10, 20], padding_color = \"#010203\" }";
        std::fs::write(dir.join("config.toml"), config).unwrap();
        let (client, mux) = start("padding", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        assert_eq!(cx.update(|_, cx| settings::problem(cx)), None);
        let viewport = cx.update(|window, _| window.viewport_size());
        let top = cx.debug_bounds("padding-top").unwrap();
        assert_eq!(top.origin, point(px(LEFT), px(TOP)));
        assert_eq!(
            top.size,
            gpui::size(viewport.width - px(LEFT + RIGHT), px(10.))
        );
        let left = cx.debug_bounds("padding-left").unwrap();
        assert_eq!(left.origin, point(px(LEFT), px(TOP + 10.)));
        let height = viewport.height - px(TOP + bars::STATUS_BAR_HEIGHT + 20.);
        assert_eq!(left.size, gpui::size(px(20.), height));

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn the_focused_pane_decides_on_the_window_border(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-border-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (focused, is_drawn) in [(false, false), (true, true)] {
            let config = format!(
                "[[appearance.rules]]\nwhen.focused = {focused}\nprofile.window.border.width = 2"
            );
            std::fs::write(dir.join("config.toml"), config).unwrap();
            let (client, mux) = start(&format!("border-{focused}"), cx);
            cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
            let window = wait_for_windows(cx, 1)[0];
            let (workspace, mut cx) = enter(window, cx);
            let cx = &mut cx;
            wait_for(&workspace, cx, &[1], (0, 0));
            cx.simulate_keystrokes(key("cmd-d", "ctrl-shift-d"));
            wait_for(&workspace, cx, &[2], (0, 1));
            assert_eq!(cx.update(|_, cx| settings::problem(cx)), None);
            let border = cx.debug_bounds("window-border");
            assert_eq!(border.is_some(), is_drawn);
            if let Some(border) = border {
                assert_eq!(border.size, cx.update(|window, _| window.viewport_size()));
            }

            client.call(Request::Shutdown).unwrap();
            mux.join().unwrap();
            remove_window(&workspace, cx);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn the_first_window_opens_where_the_settings_say(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-window-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config =
            "appearance.profiles.default.window = { size = [700, 500], position = [30, 40] }";
        std::fs::write(dir.join("config.toml"), config).unwrap();
        let (client, mux) = start("window", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (_, mut cx) = enter(window, cx);
        let bounds = cx.update(|window, _| window.bounds());
        assert_eq!(bounds.origin, point(px(30.), px(40.)));
        assert_eq!(bounds.size, gpui::size(px(700.), px(500.)));

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn pictures_are_drawn_behind_panes(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("nt-behind-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("picture.png");
        image::RgbaImage::new(4, 4).save(&path).unwrap();
        let config = format!(
            "appearance.profiles.default.background.image = '{}'",
            path.display()
        );
        std::fs::write(dir.join("config.toml"), config).unwrap();
        let (client, mux) = start("behind", cx);
        cx.update(|cx| settings::init(dir.clone(), |_| {}, cx));
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));
        assert_eq!(cx.update(|_, cx| settings::problem(cx)), None);
        let start = Instant::now();
        while !cx.update(|window, cx| picture::is_drawn(window, cx)) {
            assert!(start.elapsed() < PATIENCE, "the picture was not drawn");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[gpui::test]
    fn keys_and_clicks_drive_tabs_and_splits(cx: &mut TestAppContext) {
        let (client, mux) = start("tabs", cx);
        let window = wait_for_windows(cx, 1)[0];
        let (workspace, mut cx) = enter(window, cx);
        let cx = &mut cx;
        wait_for(&workspace, cx, &[1], (0, 0));

        cx.simulate_keystrokes(key("cmd-d", "ctrl-shift-d"));
        wait_for(&workspace, cx, &[2], (0, 1));

        let size = cx.update(|window, _| window.viewport_size());
        let at = |share: f32| {
            let x = px(LEFT) + (size.width - px(LEFT + RIGHT)) * share;
            point(x, size.height * 0.5)
        };
        cx.simulate_mouse_down(at(0.5), MouseButton::Left, Modifiers::none());
        for share in [0.4, 0.25] {
            cx.simulate_mouse_move(at(share), MouseButton::Left, Modifiers::none());
        }
        cx.simulate_mouse_up(at(0.25), MouseButton::Left, Modifiers::none());
        let start = Instant::now();
        loop {
            cx.run_until_parked();
            let ratios =
                workspace.read_with(cx, |this, _| this.tabs.active().unwrap().layout.ratios());
            if (ratios[0] - 0.25).abs() < 0.01 {
                break;
            }
            assert!(start.elapsed() < PATIENCE, "the divider is at {ratios:?}");
            thread::sleep(Duration::from_millis(10));
        }
        cx.simulate_keystrokes(key("cmd-shift-d", "ctrl-shift-e"));
        wait_for(&workspace, cx, &[3], (0, 2));
        cx.simulate_keystrokes(key("cmd-alt-up", "ctrl-alt-up"));
        wait_for(&workspace, cx, &[3], (0, 1));
        cx.simulate_click(point(px(LEFT + 30.), px(200.)), Modifiers::none());
        wait_for(&workspace, cx, &[3], (0, 0));

        cx.simulate_keystrokes(key("cmd-t", "ctrl-shift-t"));
        wait_for(&workspace, cx, &[3, 1], (1, 0));
        cx.simulate_keystrokes(key("cmd-1", "alt-1"));
        wait_for(&workspace, cx, &[3, 1], (0, 0));
        cx.simulate_keystrokes(key("cmd-{", "ctrl-shift-tab"));
        wait_for(&workspace, cx, &[3, 1], (1, 0));

        // A running program is only closed once the user agrees.
        let id = workspace.read_with(cx, |this, _| this.id);
        let mut running = spawn_shell(SpawnTarget::NewTab { window: Some(id) }, None);
        if let Request::SpawnPane { cmd, .. } = &mut running {
            *cmd = Some(vec!["/bin/cat".into()]);
        }
        client.call(running).unwrap();
        wait_for(&workspace, cx, &[3, 1, 1], (1, 0));
        cx.simulate_keystrokes(key("cmd-3", "alt-3"));
        wait_for(&workspace, cx, &[3, 1, 1], (2, 0));
        cx.simulate_keystrokes(key("cmd-w", "ctrl-shift-w"));
        let start = Instant::now();
        while !cx.has_pending_prompt() {
            assert!(start.elapsed() < PATIENCE, "closing did not ask");
            cx.run_until_parked();
            thread::sleep(Duration::from_millis(10));
        }
        cx.simulate_prompt_answer("Cancel");
        wait_for(&workspace, cx, &[3, 1, 1], (2, 0));
        cx.simulate_keystrokes(key("cmd-w", "ctrl-shift-w"));
        wait_for(&workspace, cx, &[3, 1], (1, 0));

        cx.simulate_keystrokes(key("cmd-w", "ctrl-shift-w"));
        wait_for(&workspace, cx, &[3], (0, 0));
        for left in [2, 1] {
            cx.simulate_keystrokes(key("cmd-w", "ctrl-shift-w"));
            wait_for(&workspace, cx, &[left], (0, 0));
        }
        // Closing the last pane leaves an empty window.
        cx.simulate_keystrokes(key("cmd-w", "ctrl-shift-w"));
        let start = Instant::now();
        loop {
            cx.run_until_parked();
            confirm_closing(cx);
            if workspace.read_with(cx, |this, _| this.tabs.list().is_empty()) {
                break;
            }
            assert!(start.elapsed() < PATIENCE, "the last tab did not close");
            thread::sleep(Duration::from_millis(10));
        }

        // The window stays, and its shortcuts still work.
        wait_for_windows(cx, 1);
        assert!(cx.debug_bounds("no-tabs").is_some());
        cx.simulate_keystrokes(key("cmd-t", "ctrl-shift-t"));
        wait_for(&workspace, cx, &[1], (0, 0));
        assert!(cx.debug_bounds("no-tabs").is_none());

        // Closing the window itself still ends it with its tabs.
        assert!(!cx.simulate_close());
        let start = Instant::now();
        while !cx.windows().is_empty() {
            cx.run_until_parked();
            if !cx.windows().is_empty() {
                confirm_closing(cx);
            }
            assert!(start.elapsed() < PATIENCE, "the window did not close");
            thread::sleep(Duration::from_millis(10));
        }

        client.call(Request::Shutdown).unwrap();
        mux.join().unwrap();
    }
}
