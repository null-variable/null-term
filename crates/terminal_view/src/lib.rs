//! Shows one mux pane: mirrors its screen, draws it, and sends input back.

mod grid;
mod input;
mod theme;

use futures::{
    StreamExt,
    channel::{mpsc::UnboundedReceiver, oneshot},
};
use gpui::{
    App, Bounds, ClipboardItem, Context, ElementInputHandler, EntityInputHandler, FocusHandle,
    Focusable, InteractiveElement, IntoElement, KeyBinding, KeyDownEvent, ParentElement, Pixels,
    Point, Render, ScrollDelta, ScrollEvent, Styled, UTF16Selection, Window, actions, canvas, div,
    px,
};
use grid::{Cell, Grid};
use ipc::Client;
use mux_protocol::{Event, GridSize, PaneId, Request, Response, ScrollTo};
use std::{ops::Range, sync::Arc};

actions!(terminal, [Paste]);

const KEY_CONTEXT: &str = "Terminal";
const LINES_PER_WHEEL_NOTCH: f32 = 3.;

pub fn init(cx: &mut App) {
    let keys: &[&str] = if cfg!(target_os = "macos") {
        &["cmd-v"]
    } else {
        &["ctrl-shift-v", "shift-insert"]
    };
    cx.bind_keys(
        keys.iter()
            .map(|key| KeyBinding::new(key, Paste, Some(KEY_CONTEXT))),
    );
}

pub struct TerminalView {
    client: Arc<Client>,
    pane: PaneId,
    focus: FocusHandle,
    grid: Grid,
    /// Last size sent to the mux.
    size: Option<GridSize>,
    /// Where the grid was last painted.
    layout: Option<(Bounds<Pixels>, Cell)>,
    /// Text an input method is still composing. Never sent to the program.
    preedit: Option<String>,
    fetch: Fetch,
    scroll_remainder: f32,
    disconnected: bool,
}

/// At most one frame is fetched per frame drawn, however fast the program prints.
#[derive(Clone, Copy, PartialEq)]
enum Fetch {
    Idle,
    /// A frame is being fetched or waits to be drawn.
    Busy,
    /// Like `Busy`, and the pane has changed again since.
    Stale,
}

impl TerminalView {
    /// `events` yields what [`Client::connect`] reported, ending with `None`.
    pub fn new(
        client: Arc<Client>,
        pane: PaneId,
        mut events: UnboundedReceiver<Option<Event>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.spawn_in(window, async move |view, cx| {
            while let Some(event) = events.next().await {
                let handled = view.update_in(cx, |view, window, cx| {
                    view.handle_event(event, window, cx);
                });
                if handled.is_err() {
                    break;
                }
            }
        })
        .detach();
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        let mut view = Self {
            client,
            pane,
            focus: cx.focus_handle(),
            grid: Grid::default(),
            size: None,
            layout: None,
            preedit: None,
            fetch: Fetch::Idle,
            scroll_remainder: 0.,
            disconnected: false,
        };
        view.fetch_frame(window, cx);
        view
    }

