// Without this, Windows opens a console window next to the app's.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod agent_panel;
mod badge;
mod chats;
mod chrome;
mod eyedropper;
mod file_panel;
mod file_view;
mod font_picker;
#[cfg(all(test, unix))]
#[path = "../../transfer/tests/ftp_server/mod.rs"]
mod ftp_server;
mod gui;
mod host_form;
mod host_key;
mod key_file;
mod keymap;
mod keymap_editor;
mod mcp;
mod menus;
mod notifications;
mod palette;
mod password;
mod pdf_view;
mod permissions;
mod picture;
mod play;
mod quick;
mod recent;
mod remote;
mod remote_files;
mod settings;
mod settings_form;
mod settings_list;
mod settings_screen;
mod shells;
mod sidebar;
mod source_panel;
#[cfg(target_os = "macos")]
mod system_quit;
mod tabs;
mod teleport;
mod teleport_form;
mod theme_editor;
mod transfers;
mod tray;
mod update;
mod video_view;
mod windows;
mod workspace;
mod worktree_form;

use anyhow::{Context, Error, Result, bail};
use ipc::Client;
use mux_protocol::{ClientRole, MIN_PROTOCOL, PROTOCOL, Request};
use std::path::Path;

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    // The GUI stays out of the console, as closing that would end it.
    #[cfg(windows)]
    if !args.is_empty() {
        use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
        // SAFETY: takes no pointers. Fails when there is no console to print to.
        unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
    if let (Ok(trusted), [question]) = (std::env::var(host_key::TRUSTED_ENV), &args[..]) {
        return host_key::answer(&trusted, question);
    }
    if let (Ok(host), [question]) = (std::env::var(password::HOST_ENV), &args[..]) {
        return password::answer(&host, question);
    }
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => gui::run(None, false),
        ["remote", host] => gui::run(Some(host), false),
        // The icon in the tray has no window to ask in.
        ["end"] => gui::run(None, true),
        ["mux"] => headless::run_mux(),
        // The app starts it when it leaves sessions behind.
        ["tray"] => tray::run(),
        // Runs on a host, started by `ssh`.
        ["mux", "--stdio"] => headless::relay_mux(),
        // A mux of another version runs these to have this one go on with its sessions.
        #[cfg(unix)]
        ["mux", "--can-resume"] => mux::handoff::can_resume(std::io::stdin()),
        #[cfg(unix)]
        ["mux", "--resume", state] => {
            // SAFETY: only `mux::handoff` passes this, with a descriptor that it left open.
            unsafe { mux::handoff::resume(state.parse()?, mux::REATTACH_GRACE) }
        }
        // An update runs this in the new version before it offers to start that.
        ["--self-check"] => {
            println!("{} {MIN_PROTOCOL} {PROTOCOL}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        // The mux runs this in the replaced version when the new one does not come up.
        [update::ROLL_BACK, app, failed] => update::roll_back(Path::new(app), failed),
        ["play", file] => play::play(Path::new(file)),
        ["quick", "toggle"] => toggle_quick(),
        ["mcp"] => mcp::relay(None),
        ["mcp", "--client", name] => mcp::relay(Some(name)),
        ["mcp", "clients"] => mcp::list_clients(),
        ["mcp", "unpair", name] => mcp::unpair(name),
        ["mcp", "install", agent] => mcp::install(agent),
        ["cli"] => headless::call_tool(None, None),
        ["cli", "get", file] => headless::get(file),
        ["cli", "put"] => headless::put("."),
        ["cli", "put", folder] => headless::put(folder),
        ["cli", tool] => headless::call_tool(Some(tool), None),
        ["cli", tool, arguments] => headless::call_tool(Some(tool), Some(arguments)),
        ["theme", "import", file] => import_theme(Path::new(file)),
        ["theme", "export", name, format] => export_theme(name, format),
        ["config", "schema"] => {
            print!("{}", config::schema());
            Ok(())
        }
        _ => bail!(
            "usage: null-term [remote <host> | mux | play <file> | mcp | mcp install <claude | codex | cursor> | mcp clients | mcp unpair <name> | cli [<tool> [<arguments>]] | cli get <file> | cli put [<folder>] | quick toggle | theme import <file> | theme export <name> <format> | config schema]"
        ),
    }
}

/// For a key set in the desktop environment, as Wayland gives apps no global ones.
fn toggle_quick() -> Result<()> {
    let client = Client::connect(&ipc::socket_path()?, ClientRole::Cli, |_| {})
        .context("could not reach null-term; is it running?")?;
    client.call(Request::ToggleQuick)?;
    Ok(())
}

fn import_theme(file: &Path) -> Result<()> {
    let dir = config::dir().context("found no directory for the settings")?;
    let name = config::import_theme(file, &dir).map_err(Error::msg)?;
    println!("Imported. To use it, set this in config.toml:\n\n[appearance]\ntheme = \"{name}\"");
    Ok(())
}

/// Prints the theme, to be redirected to a file.
fn export_theme(name: &str, format: &str) -> Result<()> {
    let dir = config::dir().context("found no directory for the settings")?;
    let theme = config::export_theme(name, format, &dir).map_err(Error::msg)?;
    print!("{theme}");
    Ok(())
}
