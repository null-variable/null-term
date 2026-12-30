//! Turns the key bindings in the settings into GPUI's.

use crate::{
    gui::{CheckForUpdates, Quit, QuitAll, Restart},
    menus,
    workspace::*,
};
use config::{Command, Config};
use gpui::{Action, App, KeyBinding, Keystroke, NoAction};
use terminal_view::{
    Copy, CopyCommandOutput, DecreaseFontSize, Find, IncreaseFontSize, InsertCommand, NextCommand,
    Paste, PreviousCommand, ResetFontSize, SendText,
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

/// The actions in the command palette, by name, with their titles.
const COMMANDS: [(&str, &str); 60] = [
    ("window::new", "Window: New"),
    ("tab::new", "Tab: New"),
    ("tab::new_with_shell", "Tab: New with Another Shell"),
    ("tab::rename", "Tab: Rename"),
    ("tab::next", "Tab: Next"),
    ("tab::previous", "Tab: Previous"),
    ("tab::activate_1", "Tab: Go to Tab 1"),
    ("tab::activate_2", "Tab: Go to Tab 2"),
    ("tab::activate_3", "Tab: Go to Tab 3"),
    ("tab::activate_4", "Tab: Go to Tab 4"),
    ("tab::activate_5", "Tab: Go to Tab 5"),
    ("tab::activate_6", "Tab: Go to Tab 6"),
    ("tab::activate_7", "Tab: Go to Tab 7"),
    ("tab::activate_8", "Tab: Go to Tab 8"),
    ("tab::activate_9", "Tab: Go to Tab 9"),
    ("pane::split_right", "Pane: Split Right"),
    ("pane::split_down", "Pane: Split Down"),
    ("pane::close", "Pane: Close"),
    ("pane::move_to_new_window", "Pane: Move to New Window"),
    ("pane::broadcast", "Pane: Toggle Broadcast Input in Tab"),
    (
        "pane::broadcast_select",
        "Pane: Add to or Remove from Broadcast",
    ),
    ("pane::broadcast_tag", "Pane: Broadcast to Hosts by Tag"),
    ("pane::record", "Pane: Start or Stop Recording"),
    ("recording::play", "Recording: Play"),
    ("recording::export", "Recording: Export without Secrets"),
    ("pane::focus_left", "Pane: Focus Left"),
    ("pane::focus_right", "Pane: Focus Right"),
    ("pane::focus_up", "Pane: Focus Up"),
    ("pane::focus_down", "Pane: Focus Down"),
    ("terminal::copy", "Terminal: Copy"),
    (
        "terminal::copy_command_output",
        "Terminal: Copy Command Output",
    ),
    ("terminal::insert_command", "Terminal: Insert Command Again"),
    ("terminal::paste", "Terminal: Paste"),
    ("terminal::find", "Terminal: Find"),
    (
        "terminal::previous_command",
        "Terminal: Go to Previous Command",
    ),
    ("terminal::next_command", "Terminal: Go to Next Command"),
    (
        "terminal::increase_font_size",
        "Terminal: Increase Font Size",
    ),
    (
        "terminal::decrease_font_size",
        "Terminal: Decrease Font Size",
    ),
    ("terminal::reset_font_size", "Terminal: Reset Font Size"),
    ("quick_terminal::toggle", "Quick Terminal: Toggle"),
    ("theme::select", "Theme: Select"),
    ("theme::next", "Theme: Next"),
    ("theme::previous", "Theme: Previous"),
    ("host::add", "SSH: New Connection"),
    ("worktree::add", "Worktree: New"),
    ("agent::new", "Agent: New"),
    ("agent::send", "Agent: Send Selection or Last Command"),
    ("sidebar::toggle", "Sidebar: Toggle"),
    ("files::toggle", "File Panel: Toggle"),
    ("changes::toggle", "Changes Panel: Toggle"),
    ("commits::toggle", "Commits Panel: Toggle"),
    ("agent::toggle", "Agent Panel: Toggle"),
    ("usage::toggle", "Agent Usage Panel: Toggle"),
    ("settings::open", "Settings: Open"),
    ("settings::open_file", "Settings: Open config.toml"),
    ("app::about", "App: About null-term"),
    ("app::check_for_updates", "App: Check for Updates"),
    ("app::restart", "App: Restart"),
    ("app::quit", "App: Quit"),
    ("app::quit_all", "App: Quit and End All Sessions"),
];

/// Binds the default keys.
pub fn init(cx: &mut App) {
    let keys = load(&Config::default().keybindings, cx).expect("the default keymap is valid");
    apply(keys, cx);
}

/// Replaces every binding.
pub fn apply(keys: Vec<KeyBinding>, cx: &mut App) {
    cx.clear_key_bindings();
    cx.bind_keys(crate::file_view::keys(cx));
    cx.bind_keys(keys);
    // They show the keys.
    menus::set(cx);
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

/// The titles and actions for the command palette.
pub fn commands() -> impl Iterator<Item = (&'static str, Box<dyn Action>)> {
    COMMANDS
        .iter()
        .filter_map(|(name, title)| Some((*title, action(name)?)))
}

/// The names and titles of all actions that a key can have.
pub fn titles() -> impl Iterator<Item = (&'static str, &'static str)> {
    let palette = ("palette::toggle", "Command Palette: Toggle");
    COMMANDS.into_iter().chain([palette])
}

fn action(name: &str) -> Option<Box<dyn Action>> {
    Some(match name {
        // Leaves the key to the program.
        "none" => Box::new(NoAction {}),
        "app::quit" => Box::new(Quit),
        "app::quit_all" => Box::new(QuitAll),
        "app::about" => Box::new(About),
        "app::check_for_updates" => Box::new(CheckForUpdates),
        "app::restart" => Box::new(Restart),
        "palette::toggle" => Box::new(TogglePalette),
        "quick_terminal::toggle" => Box::new(ToggleQuickTerminal),
        "theme::select" => Box::new(SelectTheme),
        "theme::next" => Box::new(NextTheme),
        "theme::previous" => Box::new(PreviousTheme),
        "host::add" => Box::new(AddHost),
        "worktree::add" => Box::new(AddWorktree),
        "agent::new" => Box::new(NewAgent),
        "agent::send" => Box::new(SendToAgent),
        "sidebar::toggle" => Box::new(ToggleSidebar),
        "files::toggle" => Box::new(ToggleFilePanel),
        "changes::toggle" => Box::new(ToggleChanges),
        "commits::toggle" => Box::new(ToggleCommits),
        "agent::toggle" => Box::new(ToggleAgentPanel),
        "usage::toggle" => Box::new(ToggleUsage),
        "settings::open" => Box::new(OpenSettings),
        "settings::open_file" => Box::new(OpenSettingsFile),
        "window::new" => Box::new(NewWindow),
        "tab::new" => Box::new(NewTab),
        "tab::new_with_shell" => Box::new(ChooseShell),
        "tab::rename" => Box::new(RenameTab),
        "tab::next" => Box::new(NextTab),
        "tab::previous" => Box::new(PreviousTab),
        "pane::close" => Box::new(ClosePane),
        "pane::split_right" => Box::new(SplitRight),
        "pane::split_down" => Box::new(SplitDown),
        "pane::move_to_new_window" => Box::new(MoveToNewWindow),
        "pane::broadcast" => Box::new(ToggleBroadcast),
        "pane::broadcast_select" => Box::new(SelectForBroadcast),
        "pane::broadcast_tag" => Box::new(ChooseBroadcastTag),
        "pane::record" => Box::new(ToggleRecording),
        "recording::play" => Box::new(ChooseRecording),
        "recording::export" => Box::new(ChooseExport),
        "pane::focus_left" => Box::new(FocusLeft),
        "pane::focus_right" => Box::new(FocusRight),
        "pane::focus_up" => Box::new(FocusUp),
        "pane::focus_down" => Box::new(FocusDown),
        "terminal::copy" => Box::new(Copy),
        "terminal::copy_command_output" => Box::new(CopyCommandOutput),
        "terminal::insert_command" => Box::new(InsertCommand),
        "terminal::paste" => Box::new(Paste),
        "terminal::find" => Box::new(Find),
        "terminal::previous_command" => Box::new(PreviousCommand),
        "terminal::next_command" => Box::new(NextCommand),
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

    #[test]
    fn the_palette_has_every_default_action() {
        assert_eq!(commands().count(), COMMANDS.len(), "a name has no action");
        for binding in Config::default().keybindings {
            let Command::Action(name) = binding.command else {
                continue;
            };
            let listed = COMMANDS.iter().any(|(command, _)| *command == name);
            assert!(listed || name == "palette::toggle", "{name} has no title");
        }
    }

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
