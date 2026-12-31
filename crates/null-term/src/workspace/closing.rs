//! Asks before the app quits while programs run.

use super::Workspace;
use gpui::{App, PromptLevel};
use ipc::Client;
use mux_protocol::{MuxError, Request};

/// Goes on once the user agreed to end the programs that run in any session. `verb` is what the
/// app is about to do.
pub fn after_programs(
    client: &Client,
    verb: &'static str,
    cx: &mut App,
    then: impl FnOnce(&mut App) + 'static,
) {
    let (reply, response) = futures::channel::oneshot::channel();
    client.request(Request::CheckShutdown, move |result| {
        let _ = reply.send(result);
    });
    cx.spawn(async move |cx| {
        // Without an answer from the mux, there is nothing left to keep.
        if !matches!(response.await, Ok(Err(MuxError::Busy { .. }))) {
            cx.update(then);
            return;
        }
        let window = cx.update(|cx| {
            let active = cx.active_window().into_iter();
            let mut windows = active.chain(cx.windows());
            let window = windows.find_map(|window| window.downcast::<Workspace>());
            if window.is_none() {
                // Only the hidden quick terminal is left. Once it shows, quitting again can ask.
                crate::quick::order(crate::quick::Order::Toggle, cx);
            }
            window
        });
        let Some(window) = window else { return };
        let answer = window.update(cx, |workspace, window, cx| {
            if workspace.asking {
                return None;
            }
            workspace.asking = true;
            window.activate_window();
            let title = format!("Programs are still running. {verb} anyway?");
            let detail = "This ends the programs in all sessions.";
            let answers = [verb, "Cancel"];
            Some(window.prompt(PromptLevel::Warning, &title, Some(detail), &answers, cx))
        });
        let Ok(Some(answer)) = answer else { return };
        let answer = answer.await;
        let _ = window.update(cx, |workspace, _, _| workspace.asking = false);
        if answer == Ok(0) {
            cx.update(then);
        }
    })
    .detach();
}
