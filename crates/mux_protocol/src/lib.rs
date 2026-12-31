//! Messages exchanged between the mux process and its clients.
//!
//! postcard encodes by field order, so any change to these types needs a `PROTOCOL` bump.

mod acp;
mod layout;

pub use acp::{
    AcpRequest, AgentSession, Chat, ChatChange, ChatCost, ChatEntry, ChatId, ChatState, ChatUsage,
    PlanState, PlanStep, Risk, Suggestion, ToolState, ToolUse,
};
pub use layout::{
    QUICK_WINDOW, SplitDir, SplitTree, Tab, TabId, WindowId, WindowMode, WindowState,
};
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Read, Write},
    path::PathBuf,
};

pub const PROTOCOL: u16 = 71;
pub const MIN_PROTOCOL: u16 = 71;
/// Starts the host name of a pane that was opened for a Teleport node.
pub const TELEPORT_HOST: &str = "tsh:";
/// Starts the host name of a pane that only forwards a port.
pub const FORWARD_HOST: &str = "forward:";
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

pub type PaneId = u64;
pub type FrameVersion = u64;
/// A connection for files.
pub type RemoteId = u64;
pub type TransferId = u64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Envelope {
    Request {
        id: u64,
        body: Request,
    },
    Response {
        id: u64,
        body: Result<Response, MuxError>,
    },
    Event {
        seq: u64,
        body: Event,
    },
}

