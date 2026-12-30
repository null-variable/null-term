//! The File Panel for a host. The mux holds the connection and copies the files.

use crate::{
    chrome::{RADIUS, Shades, button, main_button, panel_header, right_panel, text},
    file_panel::{Folder, WIDTH, read_folder, size_text},
    host_key::{self, HostKey},
    password, settings,
    transfers::{self, Transfers},
    workspace::short_path,
};
use config::{Host, HostKind};
use futures::{
    FutureExt, StreamExt,
    channel::{mpsc, oneshot},
};
use gpui::{
    App, AppContext, ClickEvent, ClipboardEntry, ClipboardItem, Context, Div, Entity, EventEmitter,
    ExternalPaths, FocusHandle, Focusable, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, PathPromptOptions, Render, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Task, Window, div, prelude::FluentBuilder, px, relative,
    uniform_list,
};
use ipc::Client;
use mux_protocol::{
    Direction, FilesRequest, Listing, RemoteFile, RemoteId, Request, Response, Secret, Transfer,
    TransferId, TransferState,
};
use percent_encoding::percent_decode_str;
use std::{
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use terminal_view::TextInput;

const HOME: &str = ".";
const FTP_PORT: u16 = 21;
const EDIT_DIR: &str = "null-term-edit-";

pub struct RemoteFiles {
    client: Arc<Client>,
    host: Host,
    /// Speaks SFTP with the host.
    argv: Vec<String>,
    /// Runs the command that is added at its end on the host, for one without SFTP.
    scp_argv: Option<Vec<String>>,
    /// Whether the connection has no listings, as the host has no SFTP.
    only_copies: bool,
    /// The directory to show first.
    start: String,
    /// The directory of the pane that the list last went to.
    cwd: Option<String>,
    link: Link,
    /// Whether it has tried to connect.
    tried: bool,
    listing: Option<Listing>,
    /// Counts the directories asked for, as only the answer about the last one matters.
    visits: u64,
    loading: bool,
    /// The name of a file in the listing.
    selected: Option<String>,
    /// Whether the next click on the button deletes the selected file.
    deleting: bool,
    naming: Option<Naming>,
    asking: Option<Asking>,
    /// Files of this computer next to those of the host, if the user wants them there.
    local: Option<Local>,
    /// Transfers that change what the lists show once they are over.
    copies: Vec<TransferId>,
    edits: Vec<Edit>,
    /// What the user allowed a program on the host to copy, until there is a connection.
    asked: Option<(Direction, String)>,
    /// The key of the host that `ssh` did not accept.
    host_key: Option<HostKey>,
    problem: Option<SharedString>,
}

/// A file of the host that is open in an editor here. Each save goes back to the host.
// shortcut: the copy stays in the temporary directory, as an editor may still have it open.
struct Edit {
    path: String,
    local: PathBuf,
    /// What the host had when the two were last the same.
    theirs: Option<RemoteFile>,
    /// The state of the copy that came from the host or was last sent there.
    saved: Option<Stamp>,
    /// Whether the host lacks what was last saved here.
    is_unsent: bool,
    /// Whether something is under way, after which the copy is looked at again.
    busy: bool,
    /// With whether it was among all transfers yet. Cancelled ones vanish from there.
    transfer: Option<(TransferId, bool)>,
    /// Set once the copy is there.
    watching: Option<Task<()>>,
    /// Whether null-term shows it, instead of the editor of the system.
    in_tab: bool,
}

/// The copy of a file of the host is there, and the user wants to see it.
pub struct OpenCopy {
    pub path: String,
    pub local: PathBuf,
}

impl EventEmitter<OpenCopy> for RemoteFiles {}

/// Whether the host has what was saved here.
pub enum Sent {
    Yes,
    Sending,
    /// The file on the host has changed in the meantime.
    Conflict(Transfer),
    No,
}

type Stamp = (SystemTime, u64);

struct Local {
    /// The directory asked for last.
    path: PathBuf,
    /// What is shown, until that one is read.
    folder: Option<Folder>,
    is_reading: bool,
    _reading: Task<()>,
}

/// A file of the host on its way to the local list, with its full path.
struct DraggedFile(String);

/// The name next to the mouse.
struct DragLabel(SharedString);

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = &Shades::new(&terminal_view::appearance(cx).colors);
        text(12.5, shades.foreground, self.0.clone())
            .px(px(8.))
            .py(px(4.))
            .rounded(px(RADIUS))
            .bg(shades.raised)
    }
}

enum Link {
    None,
    Connecting,
    Ready(RemoteId),
}

/// What the entered text is for. The paths are full ones.
enum Purpose {
    NewDir,
    Rename(String),
    Mode(String),
    /// The directory on the host for files that are chosen next.
    UploadTo,
    /// The file on the host.
    DownloadFrom,
}

/// Asks for a name, or for permissions.
struct Naming {
    input: Entity<TextInput>,
    purpose: Purpose,
    /// What had the keyboard before.
    previous: Option<FocusHandle>,
}

/// Asks for the password of an FTP server, which has no terminal to ask in.
struct Asking {
    input: Entity<TextInput>,
    /// What had the keyboard before.
    previous: Option<FocusHandle>,
}

