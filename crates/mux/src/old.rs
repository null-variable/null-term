//! What null-term 0.1.0 saved in another way, so that its sessions survive the update.

use mux_protocol::{SplitTree, Tab, TabId, WindowId};
use serde::{Deserialize, Serialize};

/// Tabs had no name.
#[derive(Serialize, Deserialize)]
pub struct OldTab {
    id: TabId,
    window: WindowId,
    layout: SplitTree,
}

pub fn renew(tabs: Vec<OldTab>) -> Vec<Tab> {
    let renew = |OldTab { id, window, layout }| Tab {
        id,
        window,
        layout,
        name: None,
    };
    tabs.into_iter().map(renew).collect()
}

#[cfg(test)]
pub fn tab() -> OldTab {
    OldTab {
        id: 3,
        window: 4,
        layout: SplitTree::Pane(5),
    }
}
