//! The File Panel for a host. The mux holds the connection and copies the files.

use crate::{
    chrome::{Shades, button, main_button, panel_header, right_panel, text},
    file_panel::{WIDTH, size_text},
    password,
    transfers::{self, Transfers},
};
use config::{Host, HostKind};
use futures::channel::oneshot;
use gpui::{
    AppContext, Context, Entity, ExternalPaths, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, MouseButton, ParentElement, PathPromptOptions, Render, Role,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
    relative,
};
use ipc::Client;
use mux_protocol::{
    Direction, FilesRequest, Listing, RemoteFile, RemoteId, Request, Response, Secret, Transfer,
    TransferId, TransferState,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use terminal_view::TextInput;

const HOME: &str = ".";
const FTP_PORT: u16 = 21;

pub struct RemoteFiles {
    client: Arc<Client>,
    host: Host,
    /// Speaks SFTP with the host.
    argv: Vec<String>,
    /// The directory to show first.
    start: String,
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
    /// Uploads that change what the listing shows once they are over.
    uploads: Vec<TransferId>,
    problem: Option<SharedString>,
}

enum Link {
    None,
    Connecting,
    Ready(RemoteId),
}

/// Asks for a name.
struct Naming {
    input: Entity<TextInput>,
    /// The full path of what gets the name. Without one, it is for a new directory.
    from: Option<String>,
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
            this.check_uploads(cx);
            cx.notify();
        })
        .detach();
        let cwd = cwd.and_then(Path::to_str).map(str::to_owned);
        Self {
            client,
            argv: host.sftp_argv(),
            start: cwd
                .or_else(|| host.directory.clone())
                .unwrap_or_else(|| HOME.into()),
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
            uploads: Vec::new(),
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
    pub fn set_argv(&mut self, argv: Vec<String>) {
        self.argv = argv;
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
        self.connect_with(request, cx);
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
        let cmd = self.argv.clone();
        self.connect_with(FilesRequest::Connect { cmd, env }, cx);
    }

    fn connect_with(&mut self, request: FilesRequest, cx: &mut Context<Self>) {
        self.link = Link::Connecting;
        self.problem = None;
        self.send(request, cx, |this, result, cx| match result {
            Ok(Response::Remote(remote)) => {
                this.link = Link::Ready(remote);
                let shown = this.listing.as_ref().map(|listing| listing.path.clone());
                let path = shown.unwrap_or_else(|| this.start.clone());
                this.list(path, true, cx);
            }
            Ok(_) => {}
            Err(problem) => {
                this.link = Link::None;
                this.fail(problem);
            }
        });
        cx.notify();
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
        let request = FilesRequest::Copy {
            remote,
            direction,
            local,
            path,
            replace,
        };
        self.send(request, cx, move |this, result, cx| match result {
            Ok(Response::Transfer(id)) if direction == Direction::Upload => {
                this.uploads.push(id);
                // It may be over already.
                this.check_uploads(cx);
            }
            Ok(_) => {}
            Err(problem) => this.fail(problem),
        });
    }

    fn check_uploads(&mut self, cx: &mut Context<Self>) {
        let all = transfers::all(cx);
        let mut is_new = false;
        self.uploads.retain(|id| {
            let transfer = all.iter().find(|transfer| transfer.id == *id);
            is_new |= transfer.is_some_and(|transfer| transfer.state == TransferState::Done);
            // The answer with the id can arrive before the first event about the transfer.
            transfer.is_none_or(|transfer| !transfer.state.is_over())
        });
        if is_new {
            self.refresh(cx);
        }
    }

    fn upload(&mut self, files: &[PathBuf], cx: &mut Context<Self>) {
        let (Link::Ready(remote), Some(listing)) = (&self.link, &self.listing) else {
            return;
        };
        let (remote, dir) = (*remote, listing.path.clone());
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

    fn choose_uploads(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Upload".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(chosen) = chosen.await else { return };
            let _ = this.update(cx, |this, cx| match chosen {
                Ok(files) => this.upload(&files.unwrap_or_default(), cx),
                Err(error) => {
                    this.fail(format!("{error:#}"));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn download(&mut self, cx: &mut Context<Self>) {
        let Link::Ready(remote) = self.link else {
            return;
        };
        let Some((file, path)) = self.selected().filter(|(file, _)| !file.is_dir) else {
            return;
        };
        let home = std::env::home_dir().unwrap_or_default();
        let downloads = home.join("Downloads");
        let dir = if downloads.is_dir() { downloads } else { home };
        let chosen = cx.prompt_for_new_path(&dir, Some(&file.name));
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

    fn ask_name(&mut self, rename: bool, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.selected().filter(|_| rename);
        let selected = selected.map(|(file, path)| (file.name.clone(), path));
        if rename && selected.is_none() {
            return;
        }
        let input = cx.new(|cx| TextInput::new("Name", cx));
        let from = selected.map(|(name, path)| {
            input.update(cx, |input, cx| input.set_text(name, cx));
            path
        });
        let old = self.naming.take().and_then(|naming| naming.previous);
        let previous = old.or_else(|| window.focused(cx));
        window.focus(&input.focus_handle(cx), cx);
        self.naming = Some(Naming {
            input,
            from,
            previous,
        });
        cx.notify();
    }

    fn end_naming(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(naming), Some(listing)) = (&self.naming, &self.listing) else {
            return;
        };
        if save {
            let name = naming.input.read(cx).text().to_owned();
            if name.is_empty() || name == "." || name == ".." || name.contains('/') {
                self.fail("Enter a name without a slash");
                cx.notify();
                return;
            }
            if let Link::Ready(remote) = self.link {
                let request = match naming.from.clone() {
                    Some(from) => FilesRequest::Rename {
                        remote,
                        to: join(parent(&from).unwrap_or("/"), &name),
                        from,
                    },
                    None => FilesRequest::CreateDir {
                        remote,
                        path: join(&listing.path, &name),
                    },
                };
                self.change(request, cx);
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

    fn tools(&self, shades: &Shades, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tool = |id: &'static str, label: &'static str| {
            button(id, label, shades)
                .debug_selector(move || id.into())
                .px(px(10.))
        };
        let selected = self.selected();
        let is_file = selected.as_ref().is_some_and(|(file, _)| !file.is_dir);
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
                    .on_click(cx.listener(|this, _, _, cx| this.choose_uploads(cx))),
            )
            .child(
                tool("files-folder", "+ Folder")
                    .on_click(cx.listener(|this, _, window, cx| this.ask_name(false, window, cx))),
            )
            .child(
                tool("files-refresh", "Refresh").on_click(cx.listener(|this, _, _, cx| {
                    this.problem = None;
                    this.refresh(cx);
                })),
            )
            .when(is_file, |tools| {
                tools.child(
                    tool("files-download", "↓ Download")
                        .on_click(cx.listener(|this, _, _, cx| this.download(cx))),
                )
            })
            .when(selected.is_some(), |tools| {
                tools
                    .child(tool("files-rename", "Rename").on_click(
                        cx.listener(|this, _, window, cx| this.ask_name(true, window, cx)),
                    ))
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
        let raised = shades.raised;
        let row = |index: usize, icon: &'static str, name: String, color| {
            div()
                .id(("remote-file", index))
                .role(Role::Button)
                .aria_label(name.clone())
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .h(px(26.))
                .px(px(14.))
                .cursor_pointer()
                .hover(move |row| row.bg(raised))
                .child(text(12.5, shades.muted, icon).flex_none().w(px(14.)))
                .child(text(12.5, color, name).flex_1().min_w_0().truncate())
        };
        let mut rows = Vec::new();
        if let Some(parent) = parent(&listing.path) {
            let parent = parent.to_owned();
            rows.push(
                row(0, "↰", "..".into(), shades.foreground)
                    .debug_selector(|| "remote-parent".into())
                    .on_click(cx.listener(move |this, _, _, cx| this.open(parent.clone(), cx))),
            );
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.unwrap_or_default().as_secs();
        for (index, file) in listing.files.iter().enumerate() {
            let color = match file {
                _ if file.is_link => shades.accent,
                _ if file.name.starts_with('.') => shades.muted,
                _ => shades.foreground,
            };
            let icon = if file.is_dir { "▸" } else { "·" };
            let size = (!file.is_dir).then(|| size_text(file.size));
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
            rows.push(
                row(index + 1, icon, name.clone(), color)
                    .debug_selector(move || selector)
                    .when(self.selected.as_ref() == Some(&name), |row| {
                        row.bg(raised).aria_selected(true)
                    })
                    .child(cell(60., size))
                    .child(cell(32., age))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if is_dir {
                            this.open(path.clone(), cx);
                        } else {
                            this.select(name.clone(), cx);
                        }
                    }))
                    // A click opens a directory, so this is how to rename or delete one.
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, _, _, cx| this.select(right_name.clone(), cx)),
                    ),
            );
        }
        let more = (listing.more > 0).then(|| format!("{} more files", listing.more));
        let hint = "Drop files here to upload. Right-click to select a folder.";
        div()
            .id("remote-files")
            .debug_selector(|| "remote-files".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .drag_over::<ExternalPaths>(move |list, _, _, _| list.bg(raised))
            .on_drop(cx.listener(|this, files: &ExternalPaths, _, cx| {
                this.upload(files.paths(), cx);
            }))
            .children(rows)
            .children(more.map(|more| text(11.5, shades.muted, more).px(px(14.)).py(px(8.))))
            .child(
                text(11., shades.dim, hint)
                    .whitespace_normal()
                    .px(px(14.))
                    .py(px(10.)),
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
            TransferState::Exists => ("Already there".into(), shades.yellow),
            TransferState::Cancelled => ("Cancelled".into(), shades.muted),
            TransferState::Failed { .. } => ("Failed".into(), shades.red),
        };
        let act = |id: String, label: &'static str| {
            let selector = id.clone();
            button(SharedString::from(id), label, shades)
                .debug_selector(move || selector)
                .py(px(2.))
        };
        let end = if transfer.state.is_over() {
            let label = match transfer.state {
                TransferState::Exists => "Skip",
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
        let replace = (transfer.state == TransferState::Exists).then(|| {
            let old = transfer.clone();
            act(format!("transfer-replace-{id}"), "Overwrite").on_click(cx.listener(
                move |this, _, _, cx| {
                    let old = old.clone();
                    transfers::dismiss(old.id, cx);
                    this.copy(old.remote, old.direction, old.local, old.path, true, cx);
                },
            ))
        });
        let reason = match &transfer.state {
            TransferState::Failed { reason } => Some(reason.clone()),
            _ => None,
        };
        let bar = (transfer.state == TransferState::Running).then(|| {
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
                    .children(replace)
                    .child(end),
            )
            .children(bar)
            .children(reason.map(|reason| text(11.5, shades.muted, reason).whitespace_normal()))
    }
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
        let connect = match self.link {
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
        let input_box = |name: &'static str| {
            div()
                .debug_selector(move || name.into())
                .flex_none()
                .h(px(30.))
                .mx(px(14.))
                .my(px(8.))
                .px(px(8.))
                .rounded(px(6.))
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
        let listing = self.listing.as_ref().filter(|_| has_list);
        let listing = listing.map(|listing| self.list_view(listing, shades, cx));
        let all = transfers::all(cx).to_vec();
        let count = all.len();
        let rows: Vec<_> = all
            .iter()
            .map(|transfer| self.transfer(transfer, shades, cx))
            .collect();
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
                .children(rows)
        });
        right_panel(WIDTH, shades)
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
            .children(asking)
            .children(connect)
            .children(tools)
            .children(naming)
            .children(listing)
            .when(!has_list, |panel| panel.child(div().flex_1()))
            .children(transfers)
    }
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
fn age(secs: u64) -> String {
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
