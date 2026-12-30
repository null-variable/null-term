//! Shows one mux pane: mirrors its screen, draws it, and sends input back.

mod find;
mod grid;
mod images;
mod input;
mod selection;
mod spoken;
mod text_area;
mod text_input;
mod theme;
mod undo;

pub use text_area::TextArea;
pub use text_input::{TextChanged, TextInput};
pub use theme::{appearance, set_appearance, theme_colors};

use config::{Appearance, Colors, Config, ConfirmPaste, FONT_SIZES};
use find::{FindBar, FindEvent};
use futures::channel::oneshot;
use gpui::{
    Action, App, AppContext, Bounds, ClipboardItem, Context, CursorStyle, DispatchPhase,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, Modifiers, ModifiersChangedEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, PromptLevel, Render, Role,
    ScrollDelta, ScrollEvent, StatefulInteractiveElement, Styled, Subscription, Task,
    UTF16Selection, WeakEntity, Window, actions, canvas, div, prelude::FluentBuilder, px, rgb,
};
pub use grid::duration;
use grid::{ASK_COLS, Cell, Grid};
use input::Mouse;
use ipc::Client;
use mux_protocol::{
    GridSize, Link, MuxError, PaneId, Request, Response, ScrollTo, SearchDir, TextPoint, TextRange,
};
use selection::{Selection, Unit};
use spoken::{Announcement, Heard};
use std::{ops::Range, sync::Arc, time::Duration};

actions!(
    terminal,
    [
        Copy,
        Paste,
        Find,
        PreviousCommand,
        NextCommand,
        CopyCommandOutput,
        InsertCommand,
        IncreaseFontSize,
        DecreaseFontSize,
        ResetFontSize
    ]
);

/// Sends this to the program instead of the key.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = terminal, no_json)]
pub struct SendText(pub String);

/// The user typed `#` at an empty prompt, to ask an agent for commands.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = terminal, no_json)]
pub struct SuggestCommands;

/// The user wants to ask an agent about a command that failed.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = terminal, no_json)]
pub struct AskAgent {
    pub pane: PaneId,
    /// The number of the command.
    pub command: u64,
}

const LINES_PER_WHEEL_NOTCH: f32 = 3.;
/// Pause before searching again while the program prints.
const SEARCH_INTERVAL: Duration = Duration::from_millis(200);
/// Between two steps of scrolling while a selection is dragged past the pane.
const DRAG_INTERVAL: Duration = Duration::from_millis(50);
const MAX_DRAG_LINES: f32 = 10.;
/// The most matches the mux sends at once.
const MAX_MATCHES: usize = 1000;

pub fn init(cx: &mut App) {
    let config = Config::default();
    set_appearance(config.dark, cx);
    set_copy_on_ctrl_c(config.copy_on_ctrl_c, cx);
    set_confirm_paste(config.confirm_paste, cx);
    // Nobody could answer until the settings name an agent.
    set_suggest_on_hash(false, cx);
}

struct CopyOnCtrlC(bool);

impl gpui::Global for CopyOnCtrlC {}

/// Whether Ctrl+C copies while text is selected. It never does on macOS.
pub fn set_copy_on_ctrl_c(copies: bool, cx: &mut App) {
    cx.set_global(CopyOnCtrlC(copies));
}

struct SuggestOnHash(bool);

impl gpui::Global for SuggestOnHash {}

/// Whether `#` at an empty prompt runs `SuggestCommands`.
pub fn set_suggest_on_hash(suggests: bool, cx: &mut App) {
    cx.set_global(SuggestOnHash(suggests));
}

struct Confirm(ConfirmPaste);

impl gpui::Global for Confirm {}

pub fn set_confirm_paste(confirm: ConfirmPaste, cx: &mut App) {
    cx.set_global(Confirm(confirm));
}

const ANNOUNCE_INTERVAL: Duration = Duration::from_millis(300);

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
    /// Turns the cursor off or on again. Dropping it cancels that.
    blink: Option<Task<()>>,
    /// Waits for the next frame of the animated pictures.
    animation: Option<Task<()>>,
    drag: Option<Drag>,
    /// The colors of the theme and those of this pane, as the mux knows them.
    told_colors: Option<(Colors, Colors)>,
    /// Scrolls while a selection is dragged past the pane, also while the pointer rests there.
    drag_scroll: Option<Task<()>>,
    /// Where the pointer was last during such a drag.
    dragged_to: Point<Pixels>,
    /// Cell last reported to a program that follows the mouse.
    reported: Option<(u16, u16)>,
    fetch: Fetch,
    scroll_remainder: f32,
    search: Option<Search>,
    hover: Option<Hover>,
    /// The appearance in the settings for this pane.
    look: Arc<Appearance>,
    /// Added to the font size in the settings.
    zoom: f32,
    /// A `look`, and what `zoom` makes of it.
    zoomed: Option<(Arc<Appearance>, Arc<Appearance>)>,
    guard: Guard,
    /// Get what the user types and pastes here too.
    peers: Vec<WeakEntity<TerminalView>>,
    /// What a screen reader was told of. `None` while there is nothing to compare with.
    heard: Option<Heard>,
    announcement: String,
    /// Collects output for a moment, so that a flood is not told line by line.
    announcing: Option<Task<()>>,
}

