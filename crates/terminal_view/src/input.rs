//! Turns keys, pastes and wheel steps into the bytes xterm would send.

use config::ConfirmPaste;
use gpui::{Keystroke, Modifiers, MouseButton};
use mux_protocol::Modes;

/// `None` leaves the key to the input method, which reports typed text separately.
pub fn key(keystroke: &Keystroke, modes: Modes) -> Option<Vec<u8>> {
    let mods = keystroke.modifiers;
    if mods.platform {
        return None;
    }
    let bytes = match keystroke.key.as_str() {
        "enter" => with_alt(mods, b"\r"),
        "escape" => with_alt(mods, b"\x1b"),
        "tab" if mods.shift => b"\x1b[Z".to_vec(),
        "tab" => with_alt(mods, b"\t"),
        "backspace" if mods.control => with_alt(mods, b"\x08"),
        "backspace" => with_alt(mods, b"\x7f"),
        "up" => cursor_key('A', mods, modes.app_cursor),
        "down" => cursor_key('B', mods, modes.app_cursor),
        "right" => cursor_key('C', mods, modes.app_cursor),
        "left" => cursor_key('D', mods, modes.app_cursor),
        "home" => cursor_key('H', mods, modes.app_cursor),
        "end" => cursor_key('F', mods, modes.app_cursor),
        "insert" => tilde_key(2, mods),
        "delete" => tilde_key(3, mods),
        "pageup" => tilde_key(5, mods),
        "pagedown" => tilde_key(6, mods),
        "f1" => cursor_key('P', mods, true),
        "f2" => cursor_key('Q', mods, true),
        "f3" => cursor_key('R', mods, true),
        "f4" => cursor_key('S', mods, true),
        "f5" => tilde_key(15, mods),
        "f6" => tilde_key(17, mods),
        "f7" => tilde_key(18, mods),
        "f8" => tilde_key(19, mods),
        "f9" => tilde_key(20, mods),
        "f10" => tilde_key(21, mods),
        "f11" => tilde_key(23, mods),
        "f12" => tilde_key(24, mods),
        name => return character(name, keystroke),
    };
    Some(bytes)
}

fn character(name: &str, keystroke: &Keystroke) -> Option<Vec<u8>> {
    let mods = keystroke.modifiers;
    let mut chars = if name == "space" { " " } else { name }.chars();
    let (c, None) = (chars.next()?, chars.next()) else {
        return None;
    };
    // AltGr arrives as Ctrl+Alt together with the character it types.
    if mods.control && !(mods.alt && keystroke.key_char.is_some()) {
        return Some(with_alt(mods, &[control(c)?]));
    }
    // Option types special characters on macOS.
    if mods.alt && !mods.control && !cfg!(target_os = "macos") {
        let c = if mods.shift {
            c.to_ascii_uppercase()
        } else {
            c
        };
        return Some(with_alt(mods, c.encode_utf8(&mut [0; 4]).as_bytes()));
    }
    None
}

