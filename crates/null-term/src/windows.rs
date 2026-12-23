//! Keeps one GUI window open for each of the mux's windows.

use crate::workspace::{TAB_BAR_HEIGHT, Workspace};
use config::Titlebar;
use futures::{StreamExt, channel::mpsc::UnboundedReceiver};
use gpui::{
    App, AppContext, AsyncApp, Bounds, Pixels, TitlebarOptions, WindowBounds, WindowDecorations,
    WindowHandle, WindowOptions, point, px, size,
};
use ipc::Client;
use mux_protocol::{Event, PaneId, PaneInfo, Tab, WindowId};
use std::{collections::HashMap, path::PathBuf, sync::Arc};

pub type Events = UnboundedReceiver<Option<Event>>;
pub type Programs = HashMap<PaneId, Program>;

/// What is known about the program in a pane.
#[derive(Clone, Default)]
pub struct Program {
    pub title: String,
    pub name: String,
    pub cwd: Option<PathBuf>,
}

struct Windows {
    client: Arc<Client>,
    open: Vec<(WindowId, WindowHandle<Workspace>)>,
    programs: Programs,
}

/// `events` yields what [`Client::connect`] reported, ending with `None`.
pub fn open(
    client: Arc<Client>,
    (tabs, panes): (Vec<Tab>, Vec<PaneInfo>),
    mut events: Events,
    cx: &mut App,
) {
    let mut windows = Windows {
        client,
        open: Vec::new(),
        programs: panes
            .into_iter()
            .map(|pane| {
                let (title, name, cwd) = (pane.title, pane.process, pane.cwd);
                (pane.id, Program { title, name, cwd })
            })
            .collect(),
    };
    cx.spawn(async move |cx| {
        windows.arrange(tabs, cx).await;
        if windows.open.is_empty() {
            cx.update(|cx| cx.quit());
            return;
        }
        cx.update(|cx| cx.activate(true));
        // Events wait while a window opens, so a new window misses none.
        while let Some(event) = events.next().await {
            windows.handle_event(event, cx).await;
        }
    })
    .detach();
}

/// Shows frames as soon as they are drawn. GPUI already draws in step with the display, so waiting
/// for it again when presenting only delays the echo of a key.
#[cfg(target_os = "macos")]
fn present_without_waiting(window: &gpui::Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    // Windows in tests have no handle.
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return;
    };
    // SAFETY: the handle is the view of a live window, and GPUI runs on the main thread.
    let view = unsafe { handle.ns_view.cast::<objc2_app_kit::NSView>().as_ref() };
    let layer = view.layer();
    match layer
        .as_deref()
        .and_then(|layer| layer.downcast_ref::<objc2_quartz_core::CAMetalLayer>())
    {
        Some(layer) => layer.setDisplaySyncEnabled(false),
        None => eprintln!("the window has no Metal layer, so keys may echo late"),
    }
}

/// Stops animations when the system settings ask for less motion.
#[cfg(target_os = "macos")]
fn follow_motion_setting(cx: &mut App) {
    let workspace = objc2_app_kit::NSWorkspace::sharedWorkspace();
    cx.set_reduce_motion(workspace.accessibilityDisplayShouldReduceMotion());
}

impl Windows {
    async fn handle_event(&mut self, event: Option<Event>, cx: &mut AsyncApp) {
        if let Some(Event::LayoutChanged { tabs }) = event {
            self.arrange(tabs, cx).await;
            return;
        }
        match &event {
            Some(Event::TitleChanged { pane, title }) => {
                self.programs.entry(*pane).or_default().title = title.clone();
            }
            Some(Event::ProcessChanged { pane, name }) => {
                self.programs.entry(*pane).or_default().name = name.clone();
            }
            Some(Event::CwdChanged { pane, cwd }) => {
                self.programs.entry(*pane).or_default().cwd = Some(cwd.clone());
            }
            _ => {}
        }
        for (_, handle) in &self.open {
            // Fails only for a window that has just closed.
            let _ = handle.update(cx, |workspace, window, cx| {
                workspace.handle_event(&event, window, cx);
            });
        }
    }

    async fn arrange(&mut self, tabs: Vec<Tab>, cx: &mut AsyncApp) {
        let panes: Vec<_> = tabs.iter().flat_map(|tab| tab.layout.panes()).collect();
        self.programs.retain(|pane, _| panes.contains(pane));
        let mut layout: Vec<(WindowId, Vec<Tab>)> = Vec::new();
        for tab in tabs {
            match layout.iter_mut().find(|(id, _)| *id == tab.window) {
                Some((_, tabs)) => tabs.push(tab),
                None => layout.push((tab.window, vec![tab])),
            }
        }
        // New windows open before old ones close, because closing the last window quits.
        let (kept, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|(open, _)| layout.iter().any(|(id, _)| id == open));
        self.open = kept;
        for (id, tabs) in layout {
            let handle = self.open.iter().find(|(open, _)| *open == id);
            if let Some((_, handle)) = handle {
                let programs = &self.programs;
                let _ = handle.update(cx, |workspace, window, cx| {
                    workspace.set_tabs(tabs, programs, window, cx);
                });
            } else {
                self.open_window(id, tabs, cx).await;
            }
        }
        for (_, handle) in gone {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    /// After a failure, the next layout change tries again.
    async fn open_window(&mut self, id: WindowId, tabs: Vec<Tab>, cx: &mut AsyncApp) {
        // GPUI places later windows next to the active one.
        let first = self.open.is_empty();
        let bounds = first.then(|| WindowBounds::Windowed(cx.update(|cx| first_bounds(cx))));
        let titlebar = cx.update(|cx| terminal_view::appearance(cx).window.titlebar);
        let is_native = titlebar == Titlebar::Native;
        // In the middle of the tab bar.
        let buttons = point(px(12.), px((TAB_BAR_HEIGHT - 14.) / 2.));
        let options = WindowOptions {
            window_bounds: bounds,
            titlebar: Some(TitlebarOptions {
                title: Some("null-term".into()),
                appears_transparent: !is_native,
                traffic_light_position: (titlebar == Titlebar::Integrated).then_some(buttons),
            }),
            app_owns_titlebar_drag: !is_native,
            window_decorations: (!is_native).then_some(WindowDecorations::Client),
            ..Default::default()
        };
        let client = self.client.clone();
        let programs = self.programs.clone();
        let opening = cx.open_window(options, move |window, cx| {
            #[cfg(target_os = "macos")]
            present_without_waiting(window);
            #[cfg(target_os = "macos")]
            if titlebar == Titlebar::Hidden {
                window.set_native_titlebar_visibility(false);
            }
            cx.new(|cx| {
                // The setting may have changed while another app was in front.
                #[cfg(target_os = "macos")]
                cx.observe_window_activation(window, |_, _, cx| follow_motion_setting(cx))
                    .detach();
                Workspace::new(client, id, titlebar, tabs, &programs, window, cx)
            })
        });
        match opening.await {
            Ok(handle) => self.open.push((id, handle)),
            Err(error) => eprintln!("could not open a window: {error:#}"),
        }
    }
}

fn first_bounds(cx: &App) -> Bounds<Pixels> {
    let settings = &terminal_view::appearance(cx).window;
    let [width, height] = settings.size.map(px);
    let size = size(width, height);
    let screen = cx.primary_display().map(|screen| screen.bounds().size);
    match (settings.position.map(|offsets| offsets.map(px)), screen) {
        (Some([x, y]), Some(screen)) if x < screen.width && y < screen.height => {
            Bounds::new(point(x, y), size)
        }
        _ => Bounds::centered(None, size, cx),
    }
}
