//! The files on their way from and to hosts, for all windows. The mux does the work.

use crate::file_panel::size_text;
use gpui::{App, Global};
use mux_protocol::{Transfer, TransferId, TransferState};
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Transfers {
    /// Oldest first. Those that are over stay until the user has them go away.
    all: Vec<Transfer>,
    /// When those that run were first seen to, and how much was copied by then.
    began: HashMap<TransferId, (Instant, u64)>,
}

impl Global for Transfers {}

pub fn update(transfer: Transfer, cx: &mut App) {
    let Transfers { all, began } = cx.default_global::<Transfers>();
    if transfer.state == TransferState::Running {
        let now = (Instant::now(), transfer.done_bytes);
        began.entry(transfer.id).or_insert(now);
    } else {
        began.remove(&transfer.id);
    }
    if transfer.state == TransferState::Cancelled {
        all.retain(|other| other.id != transfer.id);
    } else if let Some(old) = all.iter_mut().find(|other| other.id == transfer.id) {
        *old = transfer;
    } else {
        all.push(transfer);
    }
}

pub fn dismiss(id: TransferId, cx: &mut App) {
    let all = &mut cx.default_global::<Transfers>().all;
    all.retain(|transfer| transfer.id != id);
}

pub fn clear(cx: &mut App) {
    *cx.default_global::<Transfers>() = Transfers::default();
}

pub fn all(cx: &App) -> &[Transfer] {
    cx.try_global::<Transfers>()
        .map_or(&[], |transfers| &transfers.all)
}

/// How fast a transfer is and how long it still takes, once that can be told.
pub fn pace(transfer: &Transfer, cx: &App) -> Option<String> {
    let (began, before) = cx.try_global::<Transfers>()?.began.get(&transfer.id)?;
    let copied = transfer.done_bytes.saturating_sub(*before);
    let left = transfer.total_bytes.saturating_sub(transfer.done_bytes);
    pace_text(copied, left, began.elapsed())
}

fn pace_text(copied: u64, left: u64, elapsed: Duration) -> Option<String> {
    if copied == 0 || elapsed < Duration::from_secs(1) {
        return None;
    }
    let speed = copied as f64 / elapsed.as_secs_f64();
    let seconds = (left as f64 / speed).ceil() as u64;
    let time = match seconds {
        0..60 => format!("{seconds} s"),
        60..3600 => format!("{} min", seconds.div_ceil(60)),
        _ => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
    };
    Some(format!("{}/s · {time} left", size_text(speed as u64)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pace_is_told_once_it_is_known() {
        let pace = |copied, left, seconds| pace_text(copied, left, Duration::from_secs(seconds));
        assert_eq!(pace(500, 500, 0), None);
        assert_eq!(pace(0, 500, 5), None);
        assert_eq!(pace(1000, 250, 10).unwrap(), "100 B/s · 3 s left");
        assert_eq!(pace(1000, 6100, 10).unwrap(), "100 B/s · 2 min left");
        assert_eq!(pace(1000, 372_000, 10).unwrap(), "100 B/s · 1 h 2 min left");
    }
}
