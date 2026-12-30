//! The conversations with agents, for all windows. The mux holds them.

use gpui::{App, Global};
use mux_protocol::{Chat, ChatChange, ChatId};
use std::sync::Arc;

/// Oldest first.
#[derive(Default)]
pub struct Chats(Vec<Arc<Chat>>);

impl Global for Chats {}

pub fn update(id: ChatId, change: ChatChange, cx: &mut App) {
    let all = &mut cx.default_global::<Chats>().0;
    match (all.iter().position(|chat| chat.id == id), change) {
        (Some(index), ChatChange::Closed) => {
            all.remove(index);
        }
        (Some(index), change) => Arc::make_mut(&mut all[index]).apply(change),
        (None, ChatChange::Opened(chat)) => all.push(Arc::new(chat)),
        // Closed just now.
        (None, _) => {}
    }
}

pub fn clear(cx: &mut App) {
    cx.default_global::<Chats>().0.clear();
}

pub fn all(cx: &App) -> &[Arc<Chat>] {
    cx.try_global::<Chats>().map_or(&[], |chats| &chats.0)
}
