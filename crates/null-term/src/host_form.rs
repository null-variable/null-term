//! Asks for an SSH or FTP connection to save in the settings.

use crate::{
    chrome::{RADIUS, Shades, button, dialog, field, main_button, over_window, text},
    key_file, password, settings,
    workspace::short_path,
};
use config::{Host, HostKind};
use gpui::{
    AppContext, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, Role, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use terminal_view::TextInput;

pub enum HostFormEvent {
    /// The host is saved, and the user wants to use it now.
    Connect(Box<Host>),
    Close,
}

const LABELS: [&str; 4] = ["Host", "Port", "Name", "Private key"];
const HINTS: [&str; 4] = [
    "user@example.com",
    "Default",
    "Same as the host",
    "~/.ssh/id_ed25519",
];

const KEYCHAIN: &str = if cfg!(target_os = "macos") {
    "Keychain"
} else if cfg!(windows) {
    "Credential Manager"
} else {
    "the system keyring"
};

pub struct HostForm {
    /// In the order of `LABELS`.
    inputs: [Entity<TextInput>; 4],
    kind: HostKind,
    /// Whether FTP goes without encryption.
    plain_ftp: bool,
    /// Or the passphrase of the private key. Only there while `save_password` is on.
    password: Entity<TextInput>,
    save_password: bool,
    /// While the keychain is at work.
    saving: bool,
    /// The host to change, as it was. Without one, this makes a new one.
    old: Option<Host>,
    /// Whether the next click on the button deletes the host.
    deleting: bool,
    problem: Option<SharedString>,
}

impl EventEmitter<HostFormEvent> for HostForm {}

impl HostForm {
    pub fn new(old: Option<Host>, cx: &mut Context<Self>) -> Self {
        let texts = old.as_ref().map_or_else(Default::default, |host| {
            [
                host.target.clone().unwrap_or_else(|| host.name.clone()),
                host.port.map(|port| port.to_string()).unwrap_or_default(),
                host.name.clone(),
                host.identity_file.clone().unwrap_or_default(),
            ]
        });
        let inputs = HINTS.map(|hint| cx.new(|cx| TextInput::new(hint, cx)));
        for (input, text) in inputs.iter().zip(texts) {
            input.update(cx, |input, cx| input.set_text(text, cx));
        }
        let save_password = old.as_ref().is_some_and(Host::uses_saved_password);
        let hint = if save_password {
            "Saved. Type to replace it"
        } else {
            "Type it to save it"
        };
        Self {
            inputs,
            kind: old.as_ref().map(|host| host.kind).unwrap_or_default(),
            plain_ftp: old.as_ref().is_some_and(|host| host.allow_plain_ftp),
            password: cx.new(|cx| TextInput::new(hint, cx).masked()),
            save_password,
            saving: false,
            old,
            deleting: false,
            problem: None,
        }
    }

    fn host(&self, cx: &Context<Self>) -> Result<Host, String> {
        let [target, port, name, key] = self
            .inputs
            .each_ref()
            .map(|input| input.read(cx).text().trim().to_owned());
        if target.is_empty() {
            return Err("Enter a host to connect to".into());
        }
        let port = match port.as_str() {
            "" => None,
            port => Some(
                port.parse()
                    .map_err(|_| "The port must be a number from 1 to 65535")?,
            ),
        };
        let name = if name.is_empty() {
            target.clone()
        } else {
            name
        };
        // Keeps what the form does not show.
        let mut host = self
            .old
            .clone()
            .unwrap_or_else(|| Host::named(name.clone()));
        host.name = name;
        host.target = (host.name != target).then_some(target);
        host.port = port;
        let is_ftp = self.kind == HostKind::Ftp;
        host.kind = self.kind;
        host.allow_plain_ftp = is_ftp && self.plain_ftp;
        host.identity_file = (!is_ftp && !key.is_empty()).then_some(key);
        host.command = host.command.filter(|_| !is_ftp);
        if is_ftp {
            host.forwards.clear();
        }
        host.save_password = self.save_password && !host.danger;
        let is_kept = (self.old.as_ref())
            .is_some_and(|old| old.uses_saved_password() && old.address() == host.address());
        if host.save_password && !is_kept && self.password.read(cx).text().is_empty() {
            return Err(format!("Enter the {} to save", self.secret(cx)));
        }
        Ok(host)
    }

    fn save(&mut self, connect: bool, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        let saved = self.host(cx).and_then(|host| {
            let replaced = self.old.as_ref().map(|host| host.name.as_str());
            settings::save_host(&host, replaced, cx)?;
            Ok(host)
        });
        let host = match saved {
            Ok(host) => host,
            Err(problem) => {
                self.problem = Some(problem.into());
                cx.notify();
                return;
            }
        };
        if let Some(old) = self.old.replace(host.clone()) {
            forget_password(old, cx);
        }
        let password = self.password.read(cx).text().to_owned();
        if !host.save_password || password.is_empty() {
            self.finish(host, connect, cx);
            return;
        }
        self.saving = true;
        self.problem = None;
        cx.notify();
        let to = host.clone();
        let saving = cx
            .background_executor()
            .spawn(async move { password::save(&to, &password) });
        cx.spawn(async move |this, cx| {
            let result = saving.await;
            let _ = this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(()) => this.finish(host, connect, cx),
                    Err(error) => this.password_failed(host, &error, cx),
                }
            });
        })
        .detach();
    }

    fn finish(&mut self, host: Host, connect: bool, cx: &mut Context<Self>) {
        cx.emit(if connect {
            HostFormEvent::Connect(Box::new(host))
        } else {
            HostFormEvent::Close
        });
    }

    /// The host stays saved, but without a password.
    fn password_failed(&mut self, mut host: Host, error: &anyhow::Error, cx: &mut Context<Self>) {
        host.save_password = false;
        let name = host.name.clone();
        let result = settings::save_host(&host, Some(&name), cx);
        self.old = Some(host);
        let problem = match result {
            Ok(()) => format!("Could not save the password: {error:#}"),
            Err(problem) => problem,
        };
        self.problem = Some(problem.into());
        cx.notify();
    }

    /// Asks once more before it does.
    fn delete(&mut self, cx: &mut Context<Self>) {
        let Some(host) = &self.old else {
            return;
        };
        if !self.deleting {
            self.deleting = true;
        } else {
            match settings::remove_host(&host.name, cx) {
                Ok(()) => {
                    forget_password(host.clone(), cx);
                    cx.emit(HostFormEvent::Close);
                }
                Err(problem) => self.problem = Some(problem.into()),
            }
        }
        cx.notify();
    }

    /// What the user can save: a private key has a passphrase.
    fn secret(&self, cx: &Context<Self>) -> &'static str {
        let has_key = !self.inputs[3].read(cx).text().trim().is_empty();
        if self.kind == HostKind::Ssh && has_key {
            "passphrase"
        } else {
            "password"
        }
    }

    fn choose_key(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let chosen = key_file::choose(cx).await;
            let _ = this.update(cx, |this, cx| {
                match chosen {
                    Ok(Some(file)) => {
                        // `ssh` on Windows knows no `~` before a backslash.
                        let file = if cfg!(windows) {
                            file.display().to_string()
                        } else {
                            short_path(&file)
                        };
                        this.inputs[3].update(cx, |input, cx| input.set_text(file, cx));
                        this.problem = None;
                    }
                    Ok(None) => return,
                    Err(problem) => this.problem = Some(problem.into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// FTP has no private key.
    fn shown(&self) -> &[Entity<TextInput>] {
        match self.kind {
            HostKind::Ssh => &self.inputs,
            HostKind::Ftp => &self.inputs[..3],
        }
    }

    /// Wraps around at both ends.
    fn step(&self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let password = self.save_password.then_some(&self.password);
        let inputs: Vec<_> = self.shown().iter().chain(password).collect();
        let current = inputs
            .iter()
            .position(|input| input.focus_handle(cx).is_focused(window));
        let next = current.unwrap_or(0) as isize + step;
        let next = next.rem_euclid(inputs.len() as isize) as usize;
        window.focus(&inputs[next].focus_handle(cx), cx);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(HostFormEvent::Close),
            "enter" => self.save(true, cx),
            "tab" if event.keystroke.modifiers.shift => self.step(-1, window, cx),
            "up" => self.step(-1, window, cx),
            "tab" | "down" => self.step(1, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

/// Removes the password from the keychain, unless a host in the settings still uses it.
fn forget_password(host: Host, cx: &mut Context<HostForm>) {
    let is_used = |other: &Host| other.uses_saved_password() && other.address() == host.address();
    if !host.uses_saved_password() || settings::hosts(cx).iter().any(is_used) {
        return;
    }
    let deleting = async move {
        if let Err(error) = password::delete(&host) {
            eprintln!("could not delete the password of {}: {error:#}", host.name);
        }
    };
    cx.background_executor().spawn(deleting).detach();
}

fn check_box(
    id: &'static str,
    label: impl Into<SharedString>,
    on: bool,
    shades: &Shades,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .role(Role::CheckBox)
        .aria_label(label.clone())
        .aria_toggled(on.into())
        .debug_selector(move || id.into())
        .flex()
        .items_center()
        .gap(px(8.))
        .cursor_pointer()
        .child(
            text(11., shades.accent, if on { "✓" } else { "" })
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(16.))
                .rounded(px(RADIUS))
                .border_1()
                .border_color(shades.border)
                .bg(shades.background),
        )
        .child(text(12.5, shades.foreground, label))
}

impl Focusable for HostForm {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.inputs[0].focus_handle(cx)
    }
}

impl Render for HostForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        let has_passphrase = self.secret(cx) == "passphrase";
        let label = if has_passphrase {
            &"Passphrase"
        } else {
            &"Password"
        };
        let password = self.save_password.then_some((label, &self.password));
        let fields = LABELS.iter().zip(self.shown()).chain(password);
        let fields = fields.map(|(label, input)| {
            let browse = (*input == self.inputs[3]).then(|| {
                button("host-key-file", "Browse…", &shades)
                    .debug_selector(|| "host-key-file".into())
                    .on_click(cx.listener(|this, _, _, cx| this.choose_key(cx)))
            });
            field(label, input.clone(), &shades).children(browse)
        });
        let fields: Vec<_> = fields.collect();
        let is_dangerous = self.old.as_ref().is_some_and(|host| host.danger);
        let is_ftp = self.kind == HostKind::Ftp;
        let kind = |id: &'static str, label: &'static str, kind: HostKind| {
            let button = if self.kind == kind {
                main_button(id, label, &shades)
            } else {
                button(id, label, &shades)
            };
            button
                .debug_selector(move || id.into())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.kind = kind;
                    window.focus(&this.inputs[0].focus_handle(cx), cx);
                    cx.notify();
                }))
        };
        let kinds = div()
            .flex()
            .gap(px(8.))
            .child(kind("host-ssh", "SSH", HostKind::Ssh))
            .child(kind("host-ftp", "FTP", HostKind::Ftp));
        let plain_ftp = is_ftp.then(|| {
            check_box(
                "host-plain-ftp",
                "Connect without encryption",
                self.plain_ftp,
                &shades,
            )
            .on_click(cx.listener(|this, _, _, cx| {
                this.plain_ftp = !this.plain_ftp;
                cx.notify();
            }))
        });
        let plain_note = (is_ftp && self.plain_ftp).then(|| {
            let note = "Everybody on the way can read the password and the files.";
            text(11.5, shades.yellow, note)
        });
        let save_password = (!is_dangerous).then(|| {
            check_box(
                "host-save-password",
                format!("Save {} in {KEYCHAIN}", self.secret(cx)),
                self.save_password,
                &shades,
            )
            .on_click(cx.listener(|this, _, window, cx| {
                this.save_password = !this.save_password;
                let input = if this.save_password {
                    &this.password
                } else {
                    &this.inputs[0]
                };
                window.focus(&input.focus_handle(cx), cx);
                cx.notify();
            }))
        });
        let note = if is_dangerous && is_ftp {
            "Passwords of dangerous hosts are not saved."
        } else if is_dangerous {
            "Passwords of dangerous hosts are not saved. An SSH key is safer."
        } else if self.saving {
            "Saving the password…"
        } else if is_ftp && self.save_password {
            "Only this server gets it, when you connect."
        } else if is_ftp {
            "The file panel asks for the password and does not save it."
        } else if self.save_password && has_passphrase {
            "Only ssh gets it, to unlock the key. The server never does."
        } else if has_passphrase {
            "If the key has a passphrase, the terminal asks for it."
        } else if self.save_password {
            "Only ssh gets it, when this host asks. An SSH key is safer."
        } else {
            "A password is asked for in the terminal and not saved."
        };
        let title = match self.old {
            Some(_) => "Edit Connection",
            None => "New Connection",
        };
        // One in `~/.ssh/config` is not for null-term to delete.
        let is_saved = (self.old.as_ref()).is_some_and(|host| settings::has_host(&host.name, cx));
        let delete = is_saved.then(|| {
            let label = if self.deleting {
                "Really Delete"
            } else {
                "Delete"
            };
            button("host-delete", label, &shades)
                .debug_selector(|| "host-delete".into())
                .text_color(shades.red)
                .mr_auto()
                .on_click(cx.listener(|this, _, _, cx| this.delete(cx)))
        });
        let problem = self.problem.clone();
        let problem = problem.map(|problem| text(12., shades.red, problem));
        let form = dialog("host-form", &shades)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(text(14., shades.foreground, title))
            .child(kinds)
            .children(fields)
            .children(plain_ftp)
            .children(plain_note)
            .children(save_password)
            .child(text(11.5, shades.muted, note))
            .children(problem)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .children(delete)
                    .child(
                        button("host-cancel", "Cancel", &shades)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(HostFormEvent::Close))),
                    )
                    .child(
                        button("host-save", "Save", &shades)
                            .debug_selector(|| "host-save".into())
                            .on_click(cx.listener(|this, _, _, cx| this.save(false, cx))),
                    )
                    .child(
                        main_button("host-connect", "Save and Connect", &shades)
                            .on_click(cx.listener(|this, _, _, cx| this.save(true, cx))),
                    ),
            );
        over_window(form)
    }
}
