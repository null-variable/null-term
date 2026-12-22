//! Turns the key bindings in the settings into GPUI's.

use crate::{gui::Quit, workspace::*};
use config::{Command, Config};
use gpui::{Action, App, KeyBinding, Keystroke, NoAction};
use terminal_view::{
    Copy, DecreaseFontSize, Find, IncreaseFontSize, Paste, ResetFontSize, SendText,
};

/// Keys with a name, besides F1 to F35. Others are named by the character they type.
const NAMED_KEYS: [&str; 15] = [
    "space",
    "tab",
    "enter",
    "escape",
    "backspace",
    "delete",
    "insert",
    "home",
    "end",
    "pageup",
    "pagedown",
    "left",
    "right",
    "up",
    "down",
];

/// Binds the default keys.
pub fn init(cx: &mut App) {
    let keys = load(&Config::default().keybindings, cx).expect("the default keymap is valid");
    apply(keys, cx);
}

/// Replaces every binding.
pub fn apply(keys: Vec<KeyBinding>, cx: &mut App) {
    cx.clear_key_bindings();
    cx.bind_keys(keys);
}

/// The error is one line to show the user.
pub fn load(keys: &[config::KeyBinding], cx: &App) -> Result<Vec<KeyBinding>, String> {
    keys.iter()
        .map(|binding| {
            let key = &binding.key;
            let action = match &binding.command {
                Command::Action(name) => action(name)
                    .ok_or_else(|| format!("config.toml: there is no action \"{name}\""))?,
                Command::SendText(text) => Box::new(SendText(text.clone())),
            };
            // Without a context, a later binding wins wherever the keyboard is.
            let loaded = KeyBinding::load(key, action, None, false, None, cx)
                .map_err(|_| format!("config.toml: \"{key}\" is not a key"))?;
            if loaded.keystrokes().is_empty() {
                return Err("config.toml: a key binding has an empty key".into());
            }
            for keystroke in loaded.keystrokes() {
                check(keystroke.inner())
                    .map_err(|problem| format!("config.toml: \"{key}\" {problem}"))?;
            }
            Ok(loaded)
        })
        .collect()
}

/// Finds keys that GPUI accepts but never reports.
fn check(keystroke: &Keystroke) -> Result<(), &'static str> {
    let key = keystroke.key.as_str();
    let mut chars = key.chars();
    if let (Some(char), None) = (chars.next(), chars.next()) {
        let is_symbol = char.to_lowercase().eq(char.to_uppercase());
        if keystroke.modifiers.shift && is_symbol {
            return Err("must name the symbol that Shift types, like cmd-{ for Cmd+Shift+[");
        }
        return Ok(());
    }
    let function_key = key
        .strip_prefix('f')
        .and_then(|number| number.parse::<u8>().ok());
    if NAMED_KEYS.contains(&key) || function_key.is_some_and(|number| (1..=35).contains(&number)) {
        Ok(())
    } else {
        Err("is not a key; write it like cmd-shift-d")
    }
}

fn action(name: &str) -> Option<Box<dyn Action>> {
    Some(match name {
        // Leaves the key to the program.
        "none" => Box::new(NoAction {}),
        "app::quit" => Box::new(Quit),
        "window::new" => Box::new(NewWindow),
        "tab::new" => Box::new(NewTab),
        "tab::next" => Box::new(NextTab),
        "tab::previous" => Box::new(PreviousTab),
        "pane::close" => Box::new(ClosePane),
        "pane::split_right" => Box::new(SplitRight),
        "pane::split_down" => Box::new(SplitDown),
        "pane::focus_left" => Box::new(FocusLeft),
        "pane::focus_right" => Box::new(FocusRight),
        "pane::focus_up" => Box::new(FocusUp),
        "pane::focus_down" => Box::new(FocusDown),
        "terminal::copy" => Box::new(Copy),
        "terminal::paste" => Box::new(Paste),
        "terminal::find" => Box::new(Find),
        "terminal::increase_font_size" => Box::new(IncreaseFontSize),
        "terminal::decrease_font_size" => Box::new(DecreaseFontSize),
        "terminal::reset_font_size" => Box::new(ResetFontSize),
        _ => {
            let number = name.strip_prefix("tab::activate_")?.parse::<usize>().ok()?;
            let numbers = 1..=9;
            numbers
                .contains(&number)
                .then(|| Box::new(ActivateTab(number - 1)))?
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    fn mistakes_are_explained(cx: &mut TestAppContext) {
        let load = |key: &str, action: &str| {
            let binding = config::KeyBinding {
                key: key.into(),
                command: Command::Action(action.into()),
            };
            cx.update(|cx| load(&[binding], cx).map(|_| ()))
        };
        for key in [
            "cmd-d",
            "ctrl-shift-tab",
            "f35",
            "ctrl-a c",
            "cmd--",
            "cmd-{",
        ] {
            assert_eq!(load(key, "none"), Ok(()), "{key}");
        }
        for (key, action, expected) in [
            ("cmd-d", "pane::split", "no action \"pane::split\""),
            ("cmd-0", "tab::activate_0", "no action \"tab::activate_0\""),
            ("", "none", "empty key"),
            ("cmd+d", "none", "\"cmd+d\" is not a key"),
            ("cmd-d-e", "none", "\"cmd-d-e\" is not a key"),
            ("f36", "none", "\"f36\" is not a key"),
        ] {
            let error = load(key, action).unwrap_err();
            assert!(error.contains(expected), "{error:?} lacks {expected:?}");
        }
        // Windows translates these itself.
        if !cfg!(windows) {
            let error = load("cmd-shift-[", "none").unwrap_err();
            assert!(error.contains("Shift types"), "{error:?}");
        }
    }
}