/// The colors in use, as red, green and blue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ThemeColors {
    /// All 256 of the xterm palette.
    pub indexed: Vec<[u8; 3]>,
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub cursor: [u8; 3],
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Request {
    Hello {
        protocol: u16,
        app_version: String,
        role: ClientRole,
    },
    GetState,
    /// Replaces what this connection hears about, which is nothing at first. Earlier events are not
    /// repeated, so ask for the state afterwards.
    Subscribe {
        panes: PaneFilter,
        events: Vec<EventKind>,
    },
    /// Replaces the user's settings for all panes, whoever opens them.
    Configure {
        /// The full path of the shell for new panes, or `None` for the login shell.
        shell: Option<String>,
        /// Lines kept above the screen. Open panes drop what is over it.
        scrollback: u32,
        /// Whether new shells report their directory and prompts.
        shell_integration: bool,
        /// What programs write and read, such as `UTF-8`, in panes without their own.
        encoding: String,
        mcp: McpSettings,
        recording: RecordingSettings,
        /// Whether open sessions go on without any GUI, until `Shutdown`.
        keep_alive: bool,
        /// Whether what the panes show is saved with them while `keep_alive` is on.
        restore_scrollback: bool,
        /// How many files are copied at the same time over one connection.
        parallel_transfers: u32,
    },
    /// Replaces what a pane tells programs that ask for a color which none of them has set. Without
    /// a pane, it is for all, also for later ones.
    SetColors {
        pane: Option<PaneId>,
        colors: ThemeColors,
    },
    /// Changes what the program in a pane writes and reads. `None` goes back to the user's setting.
    SetEncoding {
        pane: PaneId,
        encoding: Option<String>,
    },
    /// Without `cmd`, runs the user's shell.
    SpawnPane {
        target: SpawnTarget,
        cmd: Option<Vec<String>>,
        /// The home directory if this and `cwd_from` lead nowhere.
        cwd: Option<PathBuf>,
        /// Without `cwd`, starts in the directory this pane's shell reported last.
        cwd_from: Option<PaneId>,
        /// The name of the host that `cmd` connects to, for clients to tell the pane apart.
        host: Option<String>,
        env: Vec<(String, String)>,
        size: GridSize,
    },
    /// Closes all of the panes or, without `force`, none of them while one is busy: running
    /// anything but a waiting shell. Panes that are already gone are skipped.
    ClosePanes {
        panes: Vec<PaneId>,
        force: bool,
    },
    /// Moves a pane with its program, within its tab or to another one.
    MovePane {
        pane: PaneId,
        target: SpawnTarget,
    },
    /// Rearranges a tab. The layout must hold the panes the tab has now.
    SetLayout {
        tab: TabId,
        layout: SplitTree,
    },
    /// An empty name goes back to the title of the program.
    RenameTab {
        tab: TabId,
        name: String,
    },
    Resize {
        pane: PaneId,
        size: GridSize,
    },
    Input {
        pane: PaneId,
        data: Vec<u8>,
    },
    GetFrame {
        pane: PaneId,
        since: FrameVersion,
    },
    Scroll {
        pane: PaneId,
        to: ScrollTo,
    },
    GetText {
        pane: PaneId,
        range: TextRange,
    },
    /// What the shell command at the top of the screen printed or, when not scrolled up, the last
    /// one that printed anything. Empty if the shell does not mark its prompts.
    GetCommandOutput {
        pane: PaneId,
    },
    /// The shell command at the top of the screen or, when not scrolled up, the last one. Empty
    /// while a command runs, or if the shell does not tell. Programs can fake it, so never run it
    /// unseen.
    GetCommand {
        pane: PaneId,
    },
    /// Types text from one pane into the agent in another, without submitting it. Secrets are
    /// masked. Fails if no agent is ready for text there.
    SendToAgent {
        from: PaneId,
        what: Excerpt,
        to: PaneId,
    },
    /// Answered with the text that `SendToAgent` would type.
    GetTextForAgent {
        from: PaneId,
        what: Excerpt,
    },
    /// Types the user's answer into the agent in a pane and submits it. Fails if no agent is ready
    /// for text there.
    ReplyToAgent {
        pane: PaneId,
        text: String,
    },
    /// Finds up to 1000 matches in the scrollback and on the screen, nearest first: those that
    /// start at `from` or later, or going backward those that start before it. Other requests are
    /// answered in the meantime.
    Search {
        pane: PaneId,
        pattern: String,
        regex: bool,
        /// Whether upper and lower case differ.
        case: bool,
        from: Option<TextPoint>,
        dir: SearchDir,
    },
    /// Finds the web or mail link at a cell.
    GetLink {
        pane: PaneId,
        at: TextPoint,
    },
    /// Fetches a picture that a row shows.
    GetImage {
        pane: PaneId,
        key: u32,
        /// How many of its steps the client has. Only the others are sent.
        since: u32,
    },
    /// Asks the GUI to show or hide the quick terminal. Fails if none is attached.
    ToggleQuick,
    /// Keeps how the windows look for the next GUI, replacing what was kept before.
    SaveWindows {
        windows: Vec<WindowState>,
    },
    /// Announces that another GUI takes over from this one. If none does soon after this one is
    /// gone, the mux runs the program and arguments in `fallback`.
    ExpectGui {
        fallback: Vec<String>,
    },
    /// Asks the mux to close this connection. There is no response.
    Detach,
    /// Fails with `MuxError::Busy` if `Shutdown` would end more than waiting shells.
    CheckShutdown,
    /// Ends every session, unless another GUI is still attached. A client that just disconnects
    /// leaves the mux running for a grace period.
    Shutdown,
    /// Has the mux go on as another version of null-term, with all sessions. That ends every
    /// connection, so there is a response only if it fails and the mux stays as it is. Always fails
    /// on Windows.
    Handoff {
        program: PathBuf,
    },
    /// The only request that `ClientRole::McpBridge` may make. Once answered with `Response::Ok`,
    /// the connection carries lines of MCP messages in both directions instead of envelopes.
    OpenMcp {
        /// What the pane that the bridge runs in was given, or the answer to `PairMcp`.
        token: String,
    },
    /// Lets an agent outside of null-term use MCP, once the user agrees. Answered with its token as
    /// `Response::Text`. The token from before then no longer works.
    PairMcp {
        name: String,
        /// The file that will name null-term as a server, for the user to read.
        config: PathBuf,
    },
    /// Ends what `PairMcp` allowed, also for agents that are connected.
    UnpairMcp {
        name: String,
    },
    /// Answered with `Response::Pairs`.
    GetPairs,
    /// Answers `Event::PermissionRequested`. Only a GUI may, and only the first answer counts:
    /// later ones fail.
    DecidePermission {
        id: u64,
        decision: Decision,
        source: DecisionSource,
    },
    /// Only a GUI may. Other requests are answered in the meantime.
    Files(FilesRequest),
    Recording(RecordingRequest),
    /// Only a GUI may.
    Acp(AcpRequest),
}

/// About keeping what panes show in files. `Event::RecordingChanged` tells about the effect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum RecordingRequest {
    /// Does nothing if the pane is recorded already.
    Start { pane: PaneId },
    /// Does nothing if the pane is not recorded.
    Stop { pane: PaneId },
}

/// Text that does not show up in logs.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret")
    }
}

