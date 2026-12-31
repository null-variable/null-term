//! Asks where to log in to Teleport, and whether to do so in the browser or in the terminal.

use crate::{
    chrome::{Shades, button, dialog, field, main_button, over_window, text},
    teleport::{AskSignOn, LoginOptions, SignOn, clean_proxy, clean_user},
};
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Task, Window, div, prelude::FluentBuilder, px,
};
use terminal_view::TextInput;

pub enum TeleportFormEvent {
    LogIn(LoginOptions),
    Close,
}

pub struct TeleportForm {
    proxy: Entity<TextInput>,
    user: Entity<TextInput>,
    problem: Option<SharedString>,
    /// The last proxy that turned out to have no single sign-on.
    without_browser: Option<String>,
    /// Asks the cluster what it offers.
    asking: Option<Task<()>>,
}

impl EventEmitter<TeleportFormEvent> for TeleportForm {}

impl TeleportForm {
    /// `proxy` and `user` are those of the last login.
    pub fn new(proxy: Option<String>, user: Option<String>, cx: &mut Context<Self>) -> Self {
        let mut input = |hint: &'static str, text: Option<String>| {
            let input = cx.new(|cx| {
                let mut input = TextInput::new(hint, cx);
                input.set_text(text.unwrap_or_default(), cx);
                input
            });
            // What the cluster offers depends on the address.
            cx.observe(&input, |_, _, cx| cx.notify()).detach();
            input
        };
        Self {
            proxy: input("teleport.example.com", proxy),
            user: input("Same as on this computer", user),
            problem: None,
            without_browser: None,
            asking: None,
        }
    }

    fn has_no_browser(&self, cx: &App) -> bool {
        let proxy = clean_proxy(self.proxy.read(cx).text());
        proxy.is_some() && proxy == self.without_browser
    }

    /// `None` if something is wrong, which the user then reads.
    fn options(&mut self, cx: &mut Context<Self>) -> Option<LoginOptions> {
        let proxy = clean_proxy(self.proxy.read(cx).text());
        let user = clean_user(self.user.read(cx).text());
        self.problem = match (&proxy, &user) {
            (None, _) => Some("Enter the address of your Teleport cluster".into()),
            (_, Err(_)) => Some("Enter the name of your Teleport user".into()),
            _ => None,
        };
        cx.notify();
        Some(LoginOptions {
            proxy: proxy?,
            user: user.ok()?,
            ..LoginOptions::default()
        })
    }

    fn use_terminal(&mut self, cx: &mut Context<Self>) {
        if let Some(mut options) = self.options(cx) {
            options.auth = Some("local".into());
            cx.emit(TeleportFormEvent::LogIn(options));
        }
    }

    /// Without a single sign-on, `tsh` would ask for a password in the terminal instead.
    fn open_browser(&mut self, cx: &mut Context<Self>) {
        if self.asking.is_some() {
            return;
        }
        let Some(mut options) = self.options(cx) else {
            return;
        };
        let Some(AskSignOn(ask)) = cx.try_global::<AskSignOn>().copied() else {
            cx.emit(TeleportFormEvent::LogIn(options));
            return;
        };
        let proxy = options.proxy.clone();
        let answer = cx.background_executor().spawn(async move { ask(&proxy) });
        self.asking = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.asking = None;
                cx.notify();
                match answer {
                    Ok(SignOn::Missing) => {
                        this.without_browser = Some(options.proxy);
                        return;
                    }
                    Ok(SignOn::Named(name)) => options.auth = Some(name),
                    Ok(SignOn::Preferred) => {}
                    // `tsh` tells what is wrong, or gets there in a way of its own.
                    Err(error) => eprintln!("could not ask how to log in: {error:#}"),
                }
                cx.emit(TeleportFormEvent::LogIn(options));
            });
        }));
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(TeleportFormEvent::Close),
            "enter" if self.has_no_browser(cx) => self.use_terminal(cx),
            "enter" => self.open_browser(cx),
            "tab" | "up" | "down" => {
                let proxy = self.proxy.focus_handle(cx);
                let next = match proxy.is_focused(window) {
                    true => self.user.focus_handle(cx),
                    false => proxy,
                };
                window.focus(&next, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Focusable for TeleportForm {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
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
        let has_no_browser = self.has_no_browser(cx);
        let help = match has_no_browser {
            true => {
                "This cluster has no single sign-on, so tsh cannot log in with the browser. \
                 Use Terminal asks for the password of your Teleport user in a new tab."
            }
            false => {
                "Open Browser uses the single sign-on of the cluster. Use Terminal asks for the \
                 password of your Teleport user in a new tab."
            }
        };
        let help = text(12., shades.muted, help)
            .when(has_no_browser, |help| {
                help.text_color(shades.yellow)
                    .debug_selector(|| "teleport-form-no-browser".into())
            })
            .whitespace_normal();
        let terminal = match has_no_browser {
            true => main_button("teleport-form-terminal", "Use Terminal", &shades),
            false => button("teleport-form-terminal", "Use Terminal", &shades),
        };
        let browser = (!has_no_browser).then(|| {
            let label = match self.asking {
                Some(_) => "Checking…",
                None => "Open Browser",
            };
            main_button("teleport-form-browser", label, &shades)
                .debug_selector(|| "teleport-form-browser".into())
                .on_click(cx.listener(|this, _, _, cx| this.open_browser(cx)))
        });
        let form = dialog("teleport-form", &shades)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(text(14., shades.foreground, "Log In to Teleport"))
            .child(field("Address", self.proxy.clone(), &shades))
            .child(field("User", self.user.clone(), &shades))
            .child(help)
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
                        terminal
                            .debug_selector(|| "teleport-form-terminal".into())
                            .on_click(cx.listener(|this, _, _, cx| this.use_terminal(cx))),
                    )
                    .children(browser),
            );
        over_window(form)
    }
}
