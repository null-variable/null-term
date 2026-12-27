//! Lets the user answer an agent from its notification, which GPUI cannot offer.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod toast;

use futures::channel::oneshot;
use gpui::{AsyncApp, SystemNotification};
use ipc::Client;
#[cfg(target_os = "macos")]
pub use macos::{init, show};
use mux_protocol::{AgentState, Event, PaneId, Request};
#[cfg(windows)]
pub use toast::{init, show};

/// Sends what the user typed into the notification with this tag.
async fn send(client: &Client, tag: String, text: String, cx: &mut AsyncApp) {
    let Ok(pane) = tag.parse::<PaneId>() else {
        return;
    };
    let (done, result) = oneshot::channel();
    client.request(Request::ReplyToAgent { pane, text }, move |result| {
        let _ = done.send(result);
    });
    let error = match result.await {
        Ok(Ok(_)) => return,
        Ok(Err(error)) => error.to_string(),
        Err(_) => "the connection ended".into(),
    };
    cx.update(|cx| {
        cx.show_system_notification(SystemNotification {
            tag: tag.into(),
            title: "Your reply was not sent".into(),
            body: error.into(),
            actions: Vec::new(),
        });
    });
}

/// Whether the agent takes text now. An approval needs a look at the pane.
pub fn is_wanted(event: &Event) -> bool {
    let Event::AgentChanged {
        agent: Some(agent), ..
    } = event
    else {
        return false;
    };
    matches!(agent.state, AgentState::WaitingInput | AgentState::Done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_agents_that_take_text_get_replies() {
        let is_wanted = |state| {
            is_wanted(&Event::AgentChanged {
                pane: 1,
                agent: Some(mux_protocol::AgentStatus {
                    state,
                    app: None,
                    message: String::new(),
                }),
            })
        };
        assert!(is_wanted(AgentState::WaitingInput));
        assert!(is_wanted(AgentState::Done));
        assert!(!is_wanted(AgentState::WaitingApproval));
        assert!(!is_wanted(AgentState::Error));
        assert!(!super::is_wanted(&Event::Bell { pane: 1 }));
    }
}
