//! The number of agents that wait for the user, on the icon of the app in the Dock or taskbar.

use crate::{windows::Programs, workspace::Workspace};
use gpui::{App, AsyncApp, WindowHandle};
use mux_protocol::{AgentState, Subject, WindowId};

/// `askers` are those who wait for a permission. One that also shows as waiting counts once.
pub fn waiting<'a>(programs: &Programs, askers: impl Iterator<Item = &'a Subject>) -> usize {
    let is_waiting = |state| {
        matches!(
            state,
            AgentState::WaitingInput | AgentState::WaitingApproval
        )
    };
    let mut agents: Vec<Subject> = programs
        .iter()
        .filter(|(_, program)| {
            let agent = program.agent.as_ref();
            agent.is_some_and(|agent| is_waiting(agent.state))
        })
        .map(|(pane, _)| Subject::Pane(*pane))
        .collect();
    for asker in askers {
        if !agents.contains(asker) {
            agents.push(asker.clone());
        }
    }
    agents.len()
}

#[cfg(target_os = "macos")]
pub struct Badge;

#[cfg(target_os = "macos")]
impl Badge {
    pub fn new(_: &App) -> Self {
        Self
    }

    pub fn show(&self, count: usize, _: &[(WindowId, WindowHandle<Workspace>)], _: &mut AsyncApp) {
        // Tests run on other threads.
        let Some(main_thread) = objc2::MainThreadMarker::new() else {
            return;
        };
        let label = (count > 0).then(|| objc2_foundation::NSString::from_str(&count.to_string()));
        let app = objc2_app_kit::NSApplication::sharedApplication(main_thread);
        app.dockTile().setBadgeLabel(label.as_deref());
    }
}

/// Docks such as those of Ubuntu and KDE listen for this signal. Others ignore it.
#[cfg(not(any(target_os = "macos", windows)))]
pub struct Badge(futures::channel::mpsc::UnboundedSender<usize>);

#[cfg(not(any(target_os = "macos", windows)))]
impl Badge {
    pub fn new(cx: &App) -> Self {
        use futures::StreamExt;

        let (sender, mut counts) = futures::channel::mpsc::unbounded();
        cx.background_executor()
            .spawn(async move {
                // Docks forget the number when the connection that sent it ends.
                let mut connection = None;
                while let Some(count) = counts.next().await {
                    if let Err(error) = send(&mut connection, count).await {
                        eprintln!("could not show a number on the icon: {error}");
                        return;
                    }
                }
            })
            .detach();
        Self(sender)
    }

    pub fn show(&self, count: usize, _: &[(WindowId, WindowHandle<Workspace>)], _: &mut AsyncApp) {
        if !cfg!(test) {
            let _ = self.0.unbounded_send(count);
        }
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
async fn send(
    connection: &mut Option<ashpd::zbus::Connection>,
    count: usize,
) -> ashpd::zbus::Result<()> {
    use ashpd::zbus::{Connection, zvariant::Value};
    use std::collections::HashMap;

    let connection = match connection {
        Some(connection) => connection,
        None => connection.insert(Connection::session().await?),
    };
    let app = format!("application://{}.desktop", crate::notifications::APP_ID);
    let changes = HashMap::from([
        ("count", Value::from(count as i64)),
        ("count-visible", Value::from(count > 0)),
    ]);
    connection
        .emit_signal(
            None::<&str>,
            "/com/nullvariable/nullterm",
            "com.canonical.Unity.LauncherEntry",
            "Update",
            &(app, changes),
        )
        .await
}

#[cfg(windows)]
pub struct Badge;

#[cfg(windows)]
impl Badge {
    pub fn new(_: &App) -> Self {
        Self
    }

    // shortcut: a window whose taskbar button is not there yet gets the number with the next change.
    pub fn show(
        &self,
        count: usize,
        windows: &[(WindowId, WindowHandle<Workspace>)],
        cx: &mut AsyncApp,
    ) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};

        for (_, handle) in windows {
            let window = handle.update(cx, |_, window, _| {
                // Windows in tests have no handle.
                match HasWindowHandle::window_handle(window).ok()?.as_raw() {
                    RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
                    _ => None,
                }
            });
            if let Ok(Some(window)) = window
                && let Err(error) = overlay(window, count)
            {
                eprintln!("could not show a number on the icon: {error}");
            }
        }
    }
}

