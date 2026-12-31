//! The icon in the menu bar or tray while sessions go on without the app. It has a process of its
//! own, which ends once a GUI attaches or the sessions are over.

use anyhow::{Context, Result};
use futures::{
    StreamExt,
    channel::{mpsc, oneshot},
};
use gpui::{QuitMode, WindowingRequest};
use ipc::Client;
use mux_protocol::{ClientRole, Event, EventKind, MuxError, PaneFilter, Request};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};
use tray_icon::{
    Icon, TrayIcon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem},
};

const ICON: &[u8] = include_bytes!("../../../assets/icons/png/null-term-32.png");
const OPEN: &str = "open";
const END: &str = "end";

enum Message {
    Chosen(String),
    /// A GUI attached, or the mux is gone.
    Over,
}

/// Shows the icon from a new process, as this one is about to end.
pub fn start() -> Result<()> {
    spawn(&program()?, &["tray"])
}

pub fn run() -> Result<()> {
    // Closing the terminal that the app was started from must not end it.
    #[cfg(unix)]
    let _ = rustix::process::setsid();
    // Asked now, as an update can replace the file.
    let program = program()?;
    let (sender, mut messages) = mpsc::unbounded();
    let events = sender.clone();
    let client = Client::connect(&ipc::socket_path()?, ClientRole::Cli, move |event| {
        if matches!(event, None | Some(Event::GuiAttached)) {
            let _ = events.unbounded_send(Message::Over);
        }
    })
    .context("could not reach null-term; is it running?")?;
    client.call(Request::Subscribe {
        panes: PaneFilter::All,
        events: vec![EventKind::GuiAttached],
    })?;
    let reopened = sender.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
        let _ = sender.unbounded_send(Message::Chosen(event.id.0));
    })));

    // Keeps it out of the Dock.
    let app = gpui_platform::application()
        .with_quit_mode(QuitMode::Explicit)
        .with_windowing(WindowingRequest::Headless);
    // macOS takes this process for the app, and asks it instead of starting another.
    app.on_reopen(move |_| {
        let _ = reopened.unbounded_send(Message::Chosen(OPEN.into()));
    });
    app.run(move |cx| {
        let icon = match icon() {
            Ok(icon) => icon,
            Err(error) => {
                eprintln!("could not show the icon: {error:#}");
                cx.quit();
                return;
            }
        };
        cx.spawn(async move |cx| {
            while let Some(message) = messages.next().await {
                match message {
                    Message::Over => break,
                    // The icon goes away once the new GUI has attached.
                    Message::Chosen(id) if id == OPEN => {
                        if let Err(error) = spawn(&program, &[]) {
                            eprintln!("{error:#}");
                        }
                    }
                    Message::Chosen(id) if id == END => {
                        if ends_programs(&client).await {
                            // Shows them and asks there.
                            if let Err(error) = spawn(&program, &["end"]) {
                                eprintln!("{error:#}");
                            }
                        } else {
                            // The mux ends the connection after this.
                            client.request(Request::Shutdown, |_| {});
                        }
                    }
                    Message::Chosen(_) => {}
                }
            }
            // Windows would leave it until the mouse passes over it.
            drop(icon);
            cx.update(|cx| cx.quit());
        })
        .detach();
    });
    Ok(())
}

/// Whether more than waiting shells would end with the sessions.
async fn ends_programs(client: &Client) -> bool {
    let (reply, response) = oneshot::channel();
    client.request(Request::CheckShutdown, move |result| {
        let _ = reply.send(result);
    });
    matches!(response.await, Ok(Err(MuxError::Busy { .. })))
}

fn icon() -> Result<TrayIcon> {
    let menu = Menu::with_items(&[
        &MenuItem::with_id(OPEN, "Open null-term", true, None),
        &MenuItem::with_id(END, "End All Sessions", true, None),
    ])?;
    let icon = TrayIconBuilder::new()
        .with_tooltip("null-term: sessions are running")
        .with_icon(picture()?)
        .with_menu(Box::new(menu))
        .build()?;
    Ok(icon)
}

fn picture() -> Result<Icon> {
    let picture = image::load_from_memory(ICON)?.into_rgba8();
    let (width, height) = picture.dimensions();
    Ok(Icon::from_rgba(picture.into_raw(), width, height)?)
}

/// The program inside an AppImage is gone once that quits.
fn program() -> Result<PathBuf> {
    #[cfg(target_os = "linux")]
    if let Some(path) = crate::update::appimage() {
        return Ok(path);
    }
    std::env::current_exe().context("could not find the path of null-term")
}

fn spawn(program: &Path, args: &[&str]) -> Result<()> {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("could not start {}", program.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_is_a_picture_that_trays_take() {
        picture().unwrap();
    }
}
