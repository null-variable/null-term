//! What agents wait for the user to allow. The mux decides what happens without an answer.

use crate::{
    chrome::{RADIUS, Shades, badge, button, card, main_button, text},
    notifications,
};
use gpui::{
    App, Global, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, px,
};
use ipc::Client;
use mux_protocol::{Decision, DecisionSource, PaneId, PermissionRequest, Request, Subject};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// Oldest first, with when they end.
#[derive(Default)]
pub struct Permissions(Vec<(PermissionRequest, Instant)>);

impl Global for Permissions {}

pub fn add(request: PermissionRequest, cx: &mut App) {
    let end = Instant::now() + Duration::from_millis(request.remaining_ms);
    let waiting = &mut cx.default_global::<Permissions>().0;
    let is_first = waiting.is_empty();
    // One that is already there comes again after missed events.
    waiting.retain(|(other, _)| other.id != request.id);
    waiting.push((request, end));
    if !is_first {
        return;
    }
    // Keeps the time that is left up to date.
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            if cx.update(|cx| cx.default_global::<Permissions>().0.is_empty()) {
                return;
            }
        }
    })
    .detach();
}

pub fn remove(id: u64, cx: &mut App) {
    let waiting = &mut cx.default_global::<Permissions>().0;
    waiting.retain(|(request, _)| request.id != id);
    notifications::dismiss_permission(id, cx);
}

pub fn clear(cx: &mut App) {
    for (request, _) in std::mem::take(&mut cx.default_global::<Permissions>().0) {
        notifications::dismiss_permission(request.id, cx);
    }
}

fn waiting(cx: &App) -> &[(PermissionRequest, Instant)] {
    cx.try_global::<Permissions>()
        .map_or(&[], |permissions| &permissions.0)
}

/// The pane that a request is about.
pub fn pane(id: u64, cx: &App) -> Option<PaneId> {
    let mut waiting = waiting(cx).iter();
    waiting.find(|(request, _)| request.id == id)?.0.pane
}

pub fn answer(client: &Client, id: u64, decision: Decision, source: DecisionSource) {
    let request = Request::DecidePermission {
        id,
        decision,
        source,
    };
    client.request(request, |result| {
        // Someone else was faster, or the time was over.
        if let Err(error) = result {
            eprintln!("could not answer the agent: {error}");
        }
    });
}

/// Who waits for an answer. May have the same one more than once.
pub fn askers(cx: &App) -> impl Iterator<Item = &mux_protocol::Subject> {
    waiting(cx).iter().map(|(request, _)| &request.from)
}

pub fn count(cx: &App) -> usize {
    waiting(cx).len()
}

/// The pane that the oldest request with one is about. Every window shows the others.
pub fn first_pane(cx: &App) -> Option<PaneId> {
    waiting(cx).iter().find_map(|(request, _)| request.pane)
}

/// Asks about the oldest request for a pane, on top of it, or about the oldest without one. Only the mouse answers, so that nobody
/// allows something by typing on.
pub fn request_card(
    pane: Option<PaneId>,
    client: &Arc<Client>,
    font: &SharedString,
    shades: &Shades,
    cx: &App,
) -> Option<impl IntoElement + use<>> {
    let mut requests = waiting(cx)
        .iter()
        .filter(|(request, _)| request.pane == pane);
    let (request, end) = requests.next()?;
    let more = requests.count();
    let left = end.saturating_duration_since(Instant::now()).as_secs();
    let id = request.id;
    let decide = |decision| {
        let client = client.clone();
        move |_: &gpui::ClickEvent, _: &mut gpui::Window, _: &mut App| {
            answer(&client, id, decision, DecisionSource::App);
        }
    };
    let row = || div().flex().flex_wrap().items_center().gap(px(8.));
    let allow = main_button("permission-once", "Allow Once", shades)
        .debug_selector(|| "permission-once".into())
        .on_click(decide(Decision::AllowOnce));
    let session = request.can_remember.then(|| {
        button("permission-session", "Allow for Session", shades)
            .debug_selector(|| "permission-session".into())
            .on_click(decide(Decision::AllowSession))
    });
    let deny = button("permission-deny", "Deny", shades)
        .debug_selector(|| "permission-deny".into())
        .text_color(shades.red)
        .border_color(shades.red.opacity(0.4))
        .on_click(decide(Decision::Deny));
    let more = (more > 0).then(|| text(12., shades.muted, format!("+{more} more")));
    let card = card(shades)
        .debug_selector(|| "permission-card".into())
        .w_full()
        .max_w(px(460.))
        .occlude()
        .gap(px(8.))
        .border_color(shades.yellow.opacity(0.45))
        .child(
            row()
                .child(badge("Permission", shades.yellow))
                .child(text(
                    12.5,
                    shades.foreground,
                    format!("mcp · {}", request.tool),
                ))
                .child(
                    text(
                        12.,
                        shades.muted,
                        format!("{}:{:02} left", left / 60, left % 60),
                    )
                    .ml_auto(),
                ),
        )
        .child(text(
            12.,
            shades.muted,
            match (&request.from, request.pane) {
                (Subject::Pane(from), Some(pane)) if *from == pane => {
                    "The agent in this pane wants to run this in a new tab.".into()
                }
                (Subject::Pane(from), _) => {
                    format!("The agent in pane {from} wants to use this pane.")
                }
                (Subject::Client(name), Some(_)) => {
                    format!("\"{name}\", which runs outside of null-term, wants to use this pane.")
                }
                (Subject::Client(name), None) => {
                    format!("\"{name}\", which runs outside of null-term, asks for this.")
                }
                (Subject::Chat(_), _) => "The agent in the Agent Panel asks for this.".into(),
            },
        ))
        .child(
            text(12., shades.foreground, request.detail.clone())
                .id("permission-detail")
                // The answers stay in view below a long command.
                .max_h(px(180.))
                .overflow_y_scroll()
                .px(px(10.))
                .py(px(6.))
                .rounded(px(RADIUS))
                .border_1()
                .border_color(shades.border)
                .bg(shades.background)
                .font_family(font.clone()),
        )
        .child(
            row()
                .child(allow)
                .children(session)
                .child(deny)
                .children(more),
        );
    Some(
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .p(px(12.))
            .flex()
            .justify_center()
            .child(card),
    )
}
