//! Shows the system's notifications and brings their pane to the front when clicked.

#[cfg(any(target_os = "macos", windows))]
mod reply;

use crate::{
    permissions,
    quick::{self, Order},
    remote_files, settings, transfers,
    workspace::Workspace,
};
use config::Notifications;
use gpui::{App, SharedString, SystemNotification, SystemNotificationAction};
use ipc::Client;
use mux_protocol::{
    AgentState, Decision, DecisionSource, Event, FORWARD_HOST, PaneId, PermissionRequest, Transfer,
    TransferState,
};
use std::{path::Path, sync::Arc};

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
    #[cfg(any(target_os = "macos", windows))]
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
    #[cfg(any(target_os = "macos", windows))]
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

fn is_quiet(cx: &App) -> bool {
    settings::notifications(cx)
        .quiet_hours
        .is_some_and(|hours| {
            let now = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::system());
            hours.contains(
                now.hour().unsigned_abs().into(),
                now.minute().unsigned_abs().into(),
            )
        })
}

/// Tells the user about an event, unless null-term is in front. A newer notification of the same
/// pane replaces the older one. `folder` is that of the pane.
pub fn show(event: &Event, pane_title: &str, folder: Option<&Path>, cx: &App) {
    if cx.active_window().is_some() || is_quiet(cx) {
        return;
    }
    let wanted = settings::notifications(cx).in_folder(folder);
    let text = describe(event, pane_title, &wanted);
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
        #[cfg(any(target_os = "macos", windows))]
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

/// Tells about what belongs to no pane, unless null-term is in front. A newer notification with the
/// same tag replaces the older one.
fn show_text(tag: &'static str, title: &str, body: &str, cx: &App) {
    if cx.active_window().is_some() || is_quiet(cx) {
        return;
    }
    cx.show_system_notification(SystemNotification {
        tag: tag.into(),
        title: shorten(title).into(),
        body: shorten(body).into(),
        actions: Vec::new(),
    });
}

/// Call after each change to a transfer.
pub fn show_transfer(transfer: &Transfer, cx: &App) {
    if !settings::notifications(cx).transfers {
        return;
    }
    let is_on =
        |other: &Transfer| matches!(other.state, TransferState::Waiting | TransferState::Running);
    let is_last = !transfers::all(cx).iter().any(is_on);
    if let Some((title, body)) = describe_transfer(transfer, is_last) {
        show_text("transfers", title, &body, cx);
    }
}

fn describe_transfer(transfer: &Transfer, is_last: bool) -> Option<(&'static str, String)> {
    let name = transfer.path.rsplit('/').next().unwrap_or_default();
    match &transfer.state {
        // Each save in an editor sends the file, which is nothing new to the user.
        TransferState::Done if is_last && !remote_files::is_edited(&transfer.local) => {
            Some(("Files copied", name.into()))
        }
        TransferState::Failed { reason } => {
            Some(("A file could not be copied", format!("{name}: {reason}")))
        }
        TransferState::Exists { .. } => Some(("A file is already there", name.into())),
        _ => None,
    }
}

pub fn show_login_ends(cluster: &str, cx: &App) {
    if settings::notifications(cx).connections {
        show_text("teleport", "Teleport login ends soon", cluster, cx);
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
        Event::Disconnected { host, .. } if wanted.connections => {
            let host = host.strip_prefix(FORWARD_HOST).unwrap_or(host);
            Some(("SSH connection failed".into(), host.into()))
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
            connections: false,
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
        let lost = |host: &str| Event::Disconnected {
            pane: 1,
            host: host.into(),
        };
        let expected = is("SSH connection failed", "web");
        assert_eq!(text(lost("web"), &defaults), expected);
        assert_eq!(text(lost("forward:web"), &defaults), expected);
        assert_eq!(text(lost("web"), &none), None);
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
    fn copied_files_are_told_about_once() {
        let text = |state, local: &str, is_last| {
            let transfer = Transfer {
                id: 1,
                remote: 1,
                direction: mux_protocol::Direction::Upload,
                local: local.into(),
                path: "/srv/a.txt".into(),
                done_bytes: 0,
                total_bytes: 0,
                modified: None,
                state,
            };
            describe_transfer(&transfer, is_last)
        };
        let done = || TransferState::Done;
        let expected = Some(("Files copied", "a.txt".to_owned()));
        assert_eq!(text(done(), "/tmp/a.txt", true), expected);
        assert_eq!(text(done(), "/tmp/a.txt", false), None);
        let edited = "/tmp/null-term-edit-1-2/a.txt";
        assert_eq!(text(done(), edited, true), None);
        let failed = TransferState::Failed {
            reason: "no space".into(),
        };
        let expected = Some(("A file could not be copied", "a.txt: no space".to_owned()));
        assert_eq!(text(failed, edited, false), expected);
        assert_eq!(text(TransferState::Running, "/tmp/a.txt", true), None);
        assert_eq!(text(TransferState::Cancelled, "/tmp/a.txt", true), None);
    }

    #[test]
    fn long_text_is_cut() {
        assert_eq!(shorten("a\nb"), "a b");
        assert_eq!(shorten(&"한".repeat(MAX_CHARS)), "한".repeat(MAX_CHARS));
        let cut = shorten(&"한".repeat(MAX_CHARS + 1));
        assert_eq!(cut, "한".repeat(MAX_CHARS) + "…");
    }
}
