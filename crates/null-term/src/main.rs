mod gui;
mod keymap;
mod notifications;
mod palette;
mod picture;
mod quick;
mod settings;
mod tabs;
mod windows;
mod workspace;

use anyhow::{Context, Error, Result, bail};
use ipc::Listener;
use std::{io::ErrorKind, path::Path};

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => gui::run(),
        ["mux"] => run_mux(),
        ["theme", "import", file] => import_theme(Path::new(file)),
        ["theme", "export", name, format] => export_theme(name, format),
        ["config", "schema"] => {
            print!("{}", config::schema());
            Ok(())
        }
        _ => bail!(
            "usage: null-term [mux | theme import <file> | theme export <name> <format> | config schema]"
        ),
    }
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

fn run_mux() -> Result<()> {
    // Leave the session of the terminal that started the GUI, so closing it does not end the mux.
    // Fails when run directly from a shell, where staying attached is what the user wants.
    #[cfg(unix)]
    let _ = rustix::process::setsid();

    let socket = ipc::socket_path()?;
    match Listener::bind(&socket) {
        Ok(listener) => mux::serve(listener, socket, mux::REATTACH_GRACE),
        // Another GUI started one at the same moment. Both can use it.
        Err(error) if error.kind() == ErrorKind::AddrInUse => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}