impl RemoteFiles {
    pub fn new(
        client: Arc<Client>,
        host: Host,
        cwd: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_global::<Transfers>(|this, cx| {
            this.check_copies(cx);
            this.check_edits(cx);
            cx.notify();
        })
        .detach();
        let cwd = cwd.and_then(Path::to_str).map(str::to_owned);
        Self {
            client,
            argv: host.sftp_argv(),
            // On a host behind another one, only SFTP is passed on.
            scp_argv: host.sftp_command.is_none().then(|| {
                let mut argv = host.command_argv("");
                argv.pop();
                argv
            }),
            only_copies: false,
            start: cwd
                .clone()
                .or_else(|| host.directory.clone())
                .unwrap_or_else(|| HOME.into()),
            cwd,
            host,
            link: Link::None,
            tried: false,
            listing: None,
            visits: 0,
            loading: false,
            selected: None,
            deleting: false,
            naming: None,
            asking: None,
            local: None,
            copies: Vec::new(),
            edits: Vec::new(),
            asked: None,
            host_key: None,
            problem: None,
        }
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    pub fn is_connected(&self) -> bool {
        matches!(self.link, Link::Ready(_))
    }

    #[cfg(all(test, unix))]
    pub fn set_argv(&mut self, argv: Vec<String>, scp_argv: Option<Vec<String>>) {
        self.argv = argv;
        self.scp_argv = scp_argv;
    }

    fn send(
        &self,
        request: FilesRequest,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Result<Response, String>, &mut Context<Self>) + 'static,
    ) {
        let (reply, response) = oneshot::channel();
        self.client.request(Request::Files(request), move |result| {
            let _ = reply.send(result.map_err(|error| error.to_string()));
        });
        cx.spawn(async move |this, cx| {
            // Without an answer the mux is gone, which the window tells.
            let Ok(result) = response.await else { return };
            let _ = this.update(cx, |this, cx| {
                then(this, result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn fail(&mut self, problem: impl Into<SharedString>) {
        self.problem = Some(problem.into());
    }

    /// Connects as the user does so in a terminal. Only once, as it may be in vain: `ssh` can ask
    /// for a password there. A dangerous host waits for the button.
    pub fn follow(&mut self, cx: &mut Context<Self>) {
        if !self.tried && !self.host.danger {
            self.connect(cx);
        }
    }

    /// Shows the directory of a pane on the host, unless the list already went there. The user may
    /// have gone on from it.
    pub fn go_to(&mut self, cwd: &Path, cx: &mut Context<Self>) {
        let Some(cwd) = cwd.to_str().filter(|cwd| self.cwd.as_deref() != Some(cwd)) else {
            return;
        };
        self.cwd = Some(cwd.into());
        self.start = cwd.into();
        if self.is_connected() && !self.only_copies {
            self.problem = None;
            self.list(cwd.into(), false, cx);
        }
    }

    /// Copies what a program on the host asked for, once the user agreed. They choose the place or
    /// the files here.
    pub fn copy_asked(&mut self, direction: Direction, path: String, cx: &mut Context<Self>) {
        if self.is_connected() {
            self.problem = None;
            match direction {
                Direction::Download => self.download_from(path, cx),
                Direction::Upload => self.choose_uploads(Some(path), cx),
            }
            return;
        }
        self.connect(cx);
        // Otherwise it failed already.
        if matches!(self.link, Link::Connecting) {
            self.asked = Some((direction, path));
        }
    }

    /// Connects because the user said so. Asks for the password first if FTP needs one.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.asking.is_some() {
            self.end_asking(true, window, cx);
            return;
        }
        let is_anonymous = self.host.ftp_login().0 == "anonymous";
        if self.host.kind == HostKind::Ssh || is_anonymous || self.host.uses_saved_password() {
            self.connect(cx);
            return;
        }
        if matches!(self.link, Link::Connecting) {
            return;
        }
        let previous = window.focused(cx);
        let input = cx.new(|cx| TextInput::new("Password", cx).masked());
        window.focus(&input.focus_handle(cx), cx);
        self.asking = Some(Asking { input, previous });
        cx.notify();
    }

    fn end_asking(&mut self, connect: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(asking) = self.asking.take() else {
            return;
        };
        if let Some(previous) = &asking.previous {
            window.focus(previous, cx);
        }
        if connect {
            self.connect_ftp(asking.input.read(cx).text().to_owned(), cx);
        }
        cx.notify();
    }

    fn on_password_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.keystroke.key.as_str() {
            "escape" => self.end_asking(false, window, cx),
            "enter" => self.end_asking(true, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn connect_ftp(&mut self, password: String, cx: &mut Context<Self>) {
        let (user, host) = self.host.ftp_login();
        let request = FilesRequest::ConnectFtp {
            host: host.into(),
            port: self.host.port.map_or(FTP_PORT, |port| port.get()),
            user: user.into(),
            password: Secret(password),
            tls: !self.host.allow_plain_ftp,
        };
        self.connect_with(request, None, cx);
    }

    /// The keychain may ask the user first, so this does not wait for it.
    fn connect_ftp_with_saved(&mut self, cx: &mut Context<Self>) {
        self.link = Link::Connecting;
        self.problem = None;
        let host = self.host.clone();
        let loading = cx
            .background_executor()
            .spawn(async move { password::load(&host) });
        cx.spawn(async move |this, cx| {
            let result = loading.await;
            let _ = this.update(cx, |this, cx| match result {
                Ok(password) => this.connect_ftp(password, cx),
                Err(error) => {
                    this.link = Link::None;
                    this.fail(format!("Could not read the saved password: {error:#}"));
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn connect(&mut self, cx: &mut Context<Self>) {
        self.tried = true;
        if matches!(self.link, Link::Connecting) {
            return;
        }
        if self.host.kind == HostKind::Ftp {
            if self.host.uses_saved_password() {
                self.connect_ftp_with_saved(cx);
            } else {
                // Servers for everybody take any password.
                self.connect_ftp("anonymous@".into(), cx);
            }
            return;
        }
        let env = if self.host.uses_saved_password() {
            match password::environment(&self.host) {
                Ok(env) => env,
                Err(error) => {
                    self.fail(format!("Could not offer the saved password: {error:#}"));
                    cx.notify();
                    return;
                }
            }
        } else {
            Vec::new()
        };
        let scp = self.scp_argv.clone().map(|cmd| FilesRequest::ConnectScp {
            cmd,
            env: env.clone(),
        });
        let cmd = self.argv.clone();
        self.connect_with(FilesRequest::Connect { cmd, env }, scp, cx);
    }

    /// Tries `scp` if the host turns out to have no SFTP.
    fn connect_with(
        &mut self,
        request: FilesRequest,
        scp: Option<FilesRequest>,
        cx: &mut Context<Self>,
    ) {
        self.link = Link::Connecting;
        self.problem = None;
        self.host_key = None;
        let only_copies = matches!(request, FilesRequest::ConnectScp { .. });
        self.send(request, cx, move |this, result, cx| match result {
            Ok(Response::Remote(remote)) => {
                this.link = Link::Ready(remote);
                this.only_copies = only_copies;
                if let Some((direction, path)) = this.asked.take() {
                    this.copy_asked(direction, path, cx);
                }
                if only_copies {
                    this.listing = None;
                    return;
                }
                let shown = this.listing.as_ref().map(|listing| listing.path.clone());
                let path = shown.unwrap_or_else(|| this.start.clone());
                this.list(path, true, cx);
            }
            Ok(_) => {}
            Err(problem) => match scp.filter(|_| lacks_sftp(&problem)) {
                Some(scp) => this.connect_with(scp, None, cx),
                None if host_key::is_refused(&problem) => {
                    this.ask_about_key(problem, cx);
                }
                None => {
                    this.link = Link::None;
                    this.asked = None;
                    this.fail(problem);
                }
            },
        });
        cx.notify();
    }

    /// `ssh` did not tell the key when it failed with `problem`.
    fn ask_about_key(&mut self, problem: String, cx: &mut Context<Self>) {
        let argv = self.argv.clone();
        let checking = cx
            .background_executor()
            .spawn(async move { host_key::check(&argv, None) });
        cx.spawn(async move |this, cx| {
            let result = checking.await;
            let _ = this.update(cx, |this, cx| {
                this.link = Link::None;
                match result {
                    Ok(Some(key)) => this.host_key = Some(key),
                    // It may be about a host that only another one reaches.
                    Ok(None) | Err(_) => {
                        this.asked = None;
                        this.fail(problem);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Connects again once `ssh` knows the key. If the host shows yet another one, that fails, and
    /// the user is asked about it.
    fn trust_key(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.host_key.take() else {
            return;
        };
        self.link = Link::Connecting;
        let argv = self.argv.clone();
        let checking = cx
            .background_executor()
            .spawn(async move { host_key::check(&argv, Some(&key.fingerprint)) });
        cx.spawn(async move |this, cx| {
            let result = checking.await;
            let _ = this.update(cx, |this, cx| {
                this.link = Link::None;
                match result {
                    Ok(_) => this.connect(cx),
                    Err(error) => {
                        this.asked = None;
                        this.fail(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn refuse_key(&mut self, cx: &mut Context<Self>) {
        self.host_key = None;
        self.asked = None;
        cx.notify();
    }

    fn key_card(&self, key: &HostKey, shades: &Shades, cx: &mut Context<Self>) -> Div {
        let line = |color, line: String| text(11.5, color, line).whitespace_normal();
        let card = div()
            .debug_selector(|| "files-host-key".into())
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(8.))
            .mx(px(14.))
            .my(px(8.))
            .p(px(10.))
            .rounded(px(RADIUS))
            .bg(shades.raised);
        let server = &key.server;
        let fingerprint = line(shades.foreground, key.fingerprint.clone());
        if key.is_changed {
            let warning = format!(
                "The key of {server} has changed. Somebody may be posing as the host, or it was \
                 set up again. This is its key now:"
            );
            let help = format!(
                "Ask who runs the host. Only if the key is right, remove the old one with \
                 ssh-keygen -R \"{server}\" and connect again."
            );
            return card
                .child(line(shades.red, warning))
                .child(fingerprint)
                .child(line(shades.muted, help));
        }
        let question = format!(
            "{server} is not known yet. Compare its key with the one that you got from who runs \
             the host:"
        );
        let trust = main_button("files-trust-key", "Trust and connect", shades)
            .debug_selector(|| "files-trust-key".into())
            .on_click(cx.listener(|this, _, _, cx| this.trust_key(cx)));
        let refuse = button("files-refuse-key", "Cancel", shades)
            .debug_selector(|| "files-refuse-key".into())
            .on_click(cx.listener(|this, _, _, cx| this.refuse_key(cx)));
        card.child(line(shades.foreground, question))
            .child(fingerprint)
            .child(div().flex().gap(px(8.)).child(trust).child(refuse))
    }

    /// `or_home` shows the home directory if this one cannot be read.
    fn list(&mut self, path: String, or_home: bool, cx: &mut Context<Self>) {
        let Link::Ready(remote) = self.link else {
            return;
        };
        self.visits += 1;
        self.loading = true;
        let visit = self.visits;
        self.send(
            FilesRequest::List { remote, path },
            cx,
            move |this, result, cx| {
                if this.visits != visit {
                    return;
                }
                this.loading = false;
                match result {
                    Ok(Response::Listing(listing)) => this.show(listing),
                    Ok(_) => {}
                    Err(_) if or_home => this.list(HOME.into(), false, cx),
                    Err(problem) => this.fail(problem),
                }
            },
        );
        cx.notify();
    }

    fn show(&mut self, listing: Listing) {
        let old = self.listing.as_ref();
        let is_same = old.is_some_and(|old| old.path == listing.path);
        let is_there = |name: &String| listing.files.iter().any(|file| file.name == *name);
        if !is_same || !self.selected.as_ref().is_some_and(is_there) {
            self.selected = None;
            self.deleting = false;
        }
        self.listing = Some(listing);
    }

    fn open(&mut self, path: String, cx: &mut Context<Self>) {
        self.problem = None;
        self.list(path, false, cx);
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(listing) = &self.listing {
            self.list(listing.path.clone(), false, cx);
        }
    }

    fn select(&mut self, name: String, cx: &mut Context<Self>) {
        self.selected = Some(name);
        self.deleting = false;
        cx.notify();
    }

    fn selected(&self) -> Option<(&RemoteFile, String)> {
        let (listing, name) = (self.listing.as_ref()?, self.selected.as_ref()?);
        let file = listing.files.iter().find(|file| file.name == *name)?;
        Some((file, join(&listing.path, name)))
    }

    /// For what only answers whether it worked, and changes the directory.
    fn change(&mut self, request: FilesRequest, cx: &mut Context<Self>) {
        self.problem = None;
        self.send(request, cx, |this, result, cx| match result {
            Ok(_) => this.refresh(cx),
            Err(problem) => this.fail(problem),
        });
    }

    fn copy(
        &mut self,
        remote: RemoteId,
        direction: Direction,
        local: PathBuf,
        path: String,
        replace: bool,
        cx: &mut Context<Self>,
    ) {
        // Until the answer, or it would look as if nothing was under way.
        if let Some(edit) = self.edits.iter_mut().find(|edit| edit.local == local) {
            edit.busy = true;
        }
        let request = FilesRequest::Copy {
            remote,
            direction,
            local: local.clone(),
            path,
            replace,
        };
        self.send(request, cx, move |this, result, cx| {
            let mut edits = this.edits.iter_mut();
            let edit = edits.find(|edit| edit.local == local);
            match result {
                Ok(Response::Transfer(id)) => {
                    if let Some(edit) = edit {
                        edit.busy = true;
                        edit.transfer = Some((id, false));
                    }
                    if direction == Direction::Upload || this.local.is_some() {
                        this.copies.push(id);
                    }
                    // It may be over already.
                    this.check_copies(cx);
                    this.check_edits(cx);
                }
                Ok(_) => {}
                Err(problem) => {
                    if let Some(edit) = edit {
                        edit.busy = false;
                    }
                    this.fail(problem);
                }
            }
        });
    }

    /// Copies again what found another file in its place.
    pub fn overwrite(&mut self, old: Transfer, cx: &mut Context<Self>) {
        transfers::dismiss(old.id, cx);
        self.copy(old.remote, old.direction, old.local, old.path, true, cx);
    }

    /// Copies again under a name that is free, as far as is known here.
    fn keep_both(&mut self, old: Transfer, cx: &mut Context<Self>) {
        let (mut local, mut path) = (old.local, old.path);
        match old.direction {
            Direction::Download => {
                let name = local.file_name().unwrap_or_default().to_string_lossy();
                let name = free_name(&name, |name| local.with_file_name(name).exists());
                local.set_file_name(name);
            }
            Direction::Upload => {
                let (dir, name) = path.rsplit_once('/').unwrap_or_default();
                let all = transfers::all(cx);
                let listing = self.listing.as_ref();
                let listing = listing.filter(|listing| join(&listing.path, name) == path);
                let name = free_name(name, |name| {
                    let path = join(dir, name);
                    let mut files = listing.iter().flat_map(|listing| &listing.files);
                    files.any(|file| file.name == name) || all.iter().any(|one| one.path == path)
                });
                path = join(dir, &name);
            }
        }
        transfers::dismiss(old.id, cx);
        self.copy(old.remote, old.direction, local, path, false, cx);
    }

    /// About the copy of a file of the host.
    pub fn sent(&self, local: &Path, cx: &App) -> Sent {
        let Some(edit) = self.edits.iter().find(|edit| edit.local == local) else {
            return Sent::Yes;
        };
        if edit.busy {
            return Sent::Sending;
        }
        let mut uploads = transfers::all(cx)
            .iter()
            .rev()
            .filter(|transfer| transfer.local == local && transfer.direction == Direction::Upload);
        match uploads.next() {
            Some(last) if matches!(last.state, TransferState::Exists { .. }) => {
                Sent::Conflict(last.clone())
            }
            _ if edit.is_unsent || edit.saved != stamp(local) => Sent::No,
            _ => Sent::Yes,
        }
    }

    /// Sends the copy now if it was just saved, without waiting for the disk to tell.
    pub fn send_saved(&mut self, local: &Path, cx: &mut Context<Self>) {
        let edit = self.edits.iter().find(|edit| edit.local == local);
        if let Some(path) = edit.map(|edit| edit.path.clone()) {
            self.send_edit(&path, cx);
        }
    }

    /// Gives up what did not reach the host. The file comes from there again the next time.
    pub fn discard(&mut self, local: &Path, cx: &mut Context<Self>) {
        self.dismiss_failed(local, cx);
        self.edits.retain(|edit| edit.local != local);
        cx.notify();
    }

    fn dismiss_failed(&self, local: &Path, cx: &mut Context<Self>) {
        let all = transfers::all(cx).iter();
        let failed = all.filter(|one| one.local == local && one.state.is_over());
        for id in failed.map(|one| one.id).collect::<Vec<_>>() {
            transfers::dismiss(id, cx);
        }
    }

    /// Tries once more what did not reach the host.
    pub fn send_again(&mut self, local: &Path, cx: &mut Context<Self>) {
        self.dismiss_failed(local, cx);
        if let Some(edit) = self.edits.iter_mut().find(|edit| edit.local == local) {
            edit.saved = None;
            let path = edit.path.clone();
            self.send_edit(&path, cx);
        }
    }

    fn show_copy(&self, path: &str, cx: &mut Context<Self>) {
        let Some(edit) = self.edits.iter().find(|edit| edit.path == path) else {
            return;
        };
        let local = edit.local.clone();
        if edit.in_tab {
            let path = path.to_owned();
            cx.emit(OpenCopy { path, local });
        } else {
            open_in_editor(local, cx);
        }
    }

    fn find_edit(&mut self, path: &str) -> Option<&mut Edit> {
        self.edits.iter_mut().find(|edit| edit.path == path)
    }

    /// Opens the selected file in a tab or in an editor, and sends it back whenever it is saved.
    fn edit(&mut self, in_tab: bool, cx: &mut Context<Self>) {
        let Some((file, path)) = self.selected().filter(|(file, _)| !file.is_dir) else {
            return;
        };
        let file = file.clone();
        self.problem = None;
        if in_tab && !file.is_link && file.size > crate::file_view::most(Path::new(&file.name)) {
            let size = size_text(file.size);
            self.fail(format!("{} is too large to show ({size})", file.name));
            cx.notify();
            return;
        }
        if self.find_edit(&path).is_none() {
            let dir = match private_dir() {
                Ok(dir) => dir,
                Err(error) => {
                    self.fail(format!("Could not make a place for the file: {error}"));
                    cx.notify();
                    return;
                }
            };
            self.edits.push(Edit {
                path: path.clone(),
                local: dir.join(local_name(&file.name)),
                theirs: None,
                saved: None,
                is_unsent: false,
                busy: false,
                transfer: None,
                watching: None,
                in_tab,
            });
        }
        let Some(edit) = self.find_edit(&path) else {
            return;
        };
        edit.in_tab = in_tab;
        let now = stamp(&edit.local);
        let is_changed = now.is_some() && now != edit.saved;
        let is_current = now.is_some() && edit.theirs.as_ref() == Some(&file);
        if edit.watching.is_some() && (edit.busy || is_changed || is_current) {
            self.show_copy(&path, cx);
        } else if !edit.busy {
            edit.busy = true;
            self.look(path, cx, |this, path, found, cx| {
                this.copy_edit(path, Direction::Download, found, cx);
            });
        }
        cx.notify();
    }

    /// Finds out what the host has at `path` now.
    fn look(
        &mut self,
        path: String,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &str, Option<RemoteFile>, &mut Context<Self>) + 'static,
    ) {
        let Link::Ready(remote) = self.link else {
            if let Some(edit) = self.find_edit(&path) {
                edit.busy = false;
                // The next save tries again.
                edit.saved = None;
            }
            self.fail(format!("{path} was not copied: not connected"));
            return;
        };
        let (dir, name) = path.rsplit_once('/').unwrap_or_default();
        let (dir, name) = (if dir.is_empty() { "/" } else { dir }, name.to_owned());
        let request = FilesRequest::List {
            remote,
            path: dir.into(),
        };
        self.send(request, cx, move |this, result, cx| match result {
            Ok(Response::Listing(listing)) => {
                let found = listing.files.into_iter().find(|file| file.name == name);
                then(this, &path, found, cx);
            }
            Ok(_) => {}
            Err(problem) => {
                if let Some(edit) = this.find_edit(&path) {
                    edit.busy = false;
                    // The next save tries again.
                    edit.saved = None;
                }
                this.fail(format!("{name} was not copied: {problem}"));
            }
        });
    }

    /// `found` is what the host has now. An upload only replaces what the user has seen.
    fn copy_edit(
        &mut self,
        path: &str,
        direction: Direction,
        found: Option<RemoteFile>,
        cx: &mut Context<Self>,
    ) {
        let Link::Ready(remote) = self.link else {
            if let Some(edit) = self.find_edit(path) {
                edit.busy = false;
                // The next save tries again.
                edit.saved = None;
            }
            return;
        };
        let Some(edit) = self.find_edit(path) else {
            return;
        };
        let replace = match direction {
            Direction::Download => {
                edit.theirs = found;
                true
            }
            // Other permissions do not make it another file.
            Direction::Upload => found.zip(edit.theirs.as_ref()).is_some_and(|(now, seen)| {
                (now.is_dir, now.size, now.modified) == (seen.is_dir, seen.size, seen.modified)
            }),
        };
        let local = edit.local.clone();
        self.copy(remote, direction, local, path.into(), replace, cx);
    }

    /// Goes on with the edits whose transfers are over.
    fn check_edits(&mut self, cx: &mut Context<Self>) {
        let mut ended = Vec::new();
        for edit in &mut self.edits {
            let Some((id, seen)) = &mut edit.transfer else {
                continue;
            };
            let all = transfers::all(cx);
            let transfer = all.iter().find(|transfer| transfer.id == *id);
            let is_over = transfer.map_or(*seen, |transfer| transfer.state.is_over());
            *seen |= transfer.is_some();
            if is_over {
                let done = transfer.filter(|transfer| transfer.state == TransferState::Done);
                ended.push((
                    edit.path.clone(),
                    *id,
                    done.map(|done| (done.direction, done.done_bytes, done.modified)),
                ));
                edit.transfer = None;
                edit.busy = false;
            }
        }
        for (path, id, done) in ended {
            match done {
                Some((Direction::Download, ..)) => {
                    transfers::dismiss(id, cx);
                    self.open_edit(&path, cx);
                }
                Some((Direction::Upload, sent, modified)) => {
                    // Or every save would leave a line in the list.
                    transfers::dismiss(id, cx);
                    if let Some(edit) = self.find_edit(&path) {
                        edit.busy = true;
                        edit.is_unsent = false;
                    }
                    self.look(path, cx, move |this, path, found, cx| {
                        if let Some(edit) = this.find_edit(path) {
                            // Somebody else may have written the file since, which the user has
                            // not seen.
                            edit.theirs = found.filter(|file| is_sent(file, sent, modified));
                            edit.busy = false;
                        }
                        this.send_edit(path, cx);
                    });
                }
                None => self.send_edit(&path, cx),
            }
        }
    }

    /// The copy has arrived.
    fn open_edit(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(edit) = self.find_edit(path) else {
            return;
        };
        edit.saved = stamp(&edit.local);
        edit.is_unsent = false;
        let local = edit.local.clone();
        if edit.watching.is_none() {
            let (sender, mut changes) = mpsc::unbounded();
            let watcher = settings::watch(local.parent().unwrap_or(&local), move || {
                let _ = sender.unbounded_send(());
            });
            let watcher = match watcher {
                Ok(watcher) => watcher,
                Err(error) => {
                    self.fail(format!("Could not watch the file for changes: {error}"));
                    return;
                }
            };
            let watched = path.to_owned();
            edit.watching = Some(cx.spawn(async move |this, cx| {
                let _watcher = watcher;
                while changes.next().await.is_some() {
                    cx.background_executor().timer(settings::SETTLE).await;
                    while let Some(Some(())) = changes.next().now_or_never() {}
                    let sent = this.update(cx, |this, cx| this.send_edit(&watched, cx));
                    if sent.is_err() {
                        return;
                    }
                }
            }));
        }
        self.show_copy(path, cx);
    }

    /// Sends the copy to the host if it was saved since the last time.
    fn send_edit(&mut self, path: &str, cx: &mut Context<Self>) {
        let Some(edit) = self.find_edit(path) else {
            return;
        };
        let now = stamp(&edit.local);
        if edit.busy || edit.watching.is_none() || now.is_none() || now == edit.saved {
            return;
        }
        edit.saved = now;
        edit.is_unsent = true;
        edit.busy = true;
        self.look(path.into(), cx, |this, path, found, cx| {
            this.copy_edit(path, Direction::Upload, found, cx);
        });
        cx.notify();
    }

    fn check_copies(&mut self, cx: &mut Context<Self>) {
        let all = transfers::all(cx);
        let mut is_new = false;
        self.copies.retain(|id| {
            let transfer = all.iter().find(|transfer| transfer.id == *id);
            is_new |= transfer.is_some_and(|transfer| transfer.state == TransferState::Done);
            // The answer with the id can arrive before the first event about the transfer.
            transfer.is_none_or(|transfer| !transfer.state.is_over())
        });
        if is_new {
            self.refresh(cx);
            if let Some(local) = &self.local {
                self.browse_local(local.path.clone(), cx);
            }
        }
    }

    fn toggle_local(&mut self, cx: &mut Context<Self>) {
        if self.local.take().is_none() {
            self.browse_local(downloads(), cx);
        }
        cx.notify();
    }

    /// Shows a directory of this computer next to the one of the host.
    pub fn browse_local(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let wanted = path.clone();
        let reading = cx
            .background_executor()
            .spawn(async move { read_folder(&wanted) });
        let reading = cx.spawn(async move |this, cx| {
            let folder = reading.await;
            let _ = this.update(cx, |this, cx| {
                let Some(local) = &mut this.local else { return };
                local.is_reading = false;
                if folder.is_some() {
                    local.folder = folder;
                } else {
                    if let Some(shown) = &local.folder {
                        local.path = shown.path.clone();
                    }
                    this.fail("Could not read the folder on this computer");
                }
                cx.notify();
            });
        });
        self.local = Some(Local {
            path,
            folder: self.local.take().and_then(|local| local.folder),
            is_reading: true,
            _reading: reading,
        });
    }

    /// Downloads into the directory that the local list shows.
    fn drop_here(&mut self, path: &str, cx: &mut Context<Self>) {
        let folder = self.local.as_ref().and_then(|local| local.folder.as_ref());
        let (Link::Ready(remote), Some(folder)) = (&self.link, folder) else {
            return;
        };
        let (remote, dir) = (*remote, folder.path.clone());
        self.problem = None;
        let to = dir.join(local_name(path.rsplit('/').next().unwrap_or(path)));
        self.copy(remote, Direction::Download, to, path.into(), false, cx);
        cx.notify();
    }

    fn upload(&mut self, files: &[PathBuf], cx: &mut Context<Self>) {
        if let Some(listing) = &self.listing {
            self.upload_to(listing.path.clone(), files, cx);
        }
    }

    fn upload_to(&mut self, dir: String, files: &[PathBuf], cx: &mut Context<Self>) {
        let Link::Ready(remote) = self.link else {
            return;
        };
        self.problem = None;
        for local in files {
            if local.is_dir() {
                self.fail("Only files can be uploaded, not folders");
                continue;
            }
            let Some(name) = local.file_name().and_then(|name| name.to_str()) else {
                self.fail("A file has a name that is not valid text");
                continue;
            };
            let path = join(&dir, name);
            self.copy(remote, Direction::Upload, local.clone(), path, false, cx);
        }
        cx.notify();
    }

    /// Uploads the files that were copied in the file manager.
    fn paste(&mut self, cx: &mut Context<Self>) {
        let files = cx.read_from_clipboard().map(|item| copied_files(&item));
        let files = files.unwrap_or_default();
        if files.is_empty() {
            self.fail("No files were copied");
            cx.notify();
            return;
        }
        self.upload(&files, cx);
    }

    /// Without `dir` they go where the listing is by then.
    fn choose_uploads(&mut self, dir: Option<String>, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Upload".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(chosen) = chosen.await else { return };
            let _ = this.update(cx, |this, cx| match chosen {
                Ok(files) => {
                    let files = files.unwrap_or_default();
                    match dir {
                        Some(dir) => this.upload_to(dir, &files, cx),
                        None => this.upload(&files, cx),
                    }
                }
                Err(error) => {
                    this.fail(format!("{error:#}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn download(&mut self, cx: &mut Context<Self>) {
        let selected = self.selected().filter(|(file, _)| !file.is_dir);
        if let Some((_, path)) = selected {
            self.download_from(path, cx);
        }
    }

    fn download_from(&mut self, path: String, cx: &mut Context<Self>) {
        let Link::Ready(remote) = self.link else {
            return;
        };
        let chosen = cx.prompt_for_new_path(&downloads(), path.rsplit('/').next());
        cx.spawn(async move |this, cx| {
            let Ok(chosen) = chosen.await else { return };
            let _ = this.update(cx, |this, cx| match chosen {
                // The dialog of the system has asked about replacing a file.
                Ok(Some(local)) => this.copy(remote, Direction::Download, local, path, true, cx),
                Ok(None) => {}
                Err(error) => {
                    this.fail(format!("{error:#}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Asks once more before it does.
    fn delete(&mut self, cx: &mut Context<Self>) {
        let (Link::Ready(remote), Some((_, path))) = (&self.link, self.selected()) else {
            return;
        };
        let remote = *remote;
        if self.deleting {
            self.deleting = false;
            self.change(FilesRequest::Remove { remote, path }, cx);
        } else {
            self.deleting = true;
        }
        cx.notify();
    }

    fn ask_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((file, path)) = self.selected() {
            let name = file.name.clone();
            self.ask(Purpose::Rename(path), name, window, cx);
        }
    }

    fn ask_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((file, path)) = self.selected() {
            let mode = file.mode.map(|mode| format!("{mode:03o}"));
            self.ask(Purpose::Mode(path), mode.unwrap_or_default(), window, cx);
        }
    }

    fn ask(&mut self, purpose: Purpose, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let hint = match purpose {
            Purpose::Mode(_) => "Permissions, like 644",
            Purpose::UploadTo => "Folder on the host, like /srv",
            Purpose::DownloadFrom => "File on the host, like /etc/hosts",
            _ => "Name",
        };
        let input = cx.new(|cx| TextInput::new(hint, cx));
        input.update(cx, |input, cx| input.set_text(text, cx));
        let old = self.naming.take().and_then(|naming| naming.previous);
        let previous = old.or_else(|| window.focused(cx));
        window.focus(&input.focus_handle(cx), cx);
        self.naming = Some(Naming {
            input,
            purpose,
            previous,
        });
        cx.notify();
    }

    fn end_naming(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(naming) = &self.naming else {
            return;
        };
        let text = naming.input.read(cx).text().to_owned();
        let is_upload = matches!(naming.purpose, Purpose::UploadTo);
        if is_upload || matches!(naming.purpose, Purpose::DownloadFrom) {
            if save {
                if !text.starts_with('/') || !is_upload && text.ends_with('/') {
                    self.fail("Enter a full path that starts with a slash");
                    cx.notify();
                    return;
                }
                self.problem = None;
                match is_upload {
                    true => self.choose_uploads(Some(text), cx),
                    false => self.download_from(text, cx),
                }
            }
        } else if save {
            let Some(listing) = &self.listing else {
                return;
            };
            let is_name = !matches!(text.as_str(), "" | "." | "..") && !text.contains('/');
            if let Link::Ready(remote) = self.link {
                let request = match &naming.purpose {
                    Purpose::Mode(path) => parse_mode(&text)
                        .map(|mode| FilesRequest::SetMode {
                            remote,
                            path: path.clone(),
                            mode,
                        })
                        .ok_or("Enter permissions like 644 or 0755"),
                    _ if !is_name => Err("Enter a name without a slash"),
                    Purpose::Rename(from) => Ok(FilesRequest::Rename {
                        remote,
                        to: join(parent(from).unwrap_or("/"), &text),
                        from: from.clone(),
                    }),
                    Purpose::NewDir => Ok(FilesRequest::CreateDir {
                        remote,
                        path: join(&listing.path, &text),
                    }),
                    Purpose::UploadTo | Purpose::DownloadFrom => return,
                };
                match request {
                    Ok(request) => self.change(request, cx),
                    Err(problem) => {
                        self.fail(problem);
                        cx.notify();
                        return;
                    }
                }
            }
        }
        let previous = self.naming.take().and_then(|naming| naming.previous);
        if let Some(previous) = previous {
            window.focus(&previous, cx);
        }
        cx.notify();
    }

    fn on_name_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.end_naming(false, window, cx),
            "enter" => self.end_naming(true, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// For a host without listings, where the user has to know the paths.
    fn copy_tools(&self, shades: &Shades, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tool = |id: &'static str, label: &'static str| {
            button(id, label, shades)
                .debug_selector(move || id.into())
                .px(px(10.))
        };
        let about = "This host has no SFTP, so its files cannot be listed. Single files can be \
                     copied with scp if you know their paths.";
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .gap(px(6.))
            .px(px(14.))
            .py(px(8.))
            .child(text(11.5, shades.muted, about).whitespace_normal())
            .child(
                tool("scp-upload", "↑ Upload…").on_click(cx.listener(|this, _, window, cx| {
                    this.ask(Purpose::UploadTo, String::new(), window, cx);
                })),
            )
            .child(tool("scp-download", "↓ Download…").on_click(cx.listener(
                |this, _, window, cx| {
                    this.ask(Purpose::DownloadFrom, String::new(), window, cx);
                },
            )))
    }

    fn tools(&self, shades: &Shades, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tool = |id: &'static str, label: &'static str| {
            button(id, label, shades)
                .debug_selector(move || id.into())
                .px(px(10.))
        };
        let selected = self.selected();
        let is_file = selected.as_ref().is_some_and(|(file, _)| !file.is_dir);
        let local = if self.local.is_some() {
            "Hide Local"
        } else {
            "Show Local"
        };
        let delete = if self.deleting {
            "Really Delete?"
        } else {
            "Delete"
        };
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .gap(px(6.))
            .px(px(14.))
            .py(px(8.))
            .border_b_1()
            .border_color(shades.border)
            .child(
                tool("files-upload", "↑ Upload")
                    .on_click(cx.listener(|this, _, _, cx| this.choose_uploads(None, cx))),
            )
            .child(
                tool("files-paste", "Paste").on_click(cx.listener(|this, _, _, cx| this.paste(cx))),
            )
            .child(
                tool("files-folder", "+ Folder").on_click(cx.listener(|this, _, window, cx| {
                    this.ask(Purpose::NewDir, String::new(), window, cx);
                })),
            )
            .child(
                tool("files-refresh", "Refresh").on_click(cx.listener(|this, _, _, cx| {
                    this.problem = None;
                    this.refresh(cx);
                })),
            )
            .child(
                tool("files-local", local)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_local(cx))),
            )
            .when(is_file, |tools| {
                tools
                    .child(
                        tool("files-download", "↓ Download")
                            .on_click(cx.listener(|this, _, _, cx| this.download(cx))),
                    )
                    .child(
                        tool("files-open", "Open")
                            .on_click(cx.listener(|this, _, _, cx| this.edit(true, cx))),
                    )
                    .child(
                        tool("files-edit", "Edit in Another App")
                            .on_click(cx.listener(|this, _, _, cx| this.edit(false, cx))),
                    )
            })
            .when(selected.is_some(), |tools| {
                tools
                    .child(
                        tool("files-rename", "Rename").on_click(
                            cx.listener(|this, _, window, cx| this.ask_rename(window, cx)),
                        ),
                    )
                    .child(
                        tool("files-mode", "Permissions")
                            .on_click(cx.listener(|this, _, window, cx| this.ask_mode(window, cx))),
                    )
                    .child(
                        tool("files-delete", delete)
                            .text_color(shades.red)
                            .on_click(cx.listener(|this, _, _, cx| this.delete(cx))),
                    )
            })
    }

    fn list_view(
        &self,
        listing: &Listing,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let shades = *shades;
        let count = listing.files.len() + usize::from(parent(&listing.path).is_some());
        // Each directory has its own scroll position, so a new one starts at the top.
        let id = SharedString::from(format!("remote-rows {}", listing.path));
        let rows = cx.processor(move |this, range: Range<usize>, _, cx| {
            range
                .filter_map(|index| this.row(index, &shades, cx))
                .collect::<Vec<_>>()
        });
        let more = (listing.more > 0).then(|| format!("{} more files", listing.more));
        let hint = "Drop files here to upload. Right-click to select a folder.";
        div()
            .id("remote-files")
            .debug_selector(|| "remote-files".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .drag_over::<ExternalPaths>(move |list, _, _, _| list.bg(shades.raised))
            .on_drop(cx.listener(|this, files: &ExternalPaths, _, cx| {
                this.upload(files.paths(), cx);
            }))
            .child(uniform_list(id, count, rows).flex_1().min_h_0())
            .children(more.map(|more| text(11.5, shades.muted, more).px(px(14.)).py(px(8.))))
            .child(
                text(11., shades.dim, hint)
                    .whitespace_normal()
                    .px(px(14.))
                    .py(px(10.)),
            )
    }

    /// The files of this computer, which can be dragged to those of the host and the other way.
    fn local_view(
        &self,
        local: &Local,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let shades = *shades;
        let folder = local.folder.as_ref();
        let has_parent = folder.is_some_and(|folder| folder.path.parent().is_some());
        let count = folder.map_or(0, |folder| folder.files.len() + usize::from(has_parent));
        let place = short_path(folder.map_or(&local.path, |folder| &folder.path));
        // Each directory has its own scroll position, so a new one starts at the top.
        let id = SharedString::from(format!("local-rows {place}"));
        let rows = cx.processor(move |this, range: Range<usize>, _, cx| {
            range
                .filter_map(|index| this.local_row(index, &shades, cx))
                .collect::<Vec<_>>()
        });
        let more = folder.filter(|folder| folder.more > 0);
        let more = more.map(|folder| format!("{} more files", folder.more));
        let hint = "Drag files between the two lists to copy them.";
        let is_loading = local.is_reading && folder.is_none();
        let loading =
            is_loading.then(|| text(11.5, shades.muted, "Loading…").flex_none().px(px(14.)));
        right_panel(WIDTH, &shades)
            .child(panel_header(&shades).child("This Computer"))
            .child(
                text(11.5, shades.muted, place)
                    .flex_none()
                    .px(px(14.))
                    .py(px(8.))
                    .truncate(),
            )
            .children(loading)
            .child(
                div()
                    .id("local-list")
                    .debug_selector(|| "local-list".into())
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .drag_over::<DraggedFile>(move |list, _, _, _| list.bg(shades.raised))
                    .on_drop(cx.listener(|this, file: &DraggedFile, _, cx| {
                        this.drop_here(&file.0, cx);
                    }))
                    .child(uniform_list(id, count, rows).flex_1().min_h_0())
                    .children(
                        more.map(|more| text(11.5, shades.muted, more).px(px(14.)).py(px(8.))),
                    )
                    .child(
                        text(11., shades.dim, hint)
                            .whitespace_normal()
                            .px(px(14.))
                            .py(px(10.)),
                    ),
            )
    }

    /// The parent directory comes first, if there is one. A click on a file shows it in the file
    /// manager.
    fn local_row(
        &self,
        index: usize,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let folder = self.local.as_ref()?.folder.as_ref()?;
        let parent = folder.path.parent();
        let (icon, name, path, size) = match (index, parent) {
            (0, Some(parent)) => ("↰", "..".to_owned(), parent.to_owned(), None),
            _ => {
                let file = folder.files.get(index - usize::from(parent.is_some()))?;
                let icon = if file.size.is_some() { "·" } else { "▸" };
                (icon, file.name.clone(), file.path.clone(), file.size)
            }
        };
        let is_file = size.is_some();
        let color = if is_file && name.starts_with('.') {
            shades.muted
        } else {
            shades.foreground
        };
        let raised = shades.raised;
        let (selector, label) = (format!("local-{name}"), SharedString::from(name.clone()));
        let dragged = ExternalPaths([path.clone()].into_iter().collect());
        let size = size.map(size_text).unwrap_or_default();
        Some(
            div()
                .id(("local-file", index))
                .debug_selector(move || selector)
                .role(Role::Button)
                .aria_label(name.clone())
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .h(px(26.))
                .px(px(14.))
                .cursor_pointer()
                .hover(move |row| row.bg(raised))
                .child(text(12.5, shades.muted, icon).flex_none().w(px(14.)))
                .child(text(12.5, color, name).flex_1().min_w_0().truncate())
                .child(text(11.5, shades.muted, size).flex_none())
                .when(is_file, |row| {
                    // The same as files from the file manager.
                    row.on_drag(dragged, move |_, _, _, cx| {
                        let label = label.clone();
                        cx.new(|_| DragLabel(label))
                    })
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if is_file {
                        cx.reveal_path(&path);
                    } else {
                        this.problem = None;
                        this.browse_local(path.clone(), cx);
                    }
                })),
        )
    }

    /// The parent directory comes first, if there is one.
    fn row(&self, index: usize, shades: &Shades, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let listing = self.listing.as_ref()?;
        let raised = shades.raised;
        let row = |icon: &'static str, name: String, color| {
            div()
                .id(("remote-file", index))
                .role(Role::Button)
                .aria_label(name.clone())
                .flex()
                .items_center()
                .gap(px(8.))
                .w_full()
                .h(px(26.))
                .px(px(14.))
                .cursor_pointer()
                .hover(move |row| row.bg(raised))
                .child(text(12.5, shades.muted, icon).flex_none().w(px(14.)))
                .child(text(12.5, color, name).flex_1().min_w_0().truncate())
        };
        let index = match parent(&listing.path) {
            Some(parent) if index == 0 => {
                let parent = parent.to_owned();
                return Some(
                    row("↰", "..".into(), shades.foreground)
                        .debug_selector(|| "remote-parent".into())
                        .on_click(cx.listener(move |this, _, _, cx| this.open(parent.clone(), cx))),
                );
            }
            Some(_) => index - 1,
            None => index,
        };
        let file = listing.files.get(index)?;
        let color = match file {
            _ if file.is_link => shades.accent,
            _ if file.name.starts_with('.') => shades.muted,
            _ => shades.foreground,
        };
        let icon = if file.is_dir { "▸" } else { "·" };
        let size = (!file.is_dir).then(|| size_text(file.size));
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.unwrap_or_default().as_secs();
        let age = file
            .modified
            .map(|time| age(now.saturating_sub(time.into())));
        let cell = |width: f32, label: Option<String>| {
            div()
                .flex()
                .flex_none()
                .justify_end()
                .w(px(width))
                .child(text(11.5, shades.muted, label.unwrap_or_default()))
        };
        let (name, right_name) = (file.name.clone(), file.name.clone());
        let path = join(&listing.path, &name);
        let (is_dir, selector) = (file.is_dir, format!("remote-{name}"));
        Some(
            row(icon, name.clone(), color)
                .debug_selector(move || selector)
                .when(self.selected.as_ref() == Some(&name), |row| {
                    row.bg(raised).aria_selected(true)
                })
                .child(cell(60., size))
                .child(cell(32., age))
                .when(!is_dir && self.local.is_some(), |row| {
                    let label = SharedString::from(name.clone());
                    row.on_drag(DraggedFile(path.clone()), move |_, _, _, cx| {
                        let label = label.clone();
                        cx.new(|_| DragLabel(label))
                    })
                })
                .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                    if is_dir {
                        this.open(path.clone(), cx);
                    } else {
                        this.select(name.clone(), cx);
                        if event.click_count() == 2 {
                            this.edit(true, cx);
                        }
                    }
                }))
                // A click opens a directory, so this is how to rename or delete one.
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _, _, cx| this.select(right_name.clone(), cx)),
                ),
        )
    }

    fn transfer(
        &self,
        transfer: &Transfer,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = transfer.id;
        let arrow = match transfer.direction {
            Direction::Download => "↓",
            Direction::Upload => "↑",
        };
        let name = transfer.path.rsplit('/').next().unwrap_or_default();
        let part = transfer.done_bytes as f32 / transfer.total_bytes.max(1) as f32;
        let (info, color) = match &transfer.state {
            TransferState::Waiting => ("Waiting".into(), shades.muted),
            TransferState::Running => (
                format!("{:.0}% of {}", part * 100., size_text(transfer.total_bytes)),
                shades.muted,
            ),
            TransferState::Done => ("Done".into(), shades.muted),
            TransferState::Exists { is_newer: true } => ("Older one there".into(), shades.yellow),
            TransferState::Exists { .. } => ("Already there".into(), shades.yellow),
            TransferState::Cancelled => ("Cancelled".into(), shades.muted),
            TransferState::Failed { .. } => ("Failed".into(), shades.red),
            TransferState::Paused => (format!("Paused at {:.0}%", part * 100.), shades.yellow),
        };
        let act = |id: String, label: &'static str| {
            let selector = id.clone();
            button(SharedString::from(id), label, shades)
                .debug_selector(move || selector)
                .py(px(2.))
        };
        let end = if transfer.state.is_over() {
            let label = match transfer.state {
                TransferState::Exists { .. } => "Skip",
                _ => "Dismiss",
            };
            act(format!("transfer-dismiss-{id}"), label)
                .on_click(cx.listener(move |_, _, _, cx| transfers::dismiss(id, cx)))
        } else {
            act(format!("transfer-cancel-{id}"), "Cancel").on_click(cx.listener(
                move |this, _, _, cx| {
                    let request = FilesRequest::Cancel { transfer: id };
                    this.send(request, cx, |_, _, _| {});
                },
            ))
        };
        let exists = matches!(transfer.state, TransferState::Exists { .. });
        let replace = exists.then(|| {
            let old = transfer.clone();
            act(format!("transfer-replace-{id}"), "Overwrite")
                .on_click(cx.listener(move |this, _, _, cx| this.overwrite(old.clone(), cx)))
        });
        // An edited file belongs to the one on the host, and not to a second one.
        let is_edit = self.edits.iter().any(|edit| edit.local == transfer.local);
        let both = (exists && !is_edit).then(|| {
            let old = transfer.clone();
            act(format!("transfer-both-{id}"), "Keep both")
                .on_click(cx.listener(move |this, _, _, cx| this.keep_both(old.clone(), cx)))
        });
        let hold = (!transfer.state.is_over()).then(|| {
            let is_paused = transfer.state == TransferState::Paused;
            let label = if is_paused { "Resume" } else { "Pause" };
            act(format!("transfer-hold-{id}"), label).on_click(cx.listener(
                move |this, _, _, cx| {
                    let request = match is_paused {
                        true => FilesRequest::Resume { transfer: id },
                        false => FilesRequest::Pause { transfer: id },
                    };
                    this.send(request, cx, |_, _, _| {});
                },
            ))
        });
        let retry = matches!(transfer.state, TransferState::Failed { .. }).then(|| {
            let old = transfer.clone();
            act(format!("transfer-retry-{id}"), "Retry").on_click(cx.listener(
                move |this, _, _, cx| {
                    let old = old.clone();
                    transfers::dismiss(old.id, cx);
                    // Asks again before it replaces something.
                    this.copy(old.remote, old.direction, old.local, old.path, false, cx);
                },
            ))
        });
        // Three choices do not fit next to the name.
        let (beside, choices) = match replace {
            None => (Some(end), None),
            Some(replace) => {
                let choices = div().flex().gap(px(8.));
                (None, Some(choices.child(replace).children(both).child(end)))
            }
        };
        let below = match &transfer.state {
            TransferState::Failed { reason } => Some(reason.clone()),
            _ => transfers::pace(transfer, cx),
        };
        let is_partial = matches!(
            transfer.state,
            TransferState::Running | TransferState::Paused
        );
        let bar = is_partial.then(|| {
            div().h(px(4.)).rounded(px(2.)).bg(shades.border).child(
                div()
                    .h_full()
                    .w(relative(part.min(1.)))
                    .rounded(px(2.))
                    .bg(shades.accent),
            )
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        text(12., shades.foreground, format!("{arrow} {name}"))
                            .flex_1()
                            .min_w_0()
                            .truncate(),
                    )
                    .child(text(11.5, color, info).flex_none())
                    .children(retry)
                    .children(hold)
                    .children(beside),
            )
            .children(choices)
            .children(bar)
            .children(below.map(|below| text(11.5, shades.muted, below).whitespace_normal()))
    }
}

fn stamp(file: &Path) -> Option<Stamp> {
    let data = fs::metadata(file).ok()?;
    Some((data.modified().ok()?, data.len()))
}

/// Whether `file` is still the one that was sent, as far as the host tells.
fn is_sent(file: &RemoteFile, size: u64, modified: Option<u32>) -> bool {
    let is_same_time = modified.is_none() || file.modified.is_none() || file.modified == modified;
    // Some servers tell the size and time of the link itself.
    file.is_link || file.size == size && is_same_time
}

/// Whether it is the copy of a file on a host that is open in an editor.
pub fn is_edited(local: &Path) -> bool {
    let dir = local.parent().and_then(Path::file_name);
    dir.is_some_and(|dir| dir.to_string_lossy().starts_with(EDIT_DIR))
}

/// Only the user can read what is in it.
fn private_dir() -> io::Result<PathBuf> {
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    let time = time.unwrap_or_default().as_nanos();
    let name = format!("{EDIT_DIR}{}-{time}", std::process::id());
    let dir = std::env::temp_dir().join(name);
    #[cfg_attr(not(unix), expect(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir)?;
    Ok(dir)
}

/// The host must not choose a place outside of the directory.
fn local_name(name: &str) -> String {
    let is_special = |c: char| c.is_control() || r#"/\:*?"<>|"#.contains(c);
    let name = name.replace(is_special, "_");
    match &*name {
        "" | "." | ".." => "_".into(),
        _ => name,
    }
}

/// The system would run some files of the host instead of showing them.
#[cfg(windows)]
fn open_in_editor(file: PathBuf, _: &gpui::App) {
    if let Err(error) = std::process::Command::new("notepad.exe").arg(&file).spawn() {
        eprintln!("cannot open {}: {error}", file.display());
    }
}

#[cfg(not(windows))]
fn open_in_editor(file: PathBuf, cx: &gpui::App) {
    settings::open_text(file, cx);
}

impl Render for RemoteFiles {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = &Shades::new(&terminal_view::appearance(cx).colors);
        let is_ready = matches!(self.link, Link::Ready(_));
        let place = match (&self.link, &self.listing) {
            (Link::Connecting, _) => Some("Connecting…".to_owned()),
            (Link::Ready(_), None) if self.loading => Some("Loading…".to_owned()),
            (_, Some(listing)) => Some(listing.path.clone()),
            _ => None,
        };
        let is_new_key = self.host_key.as_ref().is_some_and(|key| !key.is_changed);
        let connect = match self.link {
            // The card has its own button.
            Link::None if is_new_key => None,
            Link::None => Some("Connect"),
            Link::Connecting => None,
            // The connection may have ended.
            Link::Ready(_) => self.problem.is_some().then_some("Reconnect"),
        };
        let connect = connect.map(|label| {
            let connect = main_button("files-connect", label, shades)
                .debug_selector(|| "files-connect".into())
                .on_click(cx.listener(|this, _, window, cx| this.start(window, cx)));
            div()
                .flex()
                .flex_none()
                .px(px(14.))
                .py(px(8.))
                .child(connect)
        });
        let problem = self.problem.clone().map(|problem| {
            text(11.5, shades.red, problem)
                .debug_selector(|| "files-problem".into())
                .whitespace_normal()
                .flex_none()
                .px(px(14.))
                .py(px(8.))
        });
        let host_key = self.host_key.as_ref();
        let host_key = host_key.map(|key| self.key_card(key, shades, cx));
        let input_box = |name: &'static str| {
            div()
                .debug_selector(move || name.into())
                .flex_none()
                .h(px(30.))
                .mx(px(14.))
                .my(px(8.))
                .px(px(8.))
                .rounded(px(RADIUS))
                .border_1()
                .border_color(shades.accent)
                .bg(shades.background)
        };
        let asking = self.asking.as_ref().map(|asking| {
            input_box("files-password")
                .on_key_down(cx.listener(Self::on_password_key))
                .child(asking.input.clone())
        });
        let protocol = match self.host.kind {
            HostKind::Ssh if is_ready && self.only_copies => "Files · SCP",
            HostKind::Ssh => "Files · SFTP",
            HostKind::Ftp if self.host.allow_plain_ftp => "Files · FTP",
            HostKind::Ftp => "Files · FTPS",
        };
        let warning = self.host.allow_plain_ftp.then(|| {
            let warning =
                "Not encrypted. Everybody on the way can read the password and the files.";
            text(11.5, shades.yellow, warning)
                .debug_selector(|| "files-plain-ftp".into())
                .whitespace_normal()
                .flex_none()
                .px(px(14.))
                .py(px(8.))
        });
        let naming = self.naming.as_ref().map(|naming| {
            input_box("files-name")
                .on_key_down(cx.listener(Self::on_name_key))
                .child(naming.input.clone())
        });
        let has_list = is_ready && self.listing.is_some();
        let tools = has_list.then(|| self.tools(shades, cx));
        let copy_tools = (is_ready && self.only_copies).then(|| self.copy_tools(shades, cx));
        let listing = self.listing.as_ref().filter(|_| has_list);
        let listing = listing.map(|listing| self.list_view(listing, shades, cx));
        let all = transfers::all(cx).to_vec();
        let count = all.len();
        let rows: Vec<_> = all
            .iter()
            .map(|transfer| self.transfer(transfer, shades, cx))
            .collect();
        let existing = all.iter();
        let existing = existing.filter(|one| matches!(one.state, TransferState::Exists { .. }));
        let existing: Vec<_> = existing.cloned().collect();
        let is_newer = |one: &Transfer| one.state == TransferState::Exists { is_newer: true };
        let for_all = (existing.len() > 1).then(|| {
            let act = |id: &'static str, label: &'static str| {
                button(id, label, shades)
                    .debug_selector(move || id.into())
                    .py(px(2.))
            };
            let skipped: Vec<_> = existing.iter().map(|one| one.id).collect();
            let older = existing.iter().any(is_newer).then(|| {
                let existing = existing.clone();
                act("transfers-replace-older", "Overwrite older").on_click(cx.listener(
                    move |this, _, _, cx| {
                        for old in existing.clone() {
                            if is_newer(&old) {
                                this.overwrite(old, cx);
                            } else {
                                transfers::dismiss(old.id, cx);
                            }
                        }
                        cx.notify();
                    },
                ))
            });
            div()
                .flex()
                .flex_none()
                .flex_wrap()
                .gap(px(8.))
                .child(
                    act("transfers-replace-all", "Overwrite all").on_click(cx.listener(
                        move |this, _, _, cx| {
                            for old in existing.clone() {
                                this.overwrite(old, cx);
                            }
                        },
                    )),
                )
                .children(older)
                .child(act("transfers-skip-all", "Skip all").on_click(cx.listener(
                    move |_, _, _, cx| {
                        for id in &skipped {
                            transfers::dismiss(*id, cx);
                        }
                        cx.notify();
                    },
                )))
        });
        let transfers = (count > 0).then(|| {
            div()
                .id("transfers")
                .debug_selector(|| "transfers".into())
                .flex()
                .flex_col()
                .flex_none()
                .max_h(px(220.))
                .overflow_y_scroll()
                .gap(px(10.))
                .px(px(14.))
                .py(px(10.))
                .border_t_1()
                .border_color(shades.border)
                .child(text(11., shades.muted, format!("Transfers · {count}")).flex_none())
                .children(for_all)
                .children(rows)
        });
        let local = self.local.as_ref().filter(|_| has_list);
        let local = local.map(|local| self.local_view(local, shades, cx));
        let lists = if local.is_some() { 2. } else { 1. };
        let remote = right_panel(WIDTH, shades)
            .debug_selector(|| "file-panel".into())
            .child(
                panel_header(shades).child(protocol).child(
                    text(11.5, shades.muted, self.host.name.clone())
                        .debug_selector(|| "files-host".into())
                        .min_w_0()
                        .truncate()
                        .ml_auto(),
                ),
            )
            .children(place.map(|place| {
                text(11.5, shades.muted, place)
                    .flex_none()
                    .px(px(14.))
                    .py(px(8.))
                    .truncate()
            }))
            .children(warning)
            .children(problem)
            .children(host_key)
            .children(asking)
            .children(connect)
            .children(tools)
            .children(copy_tools)
            .children(naming)
            .children(listing)
            .when(!has_list, |panel| panel.child(div().flex_1()))
            .children(transfers);
        div()
            .flex()
            .flex_1()
            .min_h_0()
            .w(px(WIDTH * lists))
            .children(local)
            .child(remote)
    }
}

/// Where downloads go unless the user says otherwise.
fn downloads() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    let downloads = home.join("Downloads");
    if downloads.is_dir() { downloads } else { home }
}

/// On Linux copied files arrive as text, with a full path or a `file://` address in each line.
fn copied_files(item: &ClipboardItem) -> Vec<PathBuf> {
    let files = item.entries().iter().filter_map(|entry| match entry {
        ClipboardEntry::ExternalPaths(files) => Some(files.paths()),
        _ => None,
    });
    let files: Vec<_> = files.flatten().cloned().collect();
    if !files.is_empty() {
        return files;
    }
    let text = item.text().unwrap_or_default();
    let path = |line: &str| match line.strip_prefix("file://") {
        Some(address) => percent_decode_str(address).decode_utf8_lossy().into_owned(),
        None => line.to_owned(),
    };
    let paths: Vec<_> = text.lines().map(|line| PathBuf::from(path(line))).collect();
    let are_there = paths.iter().all(|path| path.is_absolute() && path.exists());
    if are_there { paths } else { Vec::new() }
}

/// Whether `ssh` failed because the host does not offer SFTP, or has no program for it.
fn lacks_sftp(problem: &str) -> bool {
    problem.contains("subsystem request failed") || problem.contains("sftp-server")
}

/// Reads permissions like `644` or `0755`.
fn parse_mode(text: &str) -> Option<u32> {
    let is_mode = matches!(text.len(), 3 | 4) && text.bytes().all(|byte| byte.is_ascii_digit());
    u32::from_str_radix(text, 8).ok().filter(|_| is_mode)
}

/// Like `a (2).txt`.
fn free_name(name: &str, is_taken: impl Fn(&str) -> bool) -> String {
    let dot = name.rfind('.').filter(|dot| *dot > 0);
    let (stem, end) = name.split_at(dot.unwrap_or(name.len()));
    let names = (2_u64..).map(|number| format!("{stem} ({number}){end}"));
    let mut free = names.skip_while(|name| is_taken(name));
    free.next().unwrap_or_default()
}

fn join(dir: &str, name: &str) -> String {
    format!("{}/{name}", dir.trim_end_matches('/'))
}

/// `None` for the root.
fn parent(path: &str) -> Option<&str> {
    let (parent, name) = path.trim_end_matches('/').rsplit_once('/')?;
    (!name.is_empty()).then_some(if parent.is_empty() { "/" } else { parent })
}

/// How long ago, short enough for a column.
pub fn age(secs: u64) -> String {
    const DAY: u64 = 24 * 60 * 60;
    match secs {
        0..60 => "now".into(),
        60..3600 => format!("{}m", secs / 60),
        3600..DAY => format!("{}h", secs / 3600),
        _ if secs < 365 * DAY => format!("{}d", secs / DAY),
        _ => format!("{}y", secs / (365 * DAY)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_somebody_else_wrote_is_not_the_sent_one() {
        let file = |size, modified, is_link| RemoteFile {
            name: "a".into(),
            is_dir: false,
            is_link,
            size,
            modified,
            mode: None,
        };
        for (found, modified, expected) in [
            (file(5, Some(10), false), Some(10), true),
            (file(5, Some(11), false), Some(10), false),
            (file(6, Some(10), false), Some(10), false),
            (file(5, Some(11), false), None, true),
            (file(5, None, false), Some(10), true),
            (file(1, Some(11), true), Some(10), true),
        ] {
            assert_eq!(is_sent(&found, 5, modified), expected, "{found:?}");
        }
    }

    #[test]
    fn copies_stay_in_their_folder() {
        assert_eq!(local_name("a b.txt"), "a b.txt");
        assert_eq!(local_name(r"..\a"), ".._a");
        for bad in ["..", ".", ""] {
            assert_eq!(local_name(bad), "_", "{bad}");
        }
    }

    #[test]
    fn only_paths_of_files_can_be_pasted_as_text() {
        let dir = std::env::temp_dir();
        let copied = |text: String| copied_files(&ClipboardItem::new_string(text));
        let here = dir.display();
        assert_eq!(
            copied(format!("{here}\n{here}")),
            [dir.clone(), dir.clone()]
        );
        for wrong in [String::new(), "ls".into(), format!("{here}\nls")] {
            assert!(copied(wrong.clone()).is_empty(), "{wrong}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn addresses_of_files_can_be_pasted() {
        let file = std::env::temp_dir().join(format!("nt-paste {} 가", std::process::id()));
        fs::write(&file, "").unwrap();
        let path = file.to_str().unwrap();
        let address = path.replace(' ', "%20").replace('가', "%EA%B0%80");
        let text = format!("file://{address}\r\n{path}\r\n");
        let found = copied_files(&ClipboardItem::new_string(text));
        fs::remove_file(&file).unwrap();
        assert_eq!(found, [file.clone(), file]);
    }

    #[test]
    fn permissions_are_octal() {
        let modes = ["644", "0755", "4755"].map(parse_mode);
        assert_eq!(modes, [Some(0o644), Some(0o755), Some(0o4755)]);
        for text in ["", "64", "648", "+644", "rw-", "00644"] {
            assert_eq!(parse_mode(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_second_file_gets_a_free_name() {
        let taken = ["a (2).txt", "a (3).txt"];
        let name = |name| free_name(name, |name| taken.contains(&name));
        let names = ["a.txt", "b.tar.gz", ".env", "README"].map(name);
        let wanted = ["a (4).txt", "b.tar (2).gz", ".env (2)", "README (2)"];
        assert_eq!(names, wanted);
    }

    #[test]
    fn paths_of_hosts_have_slashes_everywhere() {
        assert_eq!(join("/", "a"), "/a");
        assert_eq!(join("/srv", "a"), "/srv/a");
        assert_eq!(parent("/srv/app"), Some("/srv"));
        assert_eq!(parent("/srv"), Some("/"));
        assert_eq!(parent("/"), None);
    }

    #[test]
    fn ages_are_short() {
        let ages = [59, 60, 3600, 86_400, 364 * 86_400, 800 * 86_400].map(age);
        assert_eq!(ages, ["now", "1m", "1h", "1d", "364d", "2y"]);
    }
}