fn control(c: char) -> Option<u8> {
    Some(match c.to_ascii_lowercase() {
        c @ ('a'..='z' | '[' | '\\' | ']' | '^' | '_') => c as u8 & 0x1f,
        ' ' | '@' | '2' => 0,
        c @ '3'..='7' => c as u8 - b'3' + 0x1b,
        '/' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

fn with_alt(mods: Modifiers, bytes: &[u8]) -> Vec<u8> {
    let prefix: &[u8] = if mods.alt { b"\x1b" } else { b"" };
    [prefix, bytes].concat()
}

/// xterm's modifier parameter, where 1 means none.
fn modifier_code(mods: Modifiers) -> u8 {
    1 + mods.shift as u8 + 2 * mods.alt as u8 + 4 * mods.control as u8
}

fn cursor_key(letter: char, mods: Modifiers, application: bool) -> Vec<u8> {
    match (modifier_code(mods), application) {
        (1, true) => format!("\x1bO{letter}"),
        (1, false) => format!("\x1b[{letter}"),
        (code, _) => format!("\x1b[1;{code}{letter}"),
    }
    .into_bytes()
}

fn tilde_key(number: u8, mods: Modifiers) -> Vec<u8> {
    match modifier_code(mods) {
        1 => format!("\x1b[{number}~"),
        code => format!("\x1b[{number};{code}~"),
    }
    .into_bytes()
}

/// Types a command without running it. `None` if the shell could take part of it as a key.
pub fn command(text: &str, modes: Modes) -> Option<Vec<u8>> {
    let text = text.trim_end();
    let is_key =
        |char: char| char.is_control() && !(modes.bracketed_paste && matches!(char, '\n' | '\t'));
    (!text.is_empty() && !text.contains(is_key)).then(|| paste(text, modes))
}

/// What to warn about before pasting, if anything.
pub fn paste_warning(text: &str, modes: Modes, confirm: ConfirmPaste) -> Option<&'static str> {
    if confirm == ConfirmPaste::Never {
        return None;
    }
    let is_break = |char| matches!(char, '\n' | '\r');
    if text.contains(|char: char| char.is_control() && !is_break(char) && char != '\t') {
        return Some("The text has control characters, which can act like keys.");
    }
    if !modes.bracketed_paste {
        return text
            .contains(is_break)
            .then_some("Each line break acts like Enter, so commands run right away.");
    }
    let several = text.trim_end_matches(is_break).contains(is_break);
    (several && confirm == ConfirmPaste::MultiLine).then_some("The text has several lines.")
}

pub fn paste(text: &str, modes: Modes) -> Vec<u8> {
    if modes.bracketed_paste {
        // Without escapes the text cannot end the bracket early.
        format!("\x1b[200~{}\x1b[201~", text.replace('\x1b', "")).into_bytes()
    } else {
        text.replace("\r\n", "\r").replace('\n', "\r").into_bytes()
    }
}

pub fn reports_mouse(modes: Modes) -> bool {
    modes.mouse_click || modes.mouse_drag || modes.mouse_motion
}

#[derive(Clone, Copy, PartialEq)]
pub enum Mouse {
    Press,
    Release,
    Move,
}

/// `None` when the program did not ask for this event. `cell` is the zero-based column and row.
pub fn mouse(
    event: Mouse,
    button: Option<MouseButton>,
    cell: (u16, u16),
    mods: Modifiers,
    modes: Modes,
) -> Option<Vec<u8>> {
    let wanted = match (event, button) {
        (Mouse::Move, None) => modes.mouse_motion,
        (Mouse::Move, Some(_)) => modes.mouse_drag || modes.mouse_motion,
        _ => reports_mouse(modes),
    };
    if !wanted {
        return None;
    }
    let button = match button {
        Some(MouseButton::Left) => 0,
        Some(MouseButton::Middle) => 1,
        Some(MouseButton::Right) => 2,
        Some(MouseButton::Navigate(_)) => return None,
        None => 3,
    };
    let motion = if event == Mouse::Move { 32 } else { 0 };
    let held = 4 * mods.shift as u8 + 8 * mods.alt as u8 + 16 * mods.control as u8;
    let released = event == Mouse::Release;
    Some(mouse_report(button + motion + held, released, cell, modes))
}

fn mouse_report(code: u8, released: bool, (col, row): (u16, u16), modes: Modes) -> Vec<u8> {
    if modes.mouse_sgr {
        let end = if released { 'm' } else { 'M' };
        return format!("\x1b[<{code};{};{}{end}", col + 1, row + 1).into_bytes();
    }
    // The old encoding does not tell which button was released, has one byte per coordinate and
    // cannot go past 222.
    let code = if released { code | 3 } else { code };
    let position = |n: u16| 33 + n.min(222) as u8;
    vec![0x1b, b'[', b'M', 32 + code, position(col), position(row)]
}

/// Wheel steps for programs that read them. `None` means the scrollback should move instead.
/// Positive `lines` move towards older output, and `cell` is the zero-based column and row.
pub fn wheel(lines: i32, cell: (u16, u16), modes: Modes) -> Option<Vec<u8>> {
    let up = lines > 0;
    let step = if reports_mouse(modes) {
        mouse_report(if up { 64 } else { 65 }, false, cell, modes)
    } else if modes.alt_screen && modes.alternate_scroll {
        let letter = if up { 'A' } else { 'B' };
        cursor_key(letter, Modifiers::default(), modes.app_cursor)
    } else {
        return None;
    };
    Some(step.repeat(lines.unsigned_abs() as usize))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(source: &'static str, modes: Modes) -> Option<String> {
        key(&Keystroke::parse(source).unwrap(), modes)
            .map(|bytes| String::from_utf8(bytes).unwrap())
    }

    #[test]
    fn keys_are_encoded_like_xterm() {
        for (source, expected) in [
            ("enter", "\r"),
            ("backspace", "\x7f"),
            ("shift-tab", "\x1b[Z"),
            ("ctrl-c", "\x03"),
            ("ctrl-space", "\0"),
            ("ctrl-[", "\x1b"),
            ("ctrl-alt-a", "\x1b\x01"),
            ("up", "\x1b[A"),
            ("ctrl-right", "\x1b[1;5C"),
            ("delete", "\x1b[3~"),
            ("shift-pageup", "\x1b[5;2~"),
            ("f1", "\x1bOP"),
            ("shift-f1", "\x1b[1;2P"),
            ("f12", "\x1b[24~"),
        ] {
            let sent = press(source, Modes::default());
            assert_eq!(sent.as_deref(), Some(expected), "{source}");
        }
        let app_cursor = Modes {
            app_cursor: true,
            ..Modes::default()
        };
        assert_eq!(press("up", app_cursor).as_deref(), Some("\x1bOA"));
        assert_eq!(press("shift-up", app_cursor).as_deref(), Some("\x1b[1;2A"));
    }

    #[test]
    fn text_and_app_shortcuts_are_left_alone() {
        for source in ["a", "shift-a", "space", "cmd-v", "cmd-enter"] {
            assert_eq!(press(source, Modes::default()), None, "{source}");
        }
    }

    #[test]
    fn risky_pastes_need_confirmation() {
        use ConfirmPaste::*;
        let plain = Modes::default();
        let bracketed = Modes {
            bracketed_paste: true,
            ..plain
        };
        // Whether each setting asks, in the order multi-line, when unsafe, never.
        for (text, modes, asks) in [
            ("ls\t한글", plain, [false, false, false]),
            ("ls\n", plain, [true, true, false]),
            ("ls\r", plain, [true, true, false]),
            ("ls\r\n", bracketed, [false, false, false]),
            ("a\nb", bracketed, [true, false, false]),
            ("a\x03", bracketed, [true, true, false]),
            ("\x1b[201~", bracketed, [true, true, false]),
        ] {
            let warns = |confirm| paste_warning(text, modes, confirm).is_some();
            assert_eq!([MultiLine, WhenUnsafe, Never].map(warns), asks, "{text:?}");
        }
    }

    #[test]
    fn pasted_text_cannot_leave_the_bracket() {
        let bracketed = Modes {
            bracketed_paste: true,
            ..Modes::default()
        };
        assert_eq!(
            paste("a\x1b[201~\nb", bracketed),
            b"\x1b[200~a[201~\nb\x1b[201~"
        );
        assert_eq!(paste("a\r\nb\nc", Modes::default()), b"a\rb\rc");
    }

    #[test]
    fn mouse_events_follow_the_requested_mode() {
        let click = Modes {
            mouse_click: true,
            mouse_sgr: true,
            ..Modes::default()
        };
        let drag = Modes {
            mouse_drag: true,
            ..click
        };
        let motion = Modes {
            mouse_motion: true,
            ..click
        };
        let old = Modes {
            mouse_sgr: false,
            ..click
        };
        let left = Some(MouseButton::Left);
        let right = Some(MouseButton::Right);
        let none = Modifiers::default();
        for (event, button, mods, modes, expected) in [
            (Mouse::Press, left, none, Modes::default(), None),
            (Mouse::Press, left, none, click, Some("\x1b[<0;5;10M")),
            (Mouse::Release, left, none, click, Some("\x1b[<0;5;10m")),
            (Mouse::Move, left, none, click, None),
            (
                Mouse::Press,
                right,
                Modifiers::control(),
                click,
                Some("\x1b[<18;5;10M"),
            ),
            (Mouse::Move, left, none, drag, Some("\x1b[<32;5;10M")),
            (Mouse::Move, None, none, drag, None),
            (Mouse::Move, None, none, motion, Some("\x1b[<35;5;10M")),
            (Mouse::Release, left, none, old, Some("\x1b[M#%*")),
        ] {
            let sent = mouse(event, button, (4, 9), mods, modes);
            assert_eq!(sent.as_deref(), expected.map(str::as_bytes), "{expected:?}");
        }
    }

    #[test]
    fn wheel_goes_to_whoever_handles_it() {
        let modes = Modes::default();
        assert_eq!(wheel(3, (0, 0), modes), None);
        let pager = Modes {
            alt_screen: true,
            alternate_scroll: true,
            ..modes
        };
        assert_eq!(wheel(-2, (0, 0), pager).unwrap(), b"\x1b[B\x1b[B");
        let mouse = Modes {
            mouse_click: true,
            mouse_sgr: true,
            ..pager
        };
        assert_eq!(wheel(1, (4, 9), mouse).unwrap(), b"\x1b[<64;5;10M");
        let old_mouse = Modes {
            mouse_sgr: false,
            ..mouse
        };
        assert_eq!(
            wheel(1, (0, 500), old_mouse).unwrap(),
            b"\x1b[M\x60\x21\xff"
        );
    }

    #[test]
    fn commands_are_typed_but_never_run() {
        let plain = Modes::default();
        let bracketed = Modes {
            bracketed_paste: true,
            ..plain
        };
        assert_eq!(command("ls 한글\n", plain).unwrap(), "ls 한글".as_bytes());
        assert_eq!(
            command("a\n\tb", bracketed).unwrap(),
            b"\x1b[200~a\n\tb\x1b[201~"
        );
        for (text, modes) in [
            ("a\nb", plain),
            ("a\rb", bracketed),
            ("a\x03", bracketed),
            ("\n", bracketed),
        ] {
            assert_eq!(command(text, modes), None, "{text:?}");
        }
    }
}
