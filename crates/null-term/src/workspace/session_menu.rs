//! What a right click on a session offers, and the dialog for its name.

use super::Workspace;
use crate::chrome::{
    FLOATING_RADIUS, Shades, button, dialog, field, main_button, over_window, side_item, text,
};
use gpui::{
    AppContext, Context, Div, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Pixels, Point, StatefulInteractiveElement, Styled, Window,
    anchored, div, px,
};
use mux_protocol::{Request, TabId};
use terminal_view::TextInput;

pub struct SessionMenu {
    tab: TabId,
    position: Point<Pixels>,
    focus: FocusHandle,
}

pub struct Renaming {
    tab: TabId,
    input: Entity<TextInput>,
}

impl Workspace {
    pub(super) fn open_session_menu(
        &mut self,
        tab: TabId,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.session_menu = Some(SessionMenu {
            tab,
            position,
            focus,
        });
        cx.notify();
    }

    fn close_session_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session_menu = None;
        self.show_active(window, cx);
        cx.notify();
    }

    pub(super) fn rename_active_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.active().filter(|_| !self.is_covered()) {
            self.rename_tab(tab.id, window, cx);
        }
    }

    /// Asks for the name.
    fn rename_tab(&mut self, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.list().iter().find(|tab| tab.id == id) else {
            return;
        };
        let name = tab.name.clone().unwrap_or_default();
        let input = cx.new(|cx| {
            let mut input = TextInput::new("The title of its program", cx);
            input.set_text(name, cx);
            input
        });
        window.focus(&input.focus_handle(cx), cx);
        self.renaming = Some(Renaming { tab: id, input });
        cx.notify();
    }

    fn end_renaming(&mut self, is_saved: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Renaming { tab, input }) = self.renaming.take() else {
            return;
        };
        if is_saved {
            let name = input.read(cx).text().to_owned();
            let request = Request::RenameTab { tab, name };
            self.client.request(request, |result| {
                if let Err(error) = result {
                    eprintln!("could not rename the session: {error}");
                }
            });
        }
        self.show_active(window, cx);
        cx.notify();
    }

    pub(super) fn session_menu(
        &self,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let SessionMenu {
            tab,
            position,
            focus,
        } = self.session_menu.as_ref()?;
        let tab = *tab;
        let item = |id: &'static str, label: &'static str| {
            side_item(id, label, false, false, shades)
                .debug_selector(move || id.into())
                .child(label)
        };
        let rename =
            item("session-rename", "Rename…").on_click(cx.listener(move |this, _, window, cx| {
                this.close_session_menu(window, cx);
                this.rename_tab(tab, window, cx);
            }));
        let close = item("session-close", "Close")
            .text_color(shades.red)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.close_session_menu(window, cx);
                let tab = this.tabs.list().iter().find(|open| open.id == tab);
                if let Some(tab) = tab {
                    this.close(tab.layout.panes(), window, cx);
                }
            }));
        let panel = div()
            .debug_selector(|| "session-menu".into())
            .w(px(160.))
            .flex()
            .flex_col()
            .py(px(6.))
            .rounded(px(FLOATING_RADIUS))
            .border_1()
            .border_color(shades.border)
            .bg(shades.panel)
            .shadow_lg()
            .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
            .child(rename)
            .child(close);
        // Covers the window, so that a click outside only closes the menu.
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .track_focus(focus)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.close_session_menu(window, cx);
                        cx.stop_propagation();
                    }
                }))
                .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                    this.close_session_menu(window, cx);
                }))
                .child(anchored().position(*position).snap_to_window().child(panel)),
        )
    }

    pub(super) fn rename_dialog(&self, shades: &Shades, cx: &mut Context<Self>) -> Option<Div> {
        let input = self.renaming.as_ref()?.input.clone();
        let form = dialog("rename-session", shades)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => this.end_renaming(false, window, cx),
                    "enter" => this.end_renaming(true, window, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(text(14., shades.foreground, "Rename Session"))
            .child(field("Name", input, shades))
            .child(text(
                11.5,
                shades.muted,
                "Without a name, it shows the title of its program.",
            ))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(button("rename-cancel", "Cancel", shades).on_click(
                        cx.listener(|this, _, window, cx| this.end_renaming(false, window, cx)),
                    ))
                    .child(
                        main_button("rename-save", "Rename", shades)
                            .debug_selector(|| "rename-save".into())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.end_renaming(true, window, cx);
                            })),
                    ),
            );
        Some(over_window(form))
    }
}
