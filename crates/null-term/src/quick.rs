//! The quick terminal: a window at an edge of the screen that a key shows and hides from anywhere.
//! While hidden it has no window at all, and its programs go on in the mux.

use crate::settings::{self, Settings};
use config::{QuickTerminal, QuickTerminalMonitor, QuickTerminalPosition};
use futures::channel::mpsc::UnboundedSender;
use global_hotkey::{
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
    hotkey::{Code, HotKey, Modifiers},
};
use gpui::{App, Bounds, DisplayId, Global, Pixels};
#[cfg(target_os = "linux")]
use gpui::{
    Size,
    layer_shell::{Anchor, LayerShellOptions},
};
use mux_protocol::PaneId;

const OFF: &str = "none";

/// What the windows are asked to do, mostly with the quick terminal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Order {
    Toggle,
    Hide,
    /// Shows it if this pane is in it.
    Reveal(PaneId),
    /// Starts the app again, with the same windows and programs.
    Restart,
    /// Quits the app, while the programs go on.
    Leave,
    /// Quits the app and ends the programs, once the user agreed.
    End,
}

pub struct Quick {
    pub orders: UnboundedSender<Order>,
    /// Its programs keep the app running without any window.
    pub has_tabs: bool,
}

impl Global for Quick {}

pub fn order(order: Order, cx: &App) {
    if let Some(quick) = cx.try_global::<Quick>() {
        let _ = quick.orders.unbounded_send(order);
    }
}

pub fn has_tabs(cx: &App) -> bool {
    cx.try_global::<Quick>().is_some_and(|quick| quick.has_tabs)
}

/// Listens for the key in the settings, also after it changes. Call once, after `Quick` is set.
pub fn init(cx: &mut App) {
    let manager = match GlobalHotKeyManager::new() {
        Ok(manager) => manager,
        Err(error) => {
            eprintln!("the key of the quick terminal does not work: {error}");
            return;
        }
    };
    let orders = cx.global::<Quick>().orders.clone();
    GlobalHotKeyEvent::set_event_handler(Some(move |event: GlobalHotKeyEvent| {
        if event.state == HotKeyState::Pressed {
            let _ = orders.unbounded_send(Order::Toggle);
        }
    }));
    let mut registered = None;
    let mut register = move |cx: &mut App| {
        let wanted = parse_hotkey(&settings::quick_terminal(cx).hotkey).unwrap_or_default();
        if wanted == registered {
            return;
        }
        if let Some(old) = registered.take()
            && let Err(error) = manager.unregister(old)
        {
            eprintln!("could not release the old key of the quick terminal: {error}");
        }
        if let Some(key) = wanted
            && let Err(error) = manager.register(key)
        {
            eprintln!("could not register the key of the quick terminal: {error}");
        }
        // Also after a failure, so that not every change of the settings repeats it.
        registered = wanted;
    };
    register(cx);
    cx.observe_global::<Settings>(register).detach();
}

/// `None` if the key is turned off. The error is one line to show the user.
pub fn parse_hotkey(text: &str) -> Result<Option<HotKey>, String> {
    if text == OFF {
        return Ok(None);
    }
    let invalid = || {
        format!("config.toml: the hotkey \"{text}\" is not a key; write it like alt-space or none")
    };
    // The last part can be the minus key itself.
    let (modifiers, key) = match text.strip_suffix("--") {
        Some(modifiers) => (modifiers, "-"),
        None => text.rsplit_once('-').unwrap_or(("", text)),
    };
    let parts = modifiers.split('-').filter(|part| !part.is_empty());
    let parts: Vec<_> = parts.chain([key]).collect();
    let hotkey: HotKey = parts.join("+").parse().map_err(|_| invalid())?;
    let is_function_key = (Code::F1..=Code::F24).contains(&hotkey.key);
    // It would no longer type anything in any app.
    if (hotkey.mods - Modifiers::SHIFT).is_empty() && !is_function_key {
        return Err(format!(
            "config.toml: the hotkey \"{text}\" needs a modifier like alt or ctrl"
        ));
    }
    Ok(Some(hotkey))
}

/// The display to open on, and the place there.
pub fn bounds(cx: &App) -> Option<(DisplayId, Bounds<Pixels>)> {
    let settings = settings::quick_terminal(cx);
    let with_mouse = match settings.monitor {
        QuickTerminalMonitor::Mouse => display_with_mouse(),
        QuickTerminalMonitor::Primary => None,
    };
    let mut displays = cx.displays().into_iter();
    let display = displays
        .find(|display| Some(display.id()) == with_mouse)
        .or_else(|| cx.primary_display())?;
    Some((display.id(), place(display.visible_bounds(), &settings)))
}

/// How Wayland attaches the window to its edge, and the size to ask for. `None` on X11.
#[cfg(target_os = "linux")]
pub fn layer(cx: &App) -> Option<(LayerShellOptions, Size<Pixels>)> {
    if cx.compositor_name() != "Wayland" {
        return None;
    }
    // shortcut: the compositor chooses the monitor and does not tell which one before the window is
    // there, so with monitors of different sizes this may be the size of another one.
    let screen = cx.displays().first()?.visible_bounds();
    let settings = settings::quick_terminal(cx);
    let size = place(screen, &settings).size;
    Some(attach(settings.position, size))
}