/// About the files of other computers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum FilesRequest {
    /// Answered with `Response::Remote`. The connection ends with that of the client, or once its
    /// last transfer is over if that is later.
    Connect {
        /// Speaks SFTP on its standard input and output.
        cmd: Vec<String>,
        env: Vec<(String, String)>,
    },
    /// Like `Connect`, but over FTP.
    ConnectFtp {
        host: String,
        port: u16,
        user: String,
        password: Secret,
        /// Without it, everybody on the way can read the password and the files.
        tls: bool,
    },
    /// Like `Connect`, but for hosts without SFTP. Only `Copy` works with it.
    ConnectScp {
        /// Runs the command that is added at its end on the host.
        cmd: Vec<String>,
        env: Vec<(String, String)>,
    },
    /// Answered with `Response::Listing`. Relative paths start at the home directory.
    List {
        remote: RemoteId,
        path: String,
    },
    CreateDir {
        remote: RemoteId,
        path: String,
    },
    /// Fails if there is something at `to`.
    Rename {
        remote: RemoteId,
        from: String,
        to: String,
    },
    /// Removes a file, a link or an empty directory.
    Remove {
        remote: RemoteId,
        path: String,
    },
    /// Answered with `Response::Transfer` at once. `Event::TransferChanged` tells how it goes.
    Copy {
        remote: RemoteId,
        direction: Direction,
        /// The file on this computer.
        local: PathBuf,
        /// The full path of the file on the host.
        path: String,
        /// Without it, a file that is already there stays, and the transfer ends as `Exists`.
        replace: bool,
    },
    /// Does nothing if the transfer is over.
    Cancel {
        transfer: TransferId,
    },
    /// Keeps what is already copied. Does nothing if the transfer is over.
    Pause {
        transfer: TransferId,
    },
    /// Does nothing unless the transfer is paused.
    Resume {
        transfer: TransferId,
    },
    /// Changes the permissions, of a link those of what it leads to.
    SetMode {
        remote: RemoteId,
        path: String,
        /// Up to `0o7777`.
        mode: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Response {
    Hello {
        protocol: u16,
        min_protocol: u16,
        app_version: String,
    },
    Ok,
    State {
        tabs: Vec<Tab>,
        panes: Vec<PaneInfo>,
        /// What `SaveWindows` kept. Some of the windows may be gone.
        windows: Vec<WindowState>,
        /// Those that still wait for the user, oldest first.
        permissions: Vec<PermissionRequest>,
        /// Those that are not over, oldest first.
        transfers: Vec<Transfer>,
        /// Oldest first.
        chats: Vec<Chat>,
    },
    Chat(ChatId),
    Pane(PaneId),
    Frame(Frame),
    Text(String),
    Matches(Vec<TextRange>),
    Link(Option<Link>),
    /// `None` if the program has deleted it.
    Image(Option<Picture>),
    Remote(RemoteId),
    Listing(Listing),
    Transfer(TransferId),
    Pairs(Vec<PairedClient>),
    /// Best first. Empty if the agent knows none.
    Suggestions(Vec<Suggestion>),
    /// As the agent orders them. Empty if it cannot go on with any.
    Sessions(Vec<AgentSession>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Event {
    /// Sent once, then held back until the client asks for the next frame.
    PaneDirty {
        pane: PaneId,
    },
    TitleChanged {
        pane: PaneId,
        title: String,
    },
    /// Another program has the terminal now.
    ProcessChanged {
        pane: PaneId,
        name: String,
    },
    /// The shell is in another directory now.
    CwdChanged {
        pane: PaneId,
        cwd: PathBuf,
    },
    /// Sent before the layout that has the new pane, if it was opened for a host.
    HostChanged {
        pane: PaneId,
        host: String,
    },
    /// The arguments of the `ssh` that has the terminal now, then those of each `ssh` that seems
    /// to run on the host before it. Empty once `ssh` has the terminal no more.
    SshChanged {
        pane: PaneId,
        ssh: Vec<Vec<String>>,
    },
    /// `None` is the one from the user's settings.
    EncodingChanged {
        pane: PaneId,
        encoding: Option<String>,
    },
    /// `None` once the pane is not recorded any more.
    RecordingChanged {
        pane: PaneId,
        file: Option<PathBuf>,
    },
    /// `None` once nothing is known about an agent in the pane any more.
    AgentChanged {
        pane: PaneId,
        agent: Option<AgentStatus>,
    },
    Bell {
        pane: PaneId,
    },
    ClipboardStore {
        pane: PaneId,
        text: String,
    },
    /// A program asks for the user's attention.
    Notify {
        pane: PaneId,
        /// Empty if the program gives none.
        title: String,
        body: String,
    },
    /// A program on a host asks to copy a file. Nothing may happen before the user agrees, as any
    /// output can ask this.
    CopyAsked {
        pane: PaneId,
        direction: Direction,
        /// On the host: the file to download, or the directory for uploads.
        path: String,
    },
    /// A shell command ended.
    CommandFinished {
        pane: PaneId,
        /// Empty if the shell does not tell.
        command: String,
        exit_code: Option<i64>,
        duration_ms: u64,
    },
    /// The `ssh` that a pane was opened for could not connect, or lost its connection. The pane
    /// stays to show why.
    Disconnected {
        pane: PaneId,
        host: String,
    },
    Exited {
        pane: PaneId,
        code: u32,
    },
    /// Every tab in order, sent whenever a pane opens or closes or a tab is rearranged.
    LayoutChanged {
        tabs: Vec<Tab>,
    },
    /// A client asked to show or hide the quick terminal.
    QuickToggled,
    /// Another client connected as a GUI.
    GuiAttached,
    /// An agent waits for the user's agreement.
    PermissionRequested(PermissionRequest),
    /// The request was answered, timed out or was given up. Whatever shows it has to close.
    PermissionResolved {
        id: u64,
        pane: Option<PaneId>,
    },
    /// Sent a few times per second at most, and once when the transfer is over.
    TransferChanged(Transfer),
    ChatChanged {
        chat: ChatId,
        change: ChatChange,
    },
}

impl Event {
    pub fn kind(&self) -> EventKind {
        match self {
            Self::PaneDirty { .. } => EventKind::PaneDirty,
            Self::TitleChanged { .. } => EventKind::TitleChanged,
            Self::ProcessChanged { .. } => EventKind::ProcessChanged,
            Self::CwdChanged { .. } => EventKind::CwdChanged,
            Self::HostChanged { .. } => EventKind::HostChanged,
            Self::SshChanged { .. } => EventKind::SshChanged,
            Self::EncodingChanged { .. } => EventKind::EncodingChanged,
            Self::RecordingChanged { .. } => EventKind::RecordingChanged,
            Self::AgentChanged { .. } => EventKind::AgentChanged,
            Self::Bell { .. } => EventKind::Bell,
            Self::ClipboardStore { .. } => EventKind::ClipboardStore,
            Self::Notify { .. } => EventKind::Notify,
            Self::CopyAsked { .. } => EventKind::CopyAsked,
            Self::CommandFinished { .. } => EventKind::CommandFinished,
            Self::Disconnected { .. } => EventKind::Disconnected,
            Self::Exited { .. } => EventKind::Exited,
            Self::LayoutChanged { .. } => EventKind::LayoutChanged,
            Self::QuickToggled => EventKind::QuickToggled,
            Self::GuiAttached => EventKind::GuiAttached,
            Self::PermissionRequested(_) => EventKind::PermissionRequested,
            Self::PermissionResolved { .. } => EventKind::PermissionResolved,
            Self::TransferChanged(_) => EventKind::TransferChanged,
            Self::ChatChanged { .. } => EventKind::ChatChanged,
        }
    }

    /// The pane the event is about, if it is about a single one.
    pub fn pane(&self) -> Option<PaneId> {
        match self {
            Self::PaneDirty { pane }
            | Self::TitleChanged { pane, .. }
            | Self::ProcessChanged { pane, .. }
            | Self::CwdChanged { pane, .. }
            | Self::HostChanged { pane, .. }
            | Self::SshChanged { pane, .. }
            | Self::EncodingChanged { pane, .. }
            | Self::RecordingChanged { pane, .. }
            | Self::AgentChanged { pane, .. }
            | Self::Bell { pane }
            | Self::ClipboardStore { pane, .. }
            | Self::Notify { pane, .. }
            | Self::CopyAsked { pane, .. }
            | Self::CommandFinished { pane, .. }
            | Self::Disconnected { pane, .. }
            | Self::Exited { pane, .. } => Some(*pane),
            Self::PermissionRequested(request) => request.pane,
            Self::PermissionResolved { pane, .. } => *pane,
            Self::LayoutChanged { .. }
            | Self::QuickToggled
            | Self::GuiAttached
            | Self::TransferChanged(_)
            | Self::ChatChanged { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum EventKind {
    PaneDirty,
    TitleChanged,
    ProcessChanged,
    CwdChanged,
    HostChanged,
    SshChanged,
    EncodingChanged,
    RecordingChanged,
    AgentChanged,
    Bell,
    ClipboardStore,
    Notify,
    CopyAsked,
    CommandFinished,
    Disconnected,
    Exited,
    LayoutChanged,
    QuickToggled,
    GuiAttached,
    PermissionRequested,
    PermissionResolved,
    TransferChanged,
    ChatChanged,
}

impl EventKind {
    pub const ALL: [Self; 23] = [
        Self::PaneDirty,
        Self::TitleChanged,
        Self::ProcessChanged,
        Self::CwdChanged,
        Self::HostChanged,
        Self::SshChanged,
        Self::EncodingChanged,
        Self::RecordingChanged,
        Self::AgentChanged,
        Self::Bell,
        Self::ClipboardStore,
        Self::Notify,
        Self::CopyAsked,
        Self::CommandFinished,
        Self::Disconnected,
        Self::Exited,
        Self::LayoutChanged,
        Self::QuickToggled,
        Self::GuiAttached,
        Self::PermissionRequested,
        Self::PermissionResolved,
        Self::TransferChanged,
        Self::ChatChanged,
    ];
}

/// Events that are not about a single pane pass any filter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum PaneFilter {
    All,
    Only(Vec<PaneId>),
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum SpawnTarget {
    /// Opens a new window when `window` is `None`, and the one of the quick terminal when it is
    /// `QUICK_WINDOW` and not open yet.
    NewTab { window: Option<WindowId> },
    /// Takes space from `pane`, which keeps `ratio` of it.
    Split {
        pane: PaneId,
        dir: SplitDir,
        ratio: f32,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum MuxError {
    ProtocolMismatch {
        mux: u16,
        min: u16,
    },
    NotFound {
        pane: PaneId,
    },
    Busy {
        reason: String,
    },
    InvalidArgument {
        field: String,
        reason: String,
    },
    Io {
        message: String,
    },
    Denied {
        reason: String,
    },
    /// The user did not answer a permission request in time.
    Timeout,
}

impl std::fmt::Display for MuxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProtocolMismatch { mux, min } => {
                write!(f, "mux speaks protocol {min} to {mux}")
            }
            Self::NotFound { pane } => write!(f, "pane {pane} not found"),
            Self::Busy { reason } => write!(f, "busy: {reason}"),
            Self::InvalidArgument { field, reason } => write!(f, "invalid {field}: {reason}"),
            Self::Io { message } => f.write_str(message),
            Self::Denied { reason } => write!(f, "denied: {reason}"),
            Self::Timeout => f.write_str("approval timed out, the user did not respond"),
        }
    }
}

impl std::error::Error for MuxError {}

/// Which panes are recorded unasked, and how long recordings stay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RecordingSettings {
    /// Whether a recording starts once a coding agent runs in a pane.
    pub agents: bool,
    /// The names of the hosts whose panes are recorded from the start.
    pub hosts: Vec<String>,
    /// Patterns of full paths. A recording starts once a pane enters one, or a folder below it.
    pub folders: Vec<String>,
    pub keep_days: u32,
    /// For all recordings together. A single one ends when it gets this large.
    pub max_megabytes: u32,
}

impl Default for RecordingSettings {
    fn default() -> Self {
        Self {
            agents: false,
            hosts: Vec::new(),
            folders: Vec::new(),
            keep_days: 30,
            max_megabytes: 1024,
        }
    }
}

/// What agents may do through MCP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct McpSettings {
    pub enabled: bool,
    pub policies: McpPolicies,
    pub approval_timeout_s: u32,
}

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            policies: McpPolicies::all(Policy::Ask),
            approval_timeout_s: 600,
        }
    }
}

/// For each kind of thing that agents may not always do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct McpPolicies {
    /// Reading the screens of panes other than their own.
    pub read: Policy,
    /// Reading the commands of these and what they printed.
    pub history: Policy,
    pub input: Policy,
    /// Running commands in new tabs.
    pub run: Policy,
    pub run_in_panes: Policy,
    pub open: Policy,
    pub close: Policy,
    pub worktrees: Policy,
    /// Also applies to what happens in panes on other computers.
    pub remote: Policy,
    /// Also applies to commands that can do harm. These ask even if it allows them.
    pub harmful: Policy,
}