#[cfg(windows)]
fn overlay(window: isize, count: usize) -> windows::core::Result<()> {
    use windows::{
        Win32::{
            Foundation::HWND,
            System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            UI::{
                Shell::{ITaskbarList3, TaskbarList},
                WindowsAndMessaging::{CreateIcon, DestroyIcon, HICON},
            },
        },
        core::HSTRING,
    };

    let window = HWND(window as *mut _);
    let text = HSTRING::from(format!("Agents that wait for you: {count}"));
    // SAFETY: GPUI has set up COM on this main thread and the window is live. The buffers have the
    // size that the icon needs, and the taskbar keeps a copy of the icon.
    unsafe {
        let taskbar: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
        taskbar.HrInit()?;
        if count == 0 {
            return taskbar.SetOverlayIcon(window, HICON::default(), &HSTRING::new());
        }
        let mask = [0; SIZE * SIZE / 8];
        let colors = picture(count);
        let side = SIZE as i32;
        let icon = CreateIcon(None, side, side, 1, 32, mask.as_ptr(), colors.as_ptr())?;
        let shown = taskbar.SetOverlayIcon(window, icon, &text);
        DestroyIcon(icon)?;
        shown
    }
}

#[cfg(any(windows, test))]
const SIZE: usize = 16;

/// A digit on a disc, as blue, green, red and alpha. There is only room for one, so 9 is the most.
#[cfg(any(windows, test))]
fn picture(count: usize) -> Vec<u8> {
    // Three dots in each of the five rows.
    const DIGITS: [[u8; 5]; 9] = [
        [0b010, 0b110, 0b010, 0b010, 0b111],
        [0b111, 0b001, 0b111, 0b100, 0b111],
        [0b111, 0b001, 0b111, 0b001, 0b111],
        [0b101, 0b101, 0b111, 0b001, 0b001],
        [0b111, 0b100, 0b111, 0b001, 0b111],
        [0b111, 0b100, 0b111, 0b101, 0b111],
        [0b111, 0b001, 0b001, 0b001, 0b001],
        [0b111, 0b101, 0b111, 0b101, 0b111],
        [0b111, 0b101, 0b111, 0b001, 0b111],
    ];
    let digit = DIGITS[count.clamp(1, 9) - 1];
    let mut picture = Vec::with_capacity(SIZE * SIZE * 4);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let is_digit = (5..11).contains(&x)
                && (3..13).contains(&y)
                && digit[(y - 3) / 2] >> (2 - (x - 5) / 2) & 1 == 1;
            let from_middle = |at: usize| (2 * at).abs_diff(SIZE - 1).pow(2);
            let is_disc = from_middle(x) + from_middle(y) <= SIZE * SIZE;
            picture.extend(match (is_digit, is_disc) {
                (true, _) => [0xff, 0xff, 0xff, 0xff],
                (false, true) => [0x2b, 0x2b, 0xd0, 0xff],
                (false, false) => [0; 4],
            });
        }
    }
    picture
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::windows::Program;
    use mux_protocol::AgentStatus;

    #[test]
    fn every_waiting_agent_counts_once() {
        let program = |state| Program {
            agent: Some(AgentStatus {
                state,
                app: None,
                message: String::new(),
            }),
            ..Default::default()
        };
        let programs = Programs::from([
            (1, program(AgentState::WaitingInput)),
            (2, program(AgentState::WaitingApproval)),
            (3, program(AgentState::Running)),
            (4, program(AgentState::Done)),
            (5, Program::default()),
        ]);
        assert_eq!(waiting(&programs, [].iter()), 2);
        let askers = [
            Subject::Pane(2),
            Subject::Pane(3),
            Subject::Client("codex".into()),
            Subject::Client("codex".into()),
            Subject::Chat(1),
        ];
        assert_eq!(waiting(&programs, askers.iter()), 5);
        assert_eq!(waiting(&Programs::new(), [].iter()), 0);
    }

    #[test]
    fn the_picture_shows_one_digit() {
        assert_eq!(picture(1).len(), SIZE * SIZE * 4);
        assert_ne!(picture(1), picture(2));
        assert_eq!(picture(9), picture(12));
        // Nothing in the corner.
        assert_eq!(picture(3)[..4], [0; 4]);
    }
}