    fn handle_event(&mut self, event: Option<Event>, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Some(Event::PaneDirty { pane }) if pane == self.pane => self.fetch_frame(window, cx),
            Some(Event::TitleChanged { pane, title }) if pane == self.pane => {
                window.set_window_title(&title);
            }
            Some(Event::Bell { pane }) if pane == self.pane => window.play_system_bell(),
            Some(Event::ClipboardStore { pane, text }) if pane == self.pane => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            Some(Event::Exited { pane, .. }) if pane == self.pane => window.remove_window(),
            Some(_) => {}
            None => {
                self.disconnected = true;
                cx.notify();
            }
        }
    }

    fn fetch_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.fetch != Fetch::Idle {
            self.fetch = Fetch::Stale;
            return;
        }
        self.fetch = Fetch::Busy;
        let (reply, response) = oneshot::channel();
        let request = Request::GetFrame {
            pane: self.pane,
            since: self.grid.version,
        };
        self.client.request(request, move |result| {
            let _ = reply.send(result);
        });
        cx.spawn_in(window, async move |view, cx| {
            // Anything else means the pane or the mux is gone, which arrives as an event.
            let Ok(Ok(Response::Frame(frame))) = response.await else {
                return;
            };
            let _ = view.update_in(cx, |view, window, cx| {
                view.grid.apply(frame);
                cx.notify();
                cx.on_next_frame(window, |view, window, cx| {
                    let stale = view.fetch == Fetch::Stale;
                    view.fetch = Fetch::Idle;
                    if stale {
                        view.fetch_frame(window, cx);
                    }
                });
            });
        })
        .detach();
    }

    fn send(&self, request: Request) {
        // Failures mean the pane or the mux is gone, which arrives as an event.
        self.client.request(request, |_| {});
    }

    fn send_input(&self, data: Vec<u8>) {
        let pane = self.pane;
        if self.grid.scroll.offset > 0 {
            let to = ScrollTo::Bottom;
            self.send(Request::Scroll { pane, to });
        }
        self.send(Request::Input { pane, data });
    }

    fn fit(&mut self, bounds: Bounds<Pixels>, cell: Cell, scale: f32) {
        self.layout = Some((bounds, cell));
        let count = |space: Pixels, each: Pixels| (space / each).floor().max(1.) as u16;
        let device = |length: Pixels| (f32::from(length) * scale).round() as u16;
        let size = GridSize {
            cols: count(bounds.size.width, cell.width),
            rows: count(bounds.size.height, cell.height),
            cell_px: (device(cell.width), device(cell.height)),
        };
        if self.size != Some(size) {
            self.size = Some(size);
            let pane = self.pane;
            self.send(Request::Resize { pane, size });
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let mods = keystroke.modifiers;
        let data = input::key(keystroke, self.grid.modes).or_else(|| {
            // macOS would open its accent menu instead of repeating the key.
            let repeats = event.is_held && !mods.control && !mods.platform;
            let text = keystroke.key_char.as_ref().filter(|_| repeats)?;
            Some(text.clone().into_bytes())
        });
        if let Some(data) = data {
            self.send_input(data);
            cx.stop_propagation();
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some((bounds, cell)) = self.layout else {
            return;
        };
        self.scroll_remainder += match event.delta {
            ScrollDelta::Pixels(delta) => delta.y / cell.height,
            ScrollDelta::Lines(delta) => delta.y * LINES_PER_WHEEL_NOTCH,
        };
        let lines = self.scroll_remainder.trunc();
        self.scroll_remainder -= lines;
        let lines = lines as i32;
        if lines == 0 {
            return;
        }
        let position = event.position - bounds.origin;
        let at = (
            (position.x / cell.width).max(0.) as u16,
            (position.y / cell.height).max(0.) as u16,
        );
        let pane = self.pane;
        self.send(match input::wheel(lines, at, self.grid.modes) {
            Some(data) => Request::Input { pane, data },
            None => Request::Scroll {
                pane,
                to: ScrollTo::Delta(lines),
            },
        });
        cx.stop_propagation();
    }

    fn paste_clipboard(&mut self, _: &Paste, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.send_input(input::paste(&text, self.grid.modes));
        }
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (measured, painted) = (cx.entity(), cx.entity());
        let screen = canvas(
            move |bounds, window, cx| {
                let cell = Cell::measure(window);
                let scale = window.scale_factor();
                measured.update(cx, |view, _| view.fit(bounds, cell, scale));
                cell
            },
            move |bounds, cell, window, cx| {
                let focus = painted.read(cx).focus.clone();
                let handler = ElementInputHandler::new(bounds, painted.clone());
                window.handle_input(&focus, handler, cx);
                let focused = focus.is_focused(window) && window.is_window_active();
                painted.update(cx, |view, cx| {
                    let preedit = view.preedit.as_deref();
                    view.grid
                        .paint(bounds.origin, cell, focused, preedit, window, cx);
                });
            },
        );
        div()
            .size_full()
            .relative()
            .px(px(14.))
            .py(px(12.))
            .bg(theme::background())
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(Self::paste_clipboard))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(screen.size_full())
            .children(self.disconnected.then(|| {
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .w_full()
                    .px(px(14.))
                    .py(px(6.))
                    .bg(theme::foreground())
                    .text_color(theme::background())
                    .text_size(px(12.))
                    .child("Lost the connection to the mux. Restart null-term to continue.")
            }))
    }
}

/// The program owns its text, so the input method only ever sees what it is composing.
impl EntityInputHandler for TerminalView {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.preedit.as_deref().map_or(0, utf16_len);
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.preedit.as_deref().map(|text| 0..utf16_len(text))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.preedit = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Drawing before the echo arrives would use up this refresh and delay the echo to a later one.
        if self.preedit.take().is_some() {
            cx.notify();
        }
        if !text.is_empty() {
            self.send_input(text.replace('\n', "\r").into_bytes());
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.preedit = (!text.is_empty()).then(|| text.to_owned());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let (_, cell) = self.layout?;
        let cursor = self.grid.cursor?;
        let at = (cursor.col, cursor.row);
        Some(cell.bounds(bounds.origin, at, 1, window.scale_factor()))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}
