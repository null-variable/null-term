//! The files on their way from and to hosts, for all windows. The mux does the work.

use gpui::{App, Global};
use mux_protocol::{Transfer, TransferId, TransferState};

/// Oldest first. Those that are over stay until the user has them go away.
#[derive(Default)]
pub struct Transfers(Vec<Transfer>);

impl Global for Transfers {}

pub fn update(transfer: Transfer, cx: &mut App) {
    let all = &mut cx.default_global::<Transfers>().0;
    if transfer.state == TransferState::Cancelled {
        all.retain(|other| other.id != transfer.id);
    } else if let Some(old) = all.iter_mut().find(|other| other.id == transfer.id) {
        *old = transfer;
    } else {
        all.push(transfer);
    }
}

pub fn dismiss(id: TransferId, cx: &mut App) {
    let all = &mut cx.default_global::<Transfers>().0;
    all.retain(|transfer| transfer.id != id);
}

pub fn clear(cx: &mut App) {
    cx.default_global::<Transfers>().0.clear();
}

pub fn all(cx: &App) -> &[Transfer] {
    cx.try_global::<Transfers>()
        .map_or(&[], |transfers| &transfers.0)
}
