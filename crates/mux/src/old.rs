//! What older releases saved in another way, so that their sessions survive the update.

#[cfg(unix)]
use crate::Settings;
#[cfg(unix)]
use mux_protocol::{McpPolicies, McpSettings, Policy, RecordingSettings};
use mux_protocol::{SplitTree, Tab, TabId, WindowId};
use serde::{Deserialize, Serialize};

/// In 0.1.0, tabs had no name.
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

/// Up to 0.2.0, one policy applied to all that agents do.
#[cfg(unix)]
#[derive(Serialize, Deserialize)]
pub struct OldSettings {
    shell: Option<String>,
    scrollback: u32,
    shell_integration: bool,
    encoding: String,
    mcp: OldMcp,
    recording: RecordingSettings,
    keep_alive: bool,
    restore_scrollback: bool,
    parallel_transfers: u32,
}

#[cfg(unix)]
#[derive(Serialize, Deserialize)]
struct OldMcp {
    enabled: bool,
    default_policy: OldPolicy,
    approval_timeout_s: u32,
}

/// The order differs from that of `Policy`.
#[cfg(unix)]
#[derive(Serialize, Deserialize)]
enum OldPolicy {
    Ask,
    Allow,
    Deny,
}

#[cfg(unix)]
impl OldSettings {
    pub fn renew(self) -> Settings {
        let policy = match self.mcp.default_policy {
            OldPolicy::Ask => Policy::Ask,
            OldPolicy::Allow => Policy::Allow,
            OldPolicy::Deny => Policy::Deny,
        };
        let mut policies = McpPolicies::all(policy);
        policies.harmful = policy.max(Policy::Ask);
        Settings {
            shell: self.shell,
            scrollback: self.scrollback,
            shell_integration: self.shell_integration,
            encoding: self.encoding,
            mcp: McpSettings {
                enabled: self.mcp.enabled,
                policies,
                approval_timeout_s: self.mcp.approval_timeout_s,
            },
            recording: self.recording,
            keep_alive: self.keep_alive,
            restore_scrollback: self.restore_scrollback,
            parallel_transfers: self.parallel_transfers,
        }
    }
}

#[cfg(all(test, unix))]
pub fn settings() -> OldSettings {
    OldSettings {
        shell: None,
        scrollback: 100,
        shell_integration: true,
        encoding: "UTF-8".into(),
        mcp: OldMcp {
            enabled: true,
            default_policy: OldPolicy::Allow,
            approval_timeout_s: 77,
        },
        recording: RecordingSettings::default(),
        keep_alive: false,
        restore_scrollback: true,
        parallel_transfers: 5,
    }
}

#[cfg(test)]
pub fn tab() -> OldTab {
    OldTab {
        id: 3,
        window: 4,
        layout: SplitTree::Pane(5),
    }
}
