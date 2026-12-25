//! Shows the system's notifications and brings their pane to the front when clicked.

#[cfg(target_os = "macos")]
mod reply;

use crate::{
    permissions,
    quick::{self, Order},
    settings,
    workspace::Workspace,
};
use config::Notifications;
use gpui::{App, SharedString, SystemNotification, SystemNotificationAction};
use ipc::Client;
use mux_protocol::{AgentState, Decision, DecisionSource, Event, PaneId, PermissionRequest};
use std::sync::Arc;

/// Also what an app bundle and the desktop entry have to use.
pub const APP_ID: &str = "com.null-variable.null-term";
/// Of the text in a notification. Systems show only a few lines.
const MAX_CHARS: usize = 200;
const PERMISSION: &str = "permission-";
const ALLOW: &str = "allow";
const DENY: &str = "deny";

/// Call before opening windows.
pub fn init(client: Arc<Client>, cx: &mut App) {
    cx.set_app_identity(APP_ID, "null-term");
    #[cfg(target_os = "macos")]
    let replying = client.clone();
    cx.on_system_notification_response(move |response, cx| {
        if let Some(id) = response.tag.strip_prefix(PERMISSION) {
            let Ok(id) = id.parse() else { return };
            match decision(response.action_id.as_deref(), is_locked()) {
                Some(decision) => {
                    permissions::answer(&client, id, decision, DecisionSource::Notification);
                }
                None => cx.defer(move |cx| match permissions::pane(id, cx) {
                    Some(pane) => reveal(pane, cx),
                    None => cx.activate(true),
                }),
            }
            return;
        }
        match response.tag.parse() {
            // Not from within an update of a window.
            Ok(pane) => cx.defer(move |cx| reveal(pane, cx)),
            Err(_) => cx.activate(true),
        }
    });
    #[cfg(target_os = "macos")]
    reply::init(replying, cx);
}

/// None if the user has to look at the request in the app. Systems may offer the buttons on the
/// lock screen, where anyone could press them.
fn decision(action: Option<&str>, is_locked: bool) -> Option<Decision> {
    match action? {
        ALLOW if !is_locked => Some(Decision::AllowOnce),
        DENY => Some(Decision::Deny),
        _ => None,
    }
}

#[cfg(all(target_os = "macos", not(test)))]
fn is_locked() -> bool {
    use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType};
    let Some(session) = objc2_core_graphics::CGSessionCopyCurrentDictionary() else {
        return true;
    };
    // SAFETY: the keys of this dictionary are strings.
    let session: CFRetained<CFDictionary<CFString, CFType>> =
        unsafe { CFRetained::cast_unchecked(session) };
    // Only there while it is locked.
    session.contains_key(&CFString::from_static_str("CGSSessionScreenIsLocked"))
}

#[cfg(any(not(target_os = "macos"), test))]
fn is_locked() -> bool {
    false
}

fn permission_tag(id: u64) -> SharedString {
    format!("{PERMISSION}{id}").into()
}

/// Call once the request is answered.
pub fn dismiss_permission(id: u64, cx: &App) {
    cx.dismiss_system_notification(&permission_tag(id)).detach();
}

/// Allowing takes the app if the notification cannot show everything, or if the user has to
/// decide every time.
fn permission_actions(request: &PermissionRequest) -> Vec<SystemNotificationAction> {
    let body = permission_text(request);
    let can_allow = request.can_remember && shorten(&body) == body;
    let allow = can_allow.then_some((ALLOW, "Allow Once"));
    let actions = allow.into_iter().chain([(DENY, "Deny")]);
    actions
        .map(|(id, label)| SystemNotificationAction {
            id: id.into(),
            label: label.into(),
        })
        .collect()
}

fn permission_text(request: &PermissionRequest) -> String {
    format!("{}: {}", request.tool, request.detail)
}

/// The pane may have closed by now.
pub fn reveal(pane: PaneId, cx: &mut App) {
    for window in cx.windows() {
        let Some(window) = window.downcast::<Workspace>() else {
            continue;
        };
        let shown = window.update(cx, |workspace, window, cx| {
            workspace.reveal(pane, window, cx)
        });
        if shown.unwrap_or(false) {
            cx.activate(true);
            return;
        }
    }
    quick::order(Order::Reveal(pane), cx);
}

/// Tells the user about an event, unless null-term is in front. A newer notification of the same
/// pane replaces the older one.
pub fn show(event: &Event, pane_title: &str, cx: &App) {
    if cx.active_window().is_some() {
        return;
    }
    let text = describe(event, pane_title, &settings::notifications(cx));
    if let Some((title, body)) = text {
        let (tag, actions) = match event {
            Event::PermissionRequested(request) => {
                (permission_tag(request.id), permission_actions(request))
            }
            _ => {
                let pane = event.pane().map(|pane| pane.to_string());
                (pane.unwrap_or_default().into(), Vec::new())
            }
        };
        let (title, body) = (shorten(&title), shorten(&body));
        #[cfg(target_os = "macos")]
        if reply::is_wanted(event) && reply::show(&tag, &title, &body, cx) {
            return;
        }
        cx.show_system_notification(SystemNotification {
            tag,
            title: title.into(),
            body: body.into(),
            actions,
        });
    }
}

