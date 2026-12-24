//! Asks for an SSH connection to save in the settings.

use crate::{
    chrome::{Shades, button, main_button, text},
    settings,
};
use config::Host;
use gpui::{
    AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px, relative,
};
use terminal_view::TextInput;

pub enum HostFormEvent {
    /// The host is saved, and the user wants to use it now.
    Connect(Host),
    Close,
}

const LABELS: [&str; 4] = ["Host", "Port", "Name", "Private key"];
const HINTS: [&str; 4] = [
    "user@example.com",
    "22",
    "Same as the host",
    "~/.ssh/id_ed25519",
];

pub struct HostForm {
    /// In the order of `LABELS`.
    inputs: [Entity<TextInput>; 4],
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
        Self {
            inputs,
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
        host.identity_file = (!key.is_empty()).then_some(key);
        Ok(host)
    }

    fn save(&mut self, connect: bool, cx: &mut Context<Self>) {
        let saved = self.host(cx).and_then(|host| {
            let replaced = self.old.as_ref().map(|host| host.name.as_str());
            settings::save_host(&host, replaced, cx)?;
            Ok(host)
        });
        match saved {
            Ok(host) if connect => cx.emit(HostFormEvent::Connect(host)),
            Ok(_) => cx.emit(HostFormEvent::Close),
            Err(problem) => {
                self.problem = Some(problem.into());
                cx.notify();
            }
        }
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
                Ok(()) => cx.emit(HostFormEvent::Close),
                Err(problem) => self.problem = Some(problem.into()),
            }
        }
        cx.notify();
    }

    /// Wraps around at both ends.
    fn step(&self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let mut inputs = self.inputs.iter();
        let current = inputs.position(|input| input.focus_handle(cx).is_focused(window));
        let next = current.unwrap_or(0) as isize + step;
        let next = next.rem_euclid(self.inputs.len() as isize) as usize;
        window.focus(&self.inputs[next].focus_handle(cx), cx);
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

impl Focusable for HostForm {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.inputs[0].focus_handle(cx)
    }
}

impl Render for HostForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        let fields = LABELS.iter().zip(&self.inputs).map(|(label, input)| {
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(text(12.5, shades.muted, *label).flex_none().w(px(90.)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(px(10.))
                        .py(px(6.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(shades.border)
                        .bg(shades.background)
                        .child(div().h(px(20.)).child(input.clone())),
                )
        });
        let title = match self.old {
            Some(_) => "Edit SSH Connection",
            None => "New SSH Connection",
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
        let form = div()
            .debug_selector(|| "host-form".into())
            .w(px(480.))
            .max_w(relative(0.95))
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(16.))
            .rounded(px(10.))
            .border_1()
            .border_color(shades.border)
            .bg(shades.panel)
            .shadow_2xl()
            .text_color(shades.foreground)
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .on_key_down(cx.listener(Self::on_key_down))
            .child(text(14., shades.foreground, title))
            .children(fields)
            .child(text(
                11.5,
                shades.muted,
                "A password is asked for in the terminal and never saved.",
            ))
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
        // Covers the window. A click outside does not close it, to keep what is typed.
        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .occlude()
            .flex()
            .flex_col()
            .items_center()
            .pt(px(80.))
            .child(form)
    }
}
