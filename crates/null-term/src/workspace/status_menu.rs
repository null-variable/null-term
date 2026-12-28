//! The menus of the status bar, which change one session or the user's settings.

use super::{Workspace, bars::STATUS_BAR_HEIGHT};
use crate::{
    chrome::{FLOATING_RADIUS, Shades, aside, button, main_button, section, side_item},
    settings,
};
use gpui::{
    Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};
use mux_protocol::Request;

/// By their standard names.
const ENCODINGS: [&str; 9] = [
    "UTF-8",
    "EUC-KR",
    "Shift_JIS",
    "EUC-JP",
    "gb18030",
    "Big5",
    "windows-1252",
    "windows-1251",
    "KOI8-R",
];
const TEXT_SIZES: [f32; 9] = [10., 11., 12., 13., 14., 16., 18., 20., 24.];

#[derive(Clone, Copy, PartialEq)]
pub enum Menu {
    Encoding,
    TextSize,
}

pub struct OpenMenu {
    menu: Menu,
    focus: FocusHandle,
    /// Whether a choice goes to the settings instead of only the focused session.
    for_all: bool,
}

#[derive(Clone, Copy)]
enum Choice {
    Encoding(&'static str),
    TextSize(f32),
}

impl Workspace {
    pub(super) fn open_menu(&mut self, menu: Menu, window: &mut Window, cx: &mut Context<Self>) {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.menu = Some(OpenMenu {
            menu,
            focus,
            for_all: false,
        });
        cx.notify();
    }

    fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.show_active(window, cx);
    }

    /// What the focused session uses now.
    pub(super) fn encoding(&self, cx: &Context<Self>) -> String {
        let pane = self.focused_pane().and_then(|pane| self.panes.get(&pane));
        let own = pane.and_then(|pane| pane.program.encoding.clone());
        own.unwrap_or_else(|| settings::encoding(cx))
    }

    pub(super) fn text_size(&self, cx: &Context<Self>) -> Option<f32> {
        let pane = self.panes.get(&self.focused_pane()?)?;
        Some(pane.view.read(cx).font_size())
    }

    fn choose(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let for_all = self.menu.as_ref().is_some_and(|menu| menu.for_all);
        let is_saved = for_all
            && match choice {
                Choice::Encoding(name) => settings::save_encoding(name, cx),
                Choice::TextSize(size) => settings::save_font_size(size, cx),
            };
        // The session follows the settings again once they have the choice.
        if let Some(pane) = self.focused_pane().filter(|_| is_saved || !for_all) {
            match choice {
                Choice::Encoding(name) => {
                    let encoding = (!for_all).then(|| name.to_owned());
                    let request = Request::SetEncoding { pane, encoding };
                    self.client.request(request, |result| {
                        if let Err(error) = result {
                            eprintln!("could not change the encoding: {error}");
                        }
                    });
                }
                Choice::TextSize(size) => {
                    if let Some(pane) = self.panes.get(&pane) {
                        let size = (!for_all).then_some(size);
                        pane.view
                            .update(cx, |view, cx| view.set_font_size(size, cx));
                    }
                }
            }
        }
        self.close_menu(window, cx);
    }

    pub(super) fn status_menu(
        &self,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let OpenMenu {
            menu,
            focus,
            for_all,
        } = self.menu.as_ref()?;
        let (title, choices): (_, Vec<(SharedString, bool, Choice)>) = match menu {
            Menu::Encoding => {
                let current = self.encoding(cx);
                let choices = ENCODINGS
                    .map(|name| (name.into(), name == current, Choice::Encoding(name)))
                    .into();
                ("Encoding", choices)
            }
            Menu::TextSize => {
                let current = self.text_size(cx);
                let choices = TEXT_SIZES
                    .map(|size| {
                        let label = format!("{size} px").into();
                        (label, current == Some(size), Choice::TextSize(size))
                    })
                    .into();
                ("Text Size", choices)
            }
        };
        let choices = choices
            .into_iter()
            .map(|(label, is_current, choice)| {
                let selector = format!("choice-{label}");
                side_item(selector.clone(), label.clone(), is_current, false, shades)
                    .debug_selector(move || selector)
                    .child(label)
                    .children(is_current.then(|| aside("✓", shades.accent)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.choose(choice, window, cx);
                    }))
            })
            .collect::<Vec<_>>();
        let scope = |id: &'static str, label, all: bool| {
            let scope = if all == *for_all {
                main_button(id, label, shades)
            } else {
                button(id, label, shades)
            };
            scope
                .debug_selector(move || id.into())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(menu) = &mut this.menu {
                        menu.for_all = all;
                        cx.notify();
                    }
                }))
        };
        let panel = div()
            .debug_selector(|| "status-menu".into())
            .w(px(250.))
            .flex()
            .flex_col()
            .pb(px(6.))
            .rounded(px(FLOATING_RADIUS))
            .border_1()
            .border_color(shades.border)
            .bg(shades.panel)
            .shadow_lg()
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .child(section(title, shades))
            .child(
                div()
                    .flex()
                    .gap(px(6.))
                    .px(px(16.))
                    .pb(px(8.))
                    .child(scope("menu-session", "This Session", false))
                    .child(scope("menu-all", "All Sessions", true)),
            )
            .children(choices);
        // Covers the window, so that a click outside only closes the menu.
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .track_focus(focus)
                .flex()
                .items_end()
                .justify_end()
                .pr(px(14.))
                .pb(px(STATUS_BAR_HEIGHT + 6.))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.close_menu(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .on_any_mouse_down(cx.listener(|this, _, window, cx| this.close_menu(window, cx)))
                .child(panel),
        )
    }
}