/// Keeps input from a dangerous host until the user agrees.
#[derive(Clone, Copy, PartialEq)]
enum Guard {
    /// The host is not dangerous.
    Off,
    Locked,
    /// The question is open.
    Asking,
    /// The user agreed. Pasting stays refused.
    Agreed,
}

#[derive(Clone, Copy, PartialEq)]
enum Look {
    /// The user asked for something else, so the nearest match is shown.
    New,
    /// The screen changed.
    Again,
    /// The user goes past the oldest known match.
    Older,
}

/// Lasts while the find bar is open.
struct Search {
    bar: Entity<FindBar>,
    /// The search under way. Replacing it drops its answer.
    running: Option<Task<()>>,
    /// The screen changed after the running search was sent.
    stale: bool,
    /// How often the mux was asked for older matches, each time for `MAX_MATCHES`.
    pages: usize,
    /// Whether there may be matches that are older than the known ones.
    more: bool,
    /// Whether `running` gets older ones.
    loading: bool,
    _events: Subscription,
}

/// Lasts while the pointer is over the grid with the key for opening links held.
struct Hover {
    at: TextPoint,
    link: Option<Link>,
    /// Replacing it drops its answer.
    _asking: Task<()>,
}

/// Who gets the mouse until the button is released.
#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Select,
    Program(MouseButton),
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
    pub fn new(
        client: Arc<Client>,
        pane: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe_window_activation(window, |view, _, cx| {
            // Another window hears it when the key is released.
            view.hover = None;
            cx.notify();
        })
        .detach();
        let mut view = Self {
            client,
            pane,
            focus: cx.focus_handle(),
            grid: Grid::default(),
            size: None,
            layout: None,
            preedit: None,
            blink: None,
            animation: None,
            drag: None,
            told_colors: None,
            drag_scroll: None,
            dragged_to: Point::default(),
            reported: None,
            fetch: Fetch::Idle,
            scroll_remainder: 0.,
            search: None,
            hover: None,
            look: appearance(cx),
            zoom: 0.,
            zoomed: None,
            guard: Guard::Off,
            peers: Vec::new(),
            heard: None,
            announcement: String::new(),
            announcing: None,
        };
        // It would be said again when the pane comes back into view.
        cx.on_blur(&view.focus, window, |view, _, cx| {
            view.announcement.clear();
            cx.notify();
        })
        .detach();
        cx.on_release(Self::drop_images).detach();
        view.fetch_frame(window, cx);
        view
    }

    /// Call when the mux says the pane changed, and when the pane comes back into view.
    pub fn fetch_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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
                let changed = !frame.changed.is_empty();
                if frame.cursor != view.grid.cursor {
                    // Keeps the cursor visible while typing.
                    view.show_cursor();
                }
                view.grid.apply(frame);
                view.update_images(window, cx);
                if changed {
                    view.refresh_search(cx);
                    view.follow_output(window, cx);
                }
                // The text under the pointer may be different now.
                if view.hover.is_some() {
                    match view.link_point(window.mouse_position(), window.modifiers(), cx) {
                        Some(at) => view.ask_for_link(at, cx),
                        None => view.hover = None,
                    }
                }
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

    /// Has a screen reader say what is new. Programs that use the whole screen are left out, as they
    /// draw anywhere.
    fn follow_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_a11y_active() || self.grid.modes.alt_screen {
            self.heard = None;
            self.announcing = None;
            return;
        }
        let now = self.grid.heard();
        let (old_cols, cols) = (
            self.heard.as_ref().map(|heard| heard.cols),
            now.as_ref().map(|now| now.cols),
        );
        // Lines wrap at other places in another width, so what comes next is compared with these.
        if old_cols.is_none() || cols.is_some() && cols != old_cols {
            self.heard = now;
            return;
        }
        if self.announcing.is_some() {
            return;
        }
        self.announcing = Some(cx.spawn_in(window, async move |view, cx| {
            cx.background_executor().timer(ANNOUNCE_INTERVAL).await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.announcing = None;
                view.announce(window, cx);
            });
        }));
    }

    fn announce(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // While scrolled back, the news wait.
        let Some(now) = self.grid.heard() else { return };
        let Some(old) = self.heard.replace(now) else {
            return;
        };
        let news = self.heard.as_ref().map(|now| old.news(now));
        let Some(mut news) = news.filter(|news| !news.is_empty()) else {
            return;
        };
        if !self.focus.is_focused(window) {
            return;
        }
        // Only a change is said, also when a command prints the same again.
        if news == self.announcement {
            news.push('\n');
        }
        self.announcement = news;
        cx.notify();
    }

    fn show_cursor(&mut self) {
        self.grid.blinked_off = false;
        self.blink = None;
    }

    /// Call on every paint. Each one asks for the next change only, so panes out of sight do not
    /// keep a timer running.
    fn blink(&mut self, focused: bool, cx: &mut Context<Self>) {
        if !focused || self.preedit.is_some() || !self.grid.blinks() {
            self.show_cursor();
        } else if self.blink.is_none() {
            let interval = Duration::from_secs_f32(self.look.cursor.blink_interval / 1000.);
            self.blink = Some(cx.spawn(async move |view, cx| {
                cx.background_executor().timer(interval).await;
                let _ = view.update(cx, |view, cx| {
                    view.grid.blinked_off = !view.grid.blinked_off;
                    view.blink = None;
                    cx.notify();
                });
            }));
        }
    }

    fn open_search(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        let search = self.search.get_or_insert_with(|| {
            let bar = cx.new(FindBar::new);
            let events = cx.subscribe_in(&bar, window, |view, _, event, window, cx| match event {
                FindEvent::Changed => view.start_search(Look::New, cx),
                FindEvent::Older => view.step_match(1, cx),
                FindEvent::Newer => view.step_match(-1, cx),
                FindEvent::Close => {
                    view.search = None;
                    view.grid.matches.clear();
                    window.focus(&view.focus, cx);
                    cx.notify();
                }
            });
            Search {
                bar,
                running: None,
                stale: false,
                pages: 1,
                more: false,
                loading: false,
                _events: events,
            }
        });
        window.focus(&search.bar.focus_handle(cx), cx);
        cx.notify();
    }

    /// Finds the matches again after the screen changed, without moving to one.
    fn refresh_search(&mut self, cx: &mut Context<Self>) {
        let Some(search) = &mut self.search else {
            return;
        };
        if search.running.is_some() {
            search.stale = true;
        } else {
            self.start_search(Look::Again, cx);
        }
    }

    fn start_search(&mut self, look: Look, cx: &mut Context<Self>) {
        let last = self.grid.matches.last().map(|found| found.start);
        let Some(search) = &mut self.search else {
            return;
        };
        // What this replaces may have been about to follow the screen.
        search.stale = look == Look::Older && search.running.is_some();
        search.loading = look == Look::Older;
        if look == Look::New {
            search.pages = 1;
        }
        if search.bar.read(cx).query(cx).is_empty() {
            search.running = None;
            search.more = false;
            self.show_matches(Ok(Vec::new()), false, cx);
            return;
        }
        let first = last.filter(|_| look == Look::Older);
        search.running = Some(cx.spawn(async move |view, cx| {
            if look == Look::Again {
                cx.background_executor().timer(SEARCH_INTERVAL).await;
                let _ = view.update(cx, |view, _| {
                    if let Some(search) = &mut view.search {
                        search.stale = false;
                    }
                });
            }
            let (mut found, mut more) = (Ok(Vec::new()), true);
            let mut left = 1;
            while more && left > 0 {
                let Ok(matches) = &mut found else { break };
                let from = matches
                    .last()
                    .map(|found: &TextRange| found.start)
                    .or(first);
                let (reply, response) = oneshot::channel();
                let sent = view.update(cx, |view, cx| {
                    let Some(search) = &view.search else { return };
                    if look == Look::Again && matches.is_empty() {
                        left = search.pages;
                    }
                    let bar = search.bar.read(cx);
                    let request = Request::Search {
                        pane: view.pane,
                        pattern: bar.query(cx).to_owned(),
                        regex: bar.regex,
                        case: bar.case,
                        from,
                        dir: SearchDir::Backward,
                    };
                    view.client.request(request, move |result| {
                        let _ = reply.send(result);
                    });
                });
                // Without an answer the pane or the mux is gone, which arrives as an event.
                let (Ok(()), Ok(result)) = (sent, response.await) else {
                    return;
                };
                left -= 1;
                match result {
                    Ok(Response::Matches(page)) => {
                        more = page.len() == MAX_MATCHES;
                        matches.extend(page);
                    }
                    Ok(_) => more = false,
                    Err(error) => {
                        more = false;
                        found = Err(error);
                    }
                }
            }
            let _ = view.update(cx, |view, cx| {
                let Some(search) = &mut view.search else {
                    return;
                };
                search.running = None;
                search.loading = false;
                let mut stale = search.stale;
                if look != Look::Older {
                    search.more = more;
                    view.show_matches(found, look == Look::New, cx);
                } else if view.grid.matches.last().map(|found| found.start) == first {
                    search.more = more;
                    let older = found.unwrap_or_default();
                    if !older.is_empty() {
                        search.pages += 1;
                        view.grid.matches.extend(older);
                    }
                    view.step_match(1, cx);
                } else {
                    // The lines have other numbers by now.
                    stale = true;
                }
                if stale {
                    view.refresh_search(cx);
                }
            });
        }));
    }

    fn show_matches(
        &mut self,
        result: Result<Vec<TextRange>, MuxError>,
        go: bool,
        cx: &mut Context<Self>,
    ) {
        let near = self.grid.matches.get(self.grid.current_match);
        let near = near.map_or(self.grid.end(), |found| found.start);
        let failed = result.is_err();
        self.grid.matches = result.unwrap_or_default();
        self.grid.current_match = find::nearest(&self.grid.matches, near);
        self.show_status(failed, cx);
        if go {
            self.show_current_match();
        }
        cx.notify();
    }

    fn show_status(&self, failed: bool, cx: &mut Context<Self>) {
        let Some(search) = &self.search else {
            return;
        };
        let count = self.grid.matches.len();
        let current = self.grid.current_match + 1;
        search.bar.update(cx, |bar, cx| {
            bar.status = match count {
                _ if bar.query(cx).is_empty() => "".into(),
                _ if failed => "Invalid pattern".into(),
                0 => "No matches".into(),
                _ if search.more => format!("{current}/{count}+").into(),
                _ => format!("{current}/{count}").into(),
            };
            cx.notify();
        });
    }

    fn scroll_to_prompt(&self, dir: SearchDir) {
        self.send(Request::Scroll {
            pane: self.pane,
            to: ScrollTo::Prompt(dir),
        });
    }

    fn show_current_match(&self) {
        if let Some(found) = self.grid.matches.get(self.grid.current_match) {
            self.send(Request::Scroll {
                pane: self.pane,
                to: ScrollTo::Line(found.start.line),
            });
        }
    }

    /// Positive steps go to older matches. Wraps around at both ends, but from the newest one only
    /// to the oldest that is known.
    fn step_match(&mut self, step: isize, cx: &mut Context<Self>) {
        let count = self.grid.matches.len() as isize;
        if count == 0 {
            return;
        }
        let next = self.grid.current_match as isize + step;
        if next >= count
            && let Some(search) = &self.search
            && search.more
        {
            if !search.loading {
                self.start_search(Look::Older, cx);
            }
            return;
        }
        let next = next.rem_euclid(count);
        self.grid.current_match = next as usize;
        self.show_status(false, cx);
        self.show_current_match();
        cx.notify();
    }

    fn send(&self, request: Request) {
        // Failures mean the pane or the mux is gone, which arrives as an event.
        self.client.request(request, |_| {});
    }

    fn send_input(&mut self, data: Vec<u8>, cx: &mut Context<Self>) {
        let pane = self.pane;
        if self.grid.selection.take().is_some() {
            cx.notify();
        }
        if self.grid.scroll.offset > 0 {
            let to = ScrollTo::Bottom;
            self.send(Request::Scroll { pane, to });
        }
        // The next frame may take a while to tell.
        self.grid.modes.free_prompt = false;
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

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // Keys typed into the find bar pass through here too.
        if !self.focus.is_focused(window) {
            return;
        }
        let keystroke = &event.keystroke;
        let mods = keystroke.modifiers;
        let ctrl_c = keystroke.key == "c" && mods == Modifiers::control();
        let copies = !cfg!(target_os = "macos") && cx.global::<CopyOnCtrlC>().0;
        if ctrl_c && copies && self.grid.selected().is_some() {
            self.copy_selection(&Copy, window, cx);
            self.grid.selection = None;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let encode = |modes| {
            input::key(keystroke, modes).or_else(|| {
                // macOS would open its accent menu instead of repeating the key.
                let repeats = event.is_held && !mods.control && !mods.platform;
                let text = keystroke.key_char.as_ref().filter(|_| repeats)?;
                Some(text.clone().into_bytes())
            })
        };
        if let Some(data) = encode(self.grid.modes) {
            if self.may_type(window, cx) {
                self.send_input(data, cx);
                self.send_to_peers(|peer| encode(peer.grid.modes), cx);
            }
            cx.stop_propagation();
        }
    }

    /// Distance from the top left corner of the grid, in cells.
    fn cells_at(&self, position: Point<Pixels>) -> Option<(f32, f32)> {
        let (bounds, cell) = self.layout?;
        let position = position - bounds.origin;
        Some((position.x / cell.width, position.y / cell.height))
    }

    /// The cell to look for a link at. As with selecting, Shift takes the mouse from a program.
    fn link_point(&self, position: Point<Pixels>, mods: Modifiers, cx: &App) -> Option<TextPoint> {
        let (bounds, _) = self.layout?;
        let ours = mods.shift || !input::reports_mouse(self.grid.modes);
        let wanted = mods.secondary(cx) && ours && self.drag.is_none();
        (wanted && bounds.contains(&position))
            .then(|| self.cells_at(position))?
            .map(|at| self.grid.point_at(at))
    }

    fn hover_link(&mut self, position: Point<Pixels>, mods: Modifiers, cx: &mut Context<Self>) {
        let at = self.link_point(position, mods, cx);
        if at == self.hover.as_ref().map(|hover| hover.at) {
            return;
        }
        match at {
            Some(at) => self.ask_for_link(at, cx),
            None => self.hover = None,
        }
        cx.notify();
    }

    fn ask_for_link(&mut self, at: TextPoint, cx: &mut Context<Self>) {
        // Stays until the answer arrives, so that it does not flicker.
        let link = self.link_at(at).cloned();
        let (reply, response) = oneshot::channel();
        let pane = self.pane;
        self.client
            .request(Request::GetLink { pane, at }, move |result| {
                let _ = reply.send(result);
            });
        let asking = cx.spawn(async move |view, cx| {
            let link = match response.await {
                Ok(Ok(Response::Link(link))) => link,
                _ => None,
            };
            let _ = view.update(cx, |view, cx| {
                if let Some(hover) = &mut view.hover {
                    hover.link = link;
                    cx.notify();
                }
            });
        });
        self.hover = Some(Hover {
            at,
            link,
            _asking: asking,
        });
    }

    /// The link shown now, if it covers `at`.
    fn link_at(&self, at: TextPoint) -> Option<&Link> {
        let link = self.hover.as_ref()?.link.as_ref()?;
        (link.range.start..=link.range.end)
            .contains(&at)
            .then_some(link)
    }

    /// Shows where the link really goes, whatever its text says.
    fn link_target(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let link = self.hover.as_ref()?.link.as_ref()?;
        let colors = &appearance(cx).colors;
        let label = div()
            .absolute()
            .left_0()
            .max_w_full()
            .px_2()
            .py_1()
            .bg(rgb(colors.tab_bar))
            .text_color(rgb(colors.foreground))
            .text_size(px(12.))
            .truncate()
            .child(link.uri.clone());
        // Keeps clear of the link itself.
        let at_bottom = link.range.end.line + 2 > self.grid.end().line;
        Some(if at_bottom {
            label.top_0()
        } else {
            label.bottom_0()
        })
    }

    /// The buttons next to the commands that failed.
    fn ask_buttons(&self) -> Vec<impl IntoElement + use<>> {
        let Some((_, cell)) = self.layout else {
            return Vec::new();
        };
        let [vertical, horizontal] = self.look.window.padding;
        let colors = &self.look.colors;
        let pane = self.pane;
        let button = |(col, row, command): (u16, u16, u64)| {
            div()
                .id(("ask-agent", command))
                .debug_selector(|| "ask-agent".into())
                .role(Role::Button)
                .aria_label("Ask Agent")
                .absolute()
                .left(px(horizontal) + cell.width * f32::from(col))
                .top(px(vertical) + cell.height * f32::from(row))
                .w(cell.width * f32::from(ASK_COLS))
                .h(cell.height)
                .flex()
                .items_center()
                .justify_center()
                .rounded_sm()
                .bg(rgb(colors.tab_bar))
                .text_color(rgb(colors.foreground))
                .text_size(px(self.font_size() * 0.85))
                .whitespace_nowrap()
                .cursor_pointer()
                // The text below is not selected then.
                .block_mouse_except_scroll()
                .on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(AskAgent { pane, command }), cx);
                })
                .child("Ask Agent")
        };
        self.grid.asks().map(button).collect()
    }

    /// Sends a mouse event if the program asked for it.
    fn report_mouse(
        &mut self,
        event: Mouse,
        button: Option<MouseButton>,
        position: Point<Pixels>,
        mods: Modifiers,
    ) {
        let (Some((x, y)), Some(size)) = (self.cells_at(position), self.size) else {
            return;
        };
        let cell = (
            (x.max(0.) as u16).min(size.cols - 1),
            (y.max(0.) as u16).min(size.rows - 1),
        );
        if event == Mouse::Move && self.reported == Some(cell) {
            return;
        }
        self.reported = Some(cell);
        if !self.is_locked()
            && let Some(data) = input::mouse(event, button, cell, mods, self.grid.modes)
        {
            let pane = self.pane;
            self.send(Request::Input { pane, data });
        }
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.drag.is_some() {
            return;
        }
        let mods = event.modifiers;
        if event.button == MouseButton::Left
            && let Some(at) = self.link_point(event.position, mods, cx)
            && let Some(link) = self.link_at(at)
        {
            cx.open_url(&link.uri);
            return;
        }
        if input::reports_mouse(self.grid.modes) && !mods.shift {
            self.drag = Some(Drag::Program(event.button));
            self.report_mouse(Mouse::Press, Some(event.button), event.position, mods);
            return;
        }
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if event.button == MouseButton::Middle
            && let Some(text) = cx.read_from_primary().and_then(|item| item.text())
        {
            self.paste(text, _window, cx);
        }
        if event.button != MouseButton::Left {
            return;
        }
        let Some(at) = self.cells_at(event.position) else {
            return;
        };
        let unit = match event.click_count {
            0 | 1 if mods.alt => Unit::Block,
            0 | 1 => Unit::Cell,
            2 => Unit::Word,
            _ => Unit::Line,
        };
        let span = self.grid.span_at(at, unit);
        self.grid.selection = Some(Selection {
            unit,
            anchor: span,
            head: span,
        });
        self.drag = Some(Drag::Select);
        cx.notify();
    }

    fn on_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        self.hover_link(event.position, event.modifiers, cx);
        let Some((bounds, _)) = self.layout else {
            return;
        };
        match self.drag {
            Some(Drag::Program(button)) => {
                self.report_mouse(Mouse::Move, Some(button), event.position, event.modifiers);
            }
            None => {
                if bounds.contains(&event.position) && !event.modifiers.shift {
                    self.report_mouse(Mouse::Move, None, event.position, event.modifiers);
                }
            }
            Some(Drag::Select) if !event.dragging() => {
                // The button went up where the window did not hear of it.
                self.drag = None;
                self.drag_scroll = None;
            }
            Some(Drag::Select) => {
                self.dragged_to = event.position;
                self.extend_selection(cx);
                if self.drag_lines() == 0 {
                    self.drag_scroll = None;
                } else if self.drag_scroll.is_none() {
                    self.scroll_with_drag(cx);
                }
            }
        }
    }

    /// Moves the end of the selection to where the pointer is.
    fn extend_selection(&mut self, cx: &mut Context<Self>) {
        let at = self.cells_at(self.dragged_to);
        let (Some(at), Some(mut selection)) = (at, self.grid.selection) else {
            return;
        };
        let head = self.grid.span_at(at, selection.unit);
        if selection.head != head {
            selection.head = head;
            self.grid.selection = Some(selection);
            cx.notify();
        }
    }

    /// How far to scroll at once: more the further the pointer is from the pane.
    fn drag_lines(&self) -> i32 {
        let Some((bounds, cell)) = self.layout else {
            return 0;
        };
        let y = self.dragged_to.y;
        let lines = |past: Pixels| (past / cell.height).ceil().clamp(1., MAX_DRAG_LINES) as i32;
        if y < bounds.top() {
            lines(bounds.top() - y)
        } else if y > bounds.bottom() {
            -lines(y - bounds.bottom())
        } else {
            0
        }
    }

    fn scroll_with_drag(&mut self, cx: &mut Context<Self>) {
        self.drag_scroll = Some(cx.spawn(async move |view, cx| {
            loop {
                let step = view.update(cx, |view, cx| {
                    // What the last step brought into view.
                    view.extend_selection(cx);
                    view.send(Request::Scroll {
                        pane: view.pane,
                        to: ScrollTo::Delta(view.drag_lines()),
                    });
                });
                if step.is_err() {
                    return;
                }
                cx.background_executor().timer(DRAG_INTERVAL).await;
            }
        }));
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        match self.drag {
            Some(Drag::Program(button)) if button == event.button => {
                self.drag = None;
                let button = Some(button);
                self.report_mouse(Mouse::Release, button, event.position, event.modifiers);
            }
            Some(Drag::Select) if event.button == MouseButton::Left => {
                self.drag = None;
                self.drag_scroll = None;
                if self.grid.selected().is_none() {
                    self.grid.selection = None;
                }
                #[cfg(any(target_os = "linux", target_os = "freebsd"))]
                self.take_selected(cx, |text, cx| {
                    cx.write_to_primary(ClipboardItem::new_string(text));
                });
                cx.notify();
            }
            _ => {}
        }
    }

    /// Asks the mux for the selected text, which may reach into the scrollback.
    fn take_selected(&self, cx: &mut Context<Self>, take: impl FnOnce(String, &mut App) + 'static) {
        if let Some(range) = self.grid.selected() {
            let pane = self.pane;
            self.take_text(Request::GetText { pane, range }, cx, take);
        }
    }

    fn take_text(
        &self,
        request: Request,
        cx: &mut Context<Self>,
        take: impl FnOnce(String, &mut App) + 'static,
    ) {
        let (reply, response) = oneshot::channel();
        self.client.request(request, move |result| {
            let _ = reply.send(result);
        });
        cx.spawn(async move |_, cx| {
            if let Ok(Ok(Response::Text(text))) = response.await {
                cx.update(|cx| take(text, cx));
            }
        })
        .detach();
    }

    fn copy_command_output(
        &mut self,
        _: &CopyCommandOutput,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.pane;
        self.take_text(Request::GetCommandOutput { pane }, cx, |text, cx| {
            // Without any output, the clipboard keeps what it has.
            if !text.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
        });
    }

    /// Types an earlier command again. The user looks at it and presses Enter.
    fn insert_command(&mut self, _: &InsertCommand, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_type(window, cx) {
            return;
        }
        let (pane, view) = (self.pane, cx.weak_entity());
        self.take_text(Request::GetCommand { pane }, cx, move |text, cx| {
            let _ = view.update(cx, |this, cx| {
                if let Some(data) = input::command(&text, this.grid.modes) {
                    this.send_input(data, cx);
                }
            });
        });
    }

    /// Types a command here, but not in the peers. The user looks at it and presses Enter.
    pub fn type_command(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.may_type(window, cx)
            && let Some(data) = input::command(text, self.grid.modes)
        {
            self.send_input(data, cx);
        }
    }

    fn copy_selection(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        self.take_selected(cx, |text, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        });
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
            Some(_) if self.is_locked() => return,
            Some(data) => Request::Input { pane, data },
            None => Request::Scroll {
                pane,
                to: ScrollTo::Delta(lines),
            },
        });
        cx.stop_propagation();
    }

    /// What the screen shows.
    pub fn text(&self) -> String {
        self.grid.text()
    }

    /// Which match is shown, and how many are known.
    pub fn matches(&self) -> (usize, usize) {
        (self.grid.current_match, self.grid.matches.len())
    }

    pub fn selected(&self) -> Option<TextRange> {
        self.grid.selected()
    }

    /// `None` until the first paint.
    pub fn size(&self) -> Option<GridSize> {
        self.size
    }

    pub fn look(&self) -> &Arc<Appearance> {
        &self.look
    }

    /// Does nothing if the look stays the same.
    pub fn set_look(&mut self, look: Appearance, cx: &mut Context<Self>) {
        if *self.look != look {
            self.look = Arc::new(look);
            cx.notify();
        }
        // The mux gives all panes the colors of the theme when that changes, so this one's go again.
        let theme = appearance(cx);
        let told = (theme.colors.clone(), self.look.colors.clone());
        if self.told_colors.as_ref() == Some(&told) {
            return;
        }
        let was_own = self
            .told_colors
            .as_ref()
            .is_some_and(|(all, own)| all != own);
        if was_own || theme.colors != self.look.colors {
            self.send(Request::SetColors {
                pane: Some(self.pane),
                colors: theme_colors(&self.look.colors),
            });
        }
        self.told_colors = Some(told);
    }

    /// A dangerous pane asks before the first input, and refuses to paste.
    pub fn set_danger(&mut self, danger: bool) {
        if !danger {
            self.guard = Guard::Off;
        } else if self.guard == Guard::Off {
            self.guard = Guard::Locked;
        }
    }

    /// Has these panes get what the user types and pastes here too. Dangerous ones get no pastes.
    pub fn set_peers(&mut self, peers: Vec<WeakEntity<TerminalView>>) {
        self.peers = peers;
    }

    /// Encodes the input for each peer, whose program may have set other modes.
    fn send_to_peers(&self, encode: impl Fn(&Self) -> Option<Vec<u8>>, cx: &mut Context<Self>) {
        for peer in &self.peers {
            // Fails for a pane that has closed.
            let _ = peer.update(cx, |peer, cx| {
                if let Some(data) = encode(peer) {
                    peer.send_input(data, cx);
                }
            });
        }
    }

    fn send_paste(&mut self, text: &str, cx: &mut Context<Self>) {
        self.send_input(input::paste(text, self.grid.modes), cx);
        let encode = |peer: &Self| {
            let may_paste = peer.guard == Guard::Off;
            may_paste.then(|| input::paste(text, peer.grid.modes))
        };
        self.send_to_peers(encode, cx);
    }

    fn is_locked(&self) -> bool {
        matches!(self.guard, Guard::Locked | Guard::Asking)
    }

    /// If not, asks the user. What was typed until then is dropped.
    fn may_type(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.guard == Guard::Locked {
            self.guard = Guard::Asking;
            let answer = window.prompt(
                PromptLevel::Warning,
                "Type on this host?",
                Some("The settings mark it as dangerous."),
                &["Allow", "Cancel"],
                cx,
            );
            cx.spawn(async move |view, cx| {
                let agreed = answer.await == Ok(0);
                let _ = view.update(cx, |view, _| {
                    if view.guard == Guard::Asking {
                        view.guard = if agreed { Guard::Agreed } else { Guard::Locked };
                    }
                });
            })
            .detach();
        }
        !self.is_locked()
    }

    fn zoom(&mut self, by: f32, cx: &mut Context<Self>) {
        let size = self.look.font.size;
        let zoomed = (size + self.zoom + by).clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
        self.set_zoom(zoomed - size, cx);
    }

    /// Whether a shell that marks its prompts waits at an empty line, as far as known.
    pub fn is_at_free_prompt(&self) -> bool {
        self.grid.modes.free_prompt
    }

    pub fn font_size(&self) -> f32 {
        (self.look.font.size + self.zoom).clamp(*FONT_SIZES.start(), *FONT_SIZES.end())
    }

    /// Without a size, goes back to the one in the settings.
    pub fn set_font_size(&mut self, size: Option<f32>, cx: &mut Context<Self>) {
        self.set_zoom(size.map_or(0., |size| size - self.look.font.size), cx);
    }

    fn set_zoom(&mut self, zoom: f32, cx: &mut Context<Self>) {
        self.zoom = zoom;
        self.zoomed = None;
        cx.notify();
    }

    /// The same `Arc` until something changes, so that the grid keeps its shaped lines.
    fn appearance(&mut self) -> Arc<Appearance> {
        let base = self.look.clone();
        if self.zoom == 0. {
            return base;
        }
        if let Some((from, zoomed)) = &self.zoomed
            && Arc::ptr_eq(from, &base)
        {
            return zoomed.clone();
        }
        let mut zoomed = Appearance::clone(&base);
        // The size in the settings may have changed since zooming.
        zoomed.font.size =
            (zoomed.font.size + self.zoom).clamp(*FONT_SIZES.start(), *FONT_SIZES.end());
        let zoomed = Arc::new(zoomed);
        self.zoomed = Some((base, zoomed.clone()));
        zoomed
    }

    fn send_text(&mut self, text: &SendText, window: &mut Window, cx: &mut Context<Self>) {
        // The find bar's keys pass through here too.
        if self.focus.is_focused(window) {
            if self.may_type(window, cx) {
                self.send_input(text.0.clone().into_bytes(), cx);
                self.send_to_peers(|_| Some(text.0.clone().into_bytes()), cx);
            }
        } else {
            cx.propagate();
        }
    }

    fn paste_clipboard(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste(text, window, cx);
        }
    }

    /// Asks first if the settings say so.
    fn paste(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.guard != Guard::Off {
            let detail = "The settings mark this host as dangerous.";
            // There is nothing to decide, so nobody waits for the answer.
            drop(window.prompt(
                PromptLevel::Info,
                "Pasting is off here",
                Some(detail),
                &["OK"],
                cx,
            ));
            return;
        }
        let confirm = cx.global::<Confirm>().0;
        let peers = self.peers.iter().filter_map(|peer| peer.upgrade());
        let mut modes = peers
            .filter(|peer| peer.read(cx).guard == Guard::Off)
            .map(|peer| peer.read(cx).grid.modes)
            .collect::<Vec<_>>();
        modes.push(self.grid.modes);
        let warning = modes
            .into_iter()
            .find_map(|modes| input::paste_warning(&text, modes, confirm));
        let Some(warning) = warning else {
            self.send_paste(&text, cx);
            return;
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            "Paste this text?",
            Some(warning),
            &["Paste", "Cancel"],
            cx,
        );
        cx.spawn(async move |view, cx| {
            if answer.await == Ok(0) {
                let _ = view.update(cx, |view, cx| view.send_paste(&text, cx));
            }
        })
        .detach();
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Whoever holds the view paints the background, so that a translucent one is painted once.
impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Only made while a screen reader listens.
        let shown = window.is_a11y_active().then(|| self.grid.text());
        let announcement = shown.is_some() && !self.announcement.is_empty();
        let announcement = announcement.then(|| Announcement(self.announcement.clone().into()));
        let (measured, painted) = (cx.entity(), cx.entity());
        let screen = canvas(
            move |bounds, window, cx| {
                let scale = window.scale_factor();
                measured.update(cx, |view, _| {
                    let appearance = view.appearance();
                    let cell = Cell::measure(&appearance.font, window);
                    view.grid.set_appearance(appearance);
                    view.fit(bounds, cell, scale);
                    cell
                })
            },
            move |bounds, cell, window, cx| {
                let focus = painted.read(cx).focus.clone();
                let handler = ElementInputHandler::new(bounds, painted.clone());
                window.handle_input(&focus, handler, cx);
                let focused = focus.is_focused(window) && window.is_window_active();
                // Unlike listeners on the element, these also hear drags that leave the window.
                let view = painted.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        view.update(cx, |view, cx| view.on_mouse_move(event, cx));
                    }
                });
                let view = painted.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble {
                        view.update(cx, |view, cx| view.on_mouse_up(event, cx));
                    }
                });
                painted.update(cx, |view, cx| {
                    view.blink(focused, cx);
                    view.animate(cx);
                    let preedit = view.preedit.as_deref();
                    view.grid
                        .paint(bounds.origin, cell, focused, preedit, window, cx);
                    if let Some(link) = view.hover.as_ref().and_then(|hover| hover.link.as_ref()) {
                        view.grid
                            .paint_link(&link.range, bounds.origin, cell, window);
                        window.set_window_cursor_style(CursorStyle::PointingHand);
                    }
                });
            },
        );
        let [vertical, horizontal] = self.look.window.padding;
        // Four parts that do not overlap, because the color can be translucent.
        let padding = self.look.window.padding_color.map(|color| {
            let color = gpui::Hsla::from(rgb(color)).opacity(self.look.window.opacity);
            let part = || div().absolute().bg(color);
            let across = || part().left_0().right_0().h(px(vertical));
            let along = || {
                let part = part().top(px(vertical)).bottom(px(vertical));
                part.w(px(horizontal))
            };
            [
                across().top_0().debug_selector(|| "padding-top".into()),
                across().bottom_0(),
                along().left_0().debug_selector(|| "padding-left".into()),
                along().right_0(),
            ]
        });
        div()
            .id("terminal")
            .role(Role::Terminal)
            .aria_label("Terminal")
            .when_some(shown, |screen, text| screen.aria_value(text))
            .size_full()
            .relative()
            .px(px(horizontal))
            .py(px(vertical))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_action(cx.listener(Self::copy_selection))
            .on_action(cx.listener(Self::copy_command_output))
            .on_action(cx.listener(Self::insert_command))
            .on_action(cx.listener(Self::paste_clipboard))
            .on_action(cx.listener(Self::open_search))
            .on_action(cx.listener(|this, _: &PreviousCommand, _, _| {
                this.scroll_to_prompt(SearchDir::Backward);
            }))
            .on_action(cx.listener(|this, _: &NextCommand, _, _| {
                this.scroll_to_prompt(SearchDir::Forward);
            }))
            .on_action(cx.listener(Self::send_text))
            .on_action(cx.listener(|this, _: &IncreaseFontSize, _, cx| this.zoom(1., cx)))
            .on_action(cx.listener(|this, _: &DecreaseFontSize, _, cx| this.zoom(-1., cx)))
            .on_action(cx.listener(|this, _: &ResetFontSize, _, cx| this.set_zoom(0., cx)))
            .on_any_mouse_down(cx.listener(Self::on_mouse_down))
            .on_modifiers_changed(
                cx.listener(|this, event: &ModifiersChangedEvent, window, cx| {
                    this.hover_link(window.mouse_position(), event.modifiers, cx);
                }),
            )
            .on_scroll(cx.listener(Self::on_scroll))
            // Below the marks of the commands, which are in the padding too.
            .children(padding.into_iter().flatten())
            .child(screen.size_full())
            .children(self.ask_buttons())
            .children(announcement)
            .children(self.link_target(cx))
            .children(self.search.as_ref().map(|search| search.bar.clone()))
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
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Drawing before the echo arrives would use up this refresh and delay the echo to a later one.
        if self.preedit.take().is_some() {
            cx.notify();
        }
        if text == "#"
            && self.grid.modes.free_prompt
            && self.peers.is_empty()
            && cx.global::<SuggestOnHash>().0
        {
            window.dispatch_action(Box::new(SuggestCommands), cx);
            return;
        }
        if !text.is_empty() && self.may_type(window, cx) {
            let data = text.replace('\n', "\r").into_bytes();
            self.send_input(data.clone(), cx);
            self.send_to_peers(|_| Some(data.clone()), cx);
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
