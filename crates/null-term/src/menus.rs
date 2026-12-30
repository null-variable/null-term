//! The menu bar of macOS.

use crate::{
    gui::{CheckForUpdates, Quit, QuitAll},
    workspace::*,
};
use gpui::{App, Menu, MenuItem, SystemMenuType};
use terminal_view::{Copy, DecreaseFontSize, Find, IncreaseFontSize, Paste, ResetFontSize};

/// Call again when the keys change.
pub fn set(cx: &mut App) {
    // Other systems have no place for it.
    if cfg!(target_os = "macos") {
        cx.set_menus(menus());
    }
}

fn menus() -> [Menu; 6] {
    let line = MenuItem::separator;
    [
        Menu::new("null-term").items([
            MenuItem::action("About null-term", About),
            MenuItem::action("Check for Updates…", CheckForUpdates),
            line(),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::action("Open config.toml", OpenSettingsFile),
            line(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            line(),
            MenuItem::action("Quit null-term", Quit),
            MenuItem::action("Quit and End All Sessions", QuitAll),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Window", NewWindow),
            MenuItem::action("New Tab", NewTab),
            MenuItem::action("New Tab with Another Shell…", ChooseShell),
            MenuItem::action("New SSH Connection…", AddHost),
            line(),
            MenuItem::action("Rename Tab…", RenameTab),
            MenuItem::action("Close Pane", ClosePane),
        ]),
        Menu::new("Edit").items([
            MenuItem::action("Copy", Copy),
            MenuItem::action("Paste", Paste),
            line(),
            MenuItem::action("Find…", Find),
        ]),
        Menu::new("View").items([
            MenuItem::action("Command Palette…", TogglePalette),
            line(),
            MenuItem::action("Sidebar", ToggleSidebar),
            MenuItem::action("File Panel", ToggleFilePanel),
            MenuItem::action("Changes Panel", ToggleChanges),
            MenuItem::action("Commits Panel", ToggleCommits),
            MenuItem::action("Agent Panel", ToggleAgentPanel),
            MenuItem::action("Agent Usage Panel", ToggleUsage),
            line(),
            MenuItem::action("Select Theme…", SelectTheme),
            MenuItem::action("Increase Font Size", IncreaseFontSize),
            MenuItem::action("Decrease Font Size", DecreaseFontSize),
            MenuItem::action("Reset Font Size", ResetFontSize),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Split Right", SplitRight),
            MenuItem::action("Split Down", SplitDown),
            MenuItem::action("Move Pane to New Window", MoveToNewWindow),
            line(),
            MenuItem::action("Next Tab", NextTab),
            MenuItem::action("Previous Tab", PreviousTab),
        ]),
        Menu::new("Help").items([MenuItem::action("null-term Help", OpenHelp)]),
    ]
}
