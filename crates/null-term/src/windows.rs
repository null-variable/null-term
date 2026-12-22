//! Keeps one GUI window open for each of the mux's windows.

use crate::workspace::Workspace;
use futures::{StreamExt, channel::mpsc::UnboundedReceiver};
use gpui::{
    App, AppContext, AsyncApp, Bounds, TitlebarOptions, WindowBounds, WindowHandle, WindowOptions,
    px, size,
};
use ipc::Client;
use mux_protocol::{Event, PaneId, PaneInfo, Tab, WindowId};
use std::{collections::HashMap, sync::Arc};

pub type Events = UnboundedReceiver<Option<Event>>;
pub type Titles = HashMap<PaneId, String>;

struct Windows {
    client: Arc<Client>,
    open: Vec<(WindowId, WindowHandle<Workspace>)>,
    titles: Titles,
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
        titles: panes
            .into_iter()
            .map(|pane| (pane.id, pane.title))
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

impl Windows {
    async fn handle_event(&mut self, event: Option<Event>, cx: &mut AsyncApp) {
        if let Some(Event::LayoutChanged { tabs }) = event {
            self.arrange(tabs, cx).await;
            return;
        }
        if let Some(Event::TitleChanged { pane, title }) = &event {
            self.titles.insert(*pane, title.clone());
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
        self.titles.retain(|pane, _| panes.contains(pane));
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
                let titles = &self.titles;
                let _ = handle.update(cx, |workspace, window, cx| {
                    workspace.set_tabs(tabs, titles, window, cx);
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
        let bounds = first.then(|| {
            let size = size(px(960.), px(640.));
            WindowBounds::Windowed(cx.update(|cx| Bounds::centered(None, size, cx)))
        });
        let options = WindowOptions {
            window_bounds: bounds,
            titlebar: Some(TitlebarOptions {
                title: Some("null-term".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let client = self.client.clone();
        let titles = self.titles.clone();
        let opening = cx.open_window(options, move |window, cx| {
            cx.new(|cx| Workspace::new(client, id, tabs, &titles, window, cx))
        });
        match opening.await {
            Ok(handle) => self.open.push((id, handle)),
            Err(error) => eprintln!("could not open a window: {error:#}"),
        }
    }
}