/// The title and body, if the settings ask for a notification.
fn describe(event: &Event, pane_title: &str, wanted: &Notifications) -> Option<(String, String)> {
    match event {
        Event::Bell { .. } if wanted.bell => Some((pane_title.into(), "Bell".into())),
        Event::Notify { title, body, .. } if wanted.programs => {
            let title = if title.is_empty() { pane_title } else { title };
            Some((title.into(), body.clone()))
        }
        Event::AgentChanged {
            agent: Some(agent), ..
        } if wanted.agents => {
            let news = match agent.state {
                AgentState::Idle | AgentState::Running => return None,
                AgentState::WaitingInput => "needs input",
                AgentState::WaitingApproval => "needs approval",
                AgentState::Done => "is done",
                AgentState::Error => "failed",
            };
            let app = agent.app.as_deref().unwrap_or("Agent");
            let body = if agent.message.is_empty() {
                pane_title
            } else {
                &agent.message
            };
            Some((format!("{app} {news}"), body.into()))
        }
        Event::PermissionRequested(request) if wanted.agents => {
            Some(("Agent needs approval".into(), permission_text(request)))
        }
        Event::CommandFinished {
            command,
            exit_code,
            duration_ms,
            ..
        } if wanted.long_commands
            && *duration_ms >= u64::from(wanted.long_command_seconds) * 1000 =>
        {
            let time = terminal_view::duration(*duration_ms);
            let title = match exit_code {
                None | Some(0) => format!("Command finished in {time}"),
                Some(code) => format!("Command failed with exit code {code} after {time}"),
            };
            let command = if command.is_empty() {
                pane_title
            } else {
                command
            };
            Some((title, command.into()))
        }
        _ => None,
    }
}

fn shorten(text: &str) -> String {
    let mut chars = text.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut short: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        short.push('…');
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_decide_what_is_shown() {
        let finished = |exit_code, duration_ms| Event::CommandFinished {
            pane: 1,
            command: "make".into(),
            exit_code,
            duration_ms,
        };
        let notify = |title: &str| Event::Notify {
            pane: 1,
            title: title.into(),
            body: "done".into(),
        };
        let agent = |state, message: &str| Event::AgentChanged {
            pane: 1,
            agent: Some(mux_protocol::AgentStatus {
                state,
                app: Some("codex".into()),
                message: message.into(),
            }),
        };
        let defaults = Notifications::default();
        let all = Notifications {
            programs: true,
            bell: true,
            ..Notifications::default()
        };
        let none = Notifications {
            agents: false,
            long_commands: false,
            ..Notifications::default()
        };
        let text = |event, wanted| describe(&event, "zsh", wanted);
        let is = |title: &str, body: &str| Some((title.to_owned(), body.to_owned()));
        assert_eq!(text(finished(Some(0), 9_999), &defaults), None);
        assert_eq!(
            text(finished(Some(0), 10_000), &defaults),
            is("Command finished in 10.0s", "make")
        );
        assert_eq!(
            text(finished(Some(2), 60_000), &defaults),
            is("Command failed with exit code 2 after 1m 00s", "make")
        );
        assert_eq!(text(finished(Some(0), 10_000), &none), None);
        let approval = || agent(AgentState::WaitingApproval, "Run make?");
        assert_eq!(
            text(approval(), &defaults),
            is("codex needs approval", "Run make?")
        );
        assert_eq!(text(approval(), &none), None);
        assert_eq!(
            text(agent(AgentState::Done, ""), &defaults),
            is("codex is done", "zsh")
        );
        assert_eq!(text(agent(AgentState::Running, ""), &defaults), None);
        assert_eq!(text(notify("Build"), &defaults), None);
        assert_eq!(text(notify("Build"), &all), is("Build", "done"));
        assert_eq!(text(notify(""), &all), is("zsh", "done"));
        assert_eq!(text(Event::Bell { pane: 1 }, &defaults), None);
        assert_eq!(text(Event::Bell { pane: 1 }, &all), is("zsh", "Bell"));
    }

    #[test]
    fn only_what_is_shown_in_full_can_be_allowed() {
        let labels = |detail: &str, can_remember| {
            let actions = permission_actions(&PermissionRequest {
                id: 1,
                pane: None,
                from: mux_protocol::Subject::Pane(1),
                tool: "run_command".into(),
                detail: detail.into(),
                can_remember,
                remaining_ms: 1000,
            });
            let labels = actions.into_iter().map(|action| action.label.to_string());
            labels.collect::<Vec<_>>()
        };
        assert_eq!(labels("make", true), ["Allow Once", "Deny"]);
        assert_eq!(labels("rm -rf /", false), ["Deny"]);
        assert_eq!(labels("true\nmake", true), ["Deny"]);
        assert_eq!(labels(&"a".repeat(MAX_CHARS), true), ["Deny"]);

        assert_eq!(decision(Some(ALLOW), false), Some(Decision::AllowOnce));
        assert_eq!(decision(Some(ALLOW), true), None);
        assert_eq!(decision(Some(DENY), true), Some(Decision::Deny));
        assert_eq!(decision(None, false), None);
    }

    #[test]
    fn long_text_is_cut() {
        assert_eq!(shorten("a\nb"), "a b");
        assert_eq!(shorten(&"한".repeat(MAX_CHARS)), "한".repeat(MAX_CHARS));
        let cut = shorten(&"한".repeat(MAX_CHARS + 1));
        assert_eq!(cut, "한".repeat(MAX_CHARS) + "…");
    }
}