impl McpPolicies {
    pub fn all(policy: Policy) -> Self {
        Self {
            read: policy,
            history: policy,
            input: policy,
            run: policy,
            run_in_panes: policy,
            open: policy,
            close: policy,
            worktrees: policy,
            remote: policy,
            harmful: policy,
        }
    }
}

/// Stricter ones are greater.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Policy {
    Allow,
    Ask,
    Deny,
}

/// Who uses MCP, as its token proves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Subject {
    /// Whatever runs in the pane.
    Pane(PaneId),
    /// An agent outside of null-term, by the name that it was paired with.
    Client(String),
    /// The agent of a conversation, which uses ACP instead.
    Chat(ChatId),
}

/// An agent outside of null-term that the user agreed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct PairedClient {
    pub name: String,
    /// When it last connected, in seconds since 1970.
    pub used: Option<i64>,
}

/// What an agent wants to do. An agreement covers this and nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct PermissionRequest {
    pub id: u64,
    /// The pane it is about, if there is one.
    pub pane: Option<PaneId>,
    pub from: Subject,
    pub tool: String,
    /// The arguments, for the user to read.
    pub detail: String,
    /// Whether `Decision::AllowSession` is possible.
    pub can_remember: bool,
    /// Until it counts as denied, from when this was sent.
    pub remaining_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Decision {
    Deny,
    AllowOnce,
    /// Also allows the same tool on the same pane for as long as the agent stays connected.
    AllowSession,
}

