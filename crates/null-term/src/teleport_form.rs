//! Asks where to log in to Teleport, and whether to do so in the browser or in the terminal.

use crate::{
    chrome::{Shades, button, dialog, field, main_button, over_window, text},
    teleport::{Way, clean_proxy},
};
use gpui::{
    AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px,
};
use terminal_view::TextInput;

pub enum TeleportFormEvent {
    LogIn { proxy: String, way: Way },
    Close,
}

pub struct TeleportForm {
    proxy: Entity<TextInput>,
    problem: Option<SharedString>,
}

impl EventEmitter<TeleportFormEvent> for TeleportForm {}

impl TeleportForm {
    /// `proxy` is the one of the last login.
    pub fn new(proxy: Option<String>, cx: &mut Context<Self>) -> Self {
        Self {
            proxy: cx.new(|cx| {
                let mut input = TextInput::new("teleport.example.com", cx);
                input.set_text(proxy.unwrap_or_default(), cx);
                input
            }),
            problem: None,
        }
    }

    fn log_in(&mut self, way: Way, cx: &mut Context<Self>) {
        match clean_proxy(self.proxy.read(cx).text()) {
            Some(proxy) => cx.emit(TeleportFormEvent::LogIn { proxy, way }),
            None => {
                self.problem = Some("Enter the address of your Teleport cluster".into());
                cx.notify();
            }
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(TeleportFormEvent::Close),
            "enter" => self.log_in(Way::Browser, cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Focusable for TeleportForm {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.proxy.focus_handle(cx)
    }
}

impl Render for TeleportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        let problem = self.problem.clone().map(|problem| {
            text(12., shades.red, problem)
                .debug_selector(|| "teleport-form-problem".into())
                .whitespace_normal()
        });
        let way = |name: &'static str, help: &'static str| {
            div()
                .flex()
                .gap(px(10.))
                .child(text(12., shades.foreground, name).flex_none().w(px(90.)))
                .child(
                    text(12., shades.muted, help)
                        .flex_1()
                        .min_w_0()
                        .whitespace_normal(),
                )
        };
        let form = dialog("teleport-form", &shades)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(text(14., shades.foreground, "Log In to Teleport"))
            .child(field("Address", self.proxy.clone(), &shades))
            .child(way(
                "Browser",
                "Opens the website of your single sign-on. A cluster without one asks for the \
                 password in a new tab instead.",
            ))
            .child(way(
                "Terminal",
                "Asks for the user name and password of a Teleport account in a new tab.",
            ))
            .children(problem)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button("teleport-form-cancel", "Cancel", &shades)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(TeleportFormEvent::Close))),
                    )
                    .child(
                        button("teleport-form-terminal", "Use Terminal", &shades)
                            .debug_selector(|| "teleport-form-terminal".into())
                            .on_click(cx.listener(|this, _, _, cx| this.log_in(Way::Terminal, cx))),
                    )
                    .child(
                        main_button("teleport-form-browser", "Open Browser", &shades)
                            .debug_selector(|| "teleport-form-browser".into())
                            .on_click(cx.listener(|this, _, _, cx| this.log_in(Way::Browser, cx))),
                    ),
            );
        over_window(form)
    }
}