#[cfg(target_os = "linux")]
fn attach(
    position: QuickTerminalPosition,
    mut size: Size<Pixels>,
) -> (LayerShellOptions, Size<Pixels>) {
    let (edge, sides) = match position {
        QuickTerminalPosition::Top => (Anchor::TOP, Anchor::LEFT | Anchor::RIGHT),
        QuickTerminalPosition::Bottom => (Anchor::BOTTOM, Anchor::LEFT | Anchor::RIGHT),
        QuickTerminalPosition::Left => (Anchor::LEFT, Anchor::TOP | Anchor::BOTTOM),
        QuickTerminalPosition::Right => (Anchor::RIGHT, Anchor::TOP | Anchor::BOTTOM),
    };
    // Zero lets the compositor stretch it between the two sides.
    if sides.contains(Anchor::LEFT) {
        size.width = Pixels::ZERO;
    } else {
        size.height = Pixels::ZERO;
    }
    let options = LayerShellOptions {
        namespace: "null-term-quick".into(),
        anchor: edge | sides,
        ..Default::default()
    };
    (options, size)
}

fn place(screen: Bounds<Pixels>, settings: &QuickTerminal) -> Bounds<Pixels> {
    let mut place = screen;
    match settings.position {
        QuickTerminalPosition::Top | QuickTerminalPosition::Bottom => {
            place.size.height = screen.size.height * settings.size;
        }
        QuickTerminalPosition::Left | QuickTerminalPosition::Right => {
            place.size.width = screen.size.width * settings.size;
        }
    }
    match settings.position {
        QuickTerminalPosition::Top | QuickTerminalPosition::Left => {}
        QuickTerminalPosition::Bottom => {
            place.origin.y = screen.origin.y + screen.size.height - place.size.height;
        }
        QuickTerminalPosition::Right => {
            place.origin.x = screen.origin.x + screen.size.width - place.size.width;
        }
    }
    place
}

#[cfg(target_os = "macos")]
fn display_with_mouse() -> Option<DisplayId> {
    use objc2_core_graphics::{CGError, CGEvent, CGGetDisplaysWithPoint};
    let event = CGEvent::new(None)?;
    let location = CGEvent::location(Some(&event));
    let (mut display, mut count) = (0, 0);
    // SAFETY: both pointers are to live variables, with room for the one display asked for.
    let result = unsafe { CGGetDisplaysWithPoint(location, 1, &mut display, &mut count) };
    (result == CGError::Success && count > 0).then(|| DisplayId::new(display.into()))
}

#[cfg(windows)]
fn display_with_mouse() -> Option<DisplayId> {
    use windows_sys::Win32::{
        Foundation::POINT,
        Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint},
        UI::WindowsAndMessaging::GetCursorPos,
    };
    let mut location = POINT { x: 0, y: 0 };
    // SAFETY: the pointer is to a live variable.
    if unsafe { GetCursorPos(&mut location) } == 0 {
        return None;
    }
    // SAFETY: takes no pointers.
    let monitor = unsafe { MonitorFromPoint(location, MONITOR_DEFAULTTOPRIMARY) };
    Some(DisplayId::new(monitor as u64))
}

/// GPUI sees all monitors of an X11 screen as one display.
#[cfg(not(any(target_os = "macos", windows)))]
fn display_with_mouse() -> Option<DisplayId> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    #[test]
    fn hotkeys_are_written_like_key_bindings() {
        let key = |modifiers, code| Ok(Some(HotKey::new(Some(modifiers), code)));
        assert_eq!(parse_hotkey("alt-space"), key(Modifiers::ALT, Code::Space));
        assert_eq!(
            parse_hotkey("ctrl-`"),
            key(Modifiers::CONTROL, Code::Backquote)
        );
        assert_eq!(parse_hotkey("ctrl--"), key(Modifiers::CONTROL, Code::Minus));
        assert_eq!(
            parse_hotkey("cmd-shift-k"),
            key(Modifiers::META | Modifiers::SHIFT, Code::KeyK)
        );
        assert_eq!(parse_hotkey("f12"), key(Modifiers::empty(), Code::F12));
        assert_eq!(parse_hotkey("none"), Ok(None));
        for wrong in ["", "alt", "alt-", "alt-nothing", "space", "shift-a"] {
            assert!(parse_hotkey(wrong).is_err(), "{wrong}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_stretches_it_along_its_edge() {
        let at = |position| {
            let (options, size) = attach(position, size(px(800.), px(100.)));
            (options.anchor, size)
        };
        let all = Anchor::all();
        assert_eq!(
            at(QuickTerminalPosition::Top),
            (all - Anchor::BOTTOM, size(px(0.), px(100.)))
        );
        assert_eq!(
            at(QuickTerminalPosition::Bottom),
            (all - Anchor::TOP, size(px(0.), px(100.)))
        );
        assert_eq!(
            at(QuickTerminalPosition::Left),
            (all - Anchor::RIGHT, size(px(800.), px(0.)))
        );
        assert_eq!(
            at(QuickTerminalPosition::Right),
            (all - Anchor::LEFT, size(px(800.), px(0.)))
        );
    }

    #[test]
    fn it_covers_its_part_of_the_screen() {
        let bounds =
            |x, y, width, height| Bounds::new(point(px(x), px(y)), size(px(width), px(height)));
        let at = |position| {
            let settings = QuickTerminal {
                position,
                size: 0.25,
                ..Default::default()
            };
            place(bounds(100., 40., 800., 400.), &settings)
        };
        assert_eq!(
            at(QuickTerminalPosition::Top),
            bounds(100., 40., 800., 100.)
        );
        assert_eq!(
            at(QuickTerminalPosition::Bottom),
            bounds(100., 340., 800., 100.)
        );
        assert_eq!(
            at(QuickTerminalPosition::Left),
            bounds(100., 40., 200., 400.)
        );
        assert_eq!(
            at(QuickTerminalPosition::Right),
            bounds(700., 40., 200., 400.)
        );
    }
}