/// Where the user decided, for the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum DecisionSource {
    App,
    Notification,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Listing {
    /// The full path of the directory.
    pub path: String,
    /// Directories first.
    pub files: Vec<RemoteFile>,
    /// How many files are left out.
    pub more: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct RemoteFile {
    pub name: String,
    /// Of what a link leads to.
    pub is_dir: bool,
    pub is_link: bool,
    pub size: u64,
    /// In seconds since 1970.
    pub modified: Option<u32>,
    /// The permissions, like `0o644`, if the host tells them.
    pub mode: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Direction {
    Download,
    Upload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Transfer {
    pub id: TransferId,
    pub remote: RemoteId,
    pub direction: Direction,
    pub local: PathBuf,
    pub path: String,
    pub done_bytes: u64,
    /// 0 until known.
    pub total_bytes: u64,
    /// When the host says an uploaded file changed, in seconds since 1970. Set once it is done.
    pub modified: Option<u32>,
    pub state: TransferState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum TransferState {
    /// Until enough others are over.
    Waiting,
    Running,
    Done,
    /// There is a file with that name, which was not to be replaced.
    Exists {
        /// Whether the file to copy is known to have changed after the one that is there.
        is_newer: bool,
    },
    Cancelled,
    Failed {
        reason: String,
    },
    /// Until it is resumed or cancelled.
    Paused,
}

impl TransferState {
    pub fn is_over(&self) -> bool {
        !matches!(self, Self::Waiting | Self::Running | Self::Paused)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum ClientRole {
    Gui,
    McpBridge,
    Cli,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct PaneInfo {
    pub id: PaneId,
    pub title: String,
    /// The program that has the terminal. Empty until known, and always on Windows.
    pub process: String,
    /// As last reported by the shell.
    pub cwd: Option<PathBuf>,
    /// What `Request::SpawnPane` named.
    pub host: Option<String>,
    /// See `Event::SshChanged`. Always empty on Windows.
    pub ssh: Vec<Vec<String>>,
    /// What `Request::SetEncoding` chose.
    pub encoding: Option<String>,
    /// The file that keeps what the pane shows, while it is recorded.
    pub recording: Option<PathBuf>,
    pub agent: Option<AgentStatus>,
    pub size: GridSize,
}

/// What a coding agent, or another program that reports it, is doing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct AgentStatus {
    pub state: AgentState,
    /// Identifies the program, such as `claude-code`, if it tells.
    pub app: Option<String>,
    /// One line for people. Empty if the program gives none.
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum AgentState {
    /// At its prompt, with nothing new to see.
    Idle,
    Running,
    /// Cannot go on without an answer.
    WaitingInput,
    /// Cannot go on without a permission.
    WaitingApproval,
    Done,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct GridSize {
    pub cols: u16,
    pub rows: u16,
    /// Cell width and height in device pixels.
    pub cell_px: (u16, u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum ScrollTo {
    Bottom,
    /// Positive values move towards older output.
    Delta(i32),
    /// Shows a line, counted like those of a `TextPoint`. Nothing moves if it is on screen.
    Line(u32),
    /// Puts the nearest shell prompt before or after the top line there. After the last one comes
    /// the bottom.
    Prompt(SearchDir),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum SearchDir {
    Forward,
    Backward,
}

/// A cell, with lines counted from the oldest one in the scrollback. Output leaves it in place
/// until the scrollback is full and drops its oldest lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct TextPoint {
    pub line: u32,
    pub col: u16,
}

/// Both ends are included, and `start` comes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct TextRange {
    pub start: TextPoint,
    pub end: TextPoint,
    /// Takes the same columns from every line instead of whole lines in between.
    pub block: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Link {
    pub uri: String,
    /// The cells that show it.
    pub range: TextRange,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Frame {
    pub version: FrameVersion,
    pub cols: u16,
    pub rows: u16,
    /// Rows changed since the requested version, keyed by viewport index.
    pub changed: Vec<(u16, Row)>,
    /// `None` when scrolled out of view.
    pub cursor: Option<Cursor>,
    pub modes: Modes,
    pub scroll: ScrollInfo,
}

/// Runs in column order. Trailing blank cells are left out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Row {
    pub runs: Vec<Run>,
    /// Set on the prompts of shell commands that ended.
    pub command: Option<CommandEnd>,
    pub images: Vec<ImageSlice>,
    /// Set if the terminal wrapped the line here, so that it goes on in the next row. Tells how many
    /// columns belong to it, as a double-width character that does not fit leaves a blank.
    pub wraps_at: Option<u16>,
}

/// The part of a picture that one row shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ImageSlice {
    pub col: u16,
    /// Never stands for another picture in the same pane.
    pub key: u32,
    /// Another one means that the picture has changed.
    pub version: u32,
    /// Which row of the picture this is.
    pub row: u16,
    /// The cells that the whole picture has to fit into.
    pub cols: u16,
    pub rows: u16,
    /// What to show of the picture: left, top, width and height in its pixels.
    pub area: [u32; 4],
    /// Higher ones cover lower ones. Those below 0 are behind the text.
    pub layer: i32,
}

/// Frames count from 0. The first one is the picture itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Picture {
    pub version: u32,
    pub width: u32,
    pub height: u32,
    /// What makes the frames, in this order. Steps are only ever added.
    pub steps: Vec<PictureStep>,
    pub playback: Playback,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum PictureStep {
    /// Draws on a frame, which is new if it is the one after the last.
    Draw {
        frame: u32,
        /// What a new frame starts as.
        background: Background,
        at: (u32, u32),
        image: Image,
        /// Whether what is below shows through.
        blends: bool,
    },
    /// Draws a part of a frame on another place or frame.
    Copy {
        from: u32,
        from_at: (u32, u32),
        to: u32,
        to_at: (u32, u32),
        size: (u32, u32),
        blends: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Background {
    /// Red, green, blue and alpha.
    Color([u8; 4]),
    Frame(u32),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Playback {
    /// How long each frame shows, in milliseconds. Those with 0 are skipped.
    pub gaps: Vec<u32>,
    pub play: Play,
    /// How often to play it. 0 is without an end.
    pub times: u32,
    /// The frame that the program chose last.
    pub current: u32,
    /// How often it chose one.
    pub jumps: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Play {
    #[default]
    Stopped,
    /// Waits for more frames at the end.
    Loading,
    Looping,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Image {
    pub format: ImageFormat,
    /// Whether `data` is compressed with zlib. Nobody has checked its size then.
    pub is_compressed: bool,
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum ImageFormat {
    Png,
    Rgb,
    Rgba,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct CommandEnd {
    /// `None` if the shell does not tell.
    pub exit_code: Option<i64>,
    pub duration_ms: u64,
    /// Whether this is the first row of the prompt.
    pub first_row: bool,
    /// Tells the command from the others in its pane.
    pub number: u64,
}

/// What an agent gets from a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Excerpt {
    /// The last command that ended, with its output.
    LastCommand,
    /// The command with this number, with its output.
    Command(u64),
    Range(TextRange),
}

impl CommandEnd {
    pub fn failed(&self) -> bool {
        self.exit_code.is_some_and(|code| code != 0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Run {
    pub col: u16,
    /// Grid columns covered, so a double-width character counts as two.
    pub cols: u16,
    pub text: String,
    pub kind: RunKind,
    pub style: Style,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum RunKind {
    /// One `char` per column.
    Narrow,
    /// One `char` per two columns.
    Wide,
    /// A single cell holding a base character plus combining characters.
    Cluster,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Style {
    pub fg: Color,
    pub bg: Color,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    pub inverse: bool,
    pub hidden: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            fg: Color::Foreground,
            bg: Color::Background,
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            strikeout: false,
            inverse: false,
            hidden: false,
        }
    }
}

/// Theme colors stay symbolic. The client resolves them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum Color {
    Foreground,
    Background,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Cursor {
    pub row: u16,
    pub col: u16,
    pub shape: CursorShape,
    /// `None` if the program did not choose, so the user's setting applies.
    pub blink: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub enum CursorShape {
    /// The program did not choose one, so the user's setting applies.
    Default,
    Block,
    Underline,
    Beam,
    /// Not drawn, but input methods still compose at its position.
    Hidden,
}

/// Terminal modes the client needs to encode input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Modes {
    pub app_cursor: bool,
    pub bracketed_paste: bool,
    pub alt_screen: bool,
    pub alternate_scroll: bool,
    pub mouse_click: bool,
    pub mouse_drag: bool,
    pub mouse_motion: bool,
    pub mouse_sgr: bool,
    /// Whether a shell that marks its prompts waits at an empty line.
    pub free_prompt: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ScrollInfo {
    /// Lines scrolled up from the bottom.
    pub offset: u32,
    pub history: u32,
}

pub fn write_message(writer: &mut impl Write, message: &Envelope) -> io::Result<()> {
    let body = postcard::to_stdvec(message).map_err(io::Error::other)?;
    if body.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "message exceeds the frame limit",
        ));
    }
    let mut bytes = Vec::with_capacity(4 + body.len());
    bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
    bytes.extend_from_slice(&body);
    writer.write_all(&bytes)?;
    writer.flush()
}

pub fn read_message(reader: &mut impl Read) -> io::Result<Envelope> {
    let mut len = [0; 4];
    reader.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message exceeds the frame limit",
        ));
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body)?;
    postcard::from_bytes(&body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip_back_to_back() {
        let messages = [
            Envelope::Request {
                id: 7,
                body: Request::Input {
                    pane: 1,
                    data: "한글\r".into(),
                },
            },
            Envelope::Response {
                id: 7,
                body: Err(MuxError::NotFound { pane: 1 }),
            },
        ];
        let mut bytes = Vec::new();
        for message in &messages {
            write_message(&mut bytes, message).unwrap();
        }
        let mut reader = bytes.as_slice();
        for message in &messages {
            assert_eq!(&read_message(&mut reader).unwrap(), message);
        }
        assert_eq!(
            read_message(&mut reader).unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }

    /// Every version must read these two, or a client and a mux of different versions could not
    /// find a common one. Do not update the bytes along with `PROTOCOL`.
    #[test]
    fn version_negotiation_never_changes_its_encoding() {
        let hello = Envelope::Request {
            id: 1,
            body: Request::Hello {
                protocol: 8,
                app_version: "0".into(),
                role: ClientRole::Gui,
            },
        };
        let mismatch = Envelope::Response {
            id: 1,
            body: Err(MuxError::ProtocolMismatch { mux: 9, min: 8 }),
        };
        assert_eq!(
            postcard::to_stdvec(&hello).unwrap(),
            [0, 1, 0, 8, 1, b'0', 0]
        );
        assert_eq!(postcard::to_stdvec(&mismatch).unwrap(), [1, 1, 1, 0, 9, 8]);
    }

    #[test]
    fn oversized_and_malformed_frames_are_rejected() {
        let oversized = (MAX_FRAME_BYTES as u32 + 1).to_le_bytes();
        let malformed = [1, 0, 0, 0, 0xff];
        for bytes in [&oversized[..], &malformed[..]] {
            assert_eq!(
                read_message(&mut &bytes[..]).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }

    /// Field order is part of the encoding, so the schemas are compared as text.
    #[test]
    fn schema_changes_come_with_a_new_protocol_version() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/schema.json");
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let current = serde_json::json!({
            "protocol": PROTOCOL,
            "schema": schemars::schema_for!(Envelope),
        });
        let text = |value| serde_json::to_string_pretty(value).unwrap() + "\n";
        if saved["protocol"] == current["protocol"] {
            assert!(
                text(&saved) == text(&current),
                "the messages changed: raise PROTOCOL, then run this test with UPDATE_SCHEMA=1"
            );
        } else if std::env::var_os("UPDATE_SCHEMA").is_some() {
            std::fs::write(path, text(&current)).unwrap();
        } else {
            panic!("schema.json is for another version: run this test with UPDATE_SCHEMA=1");
        }
    }
}
