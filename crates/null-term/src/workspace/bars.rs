//! What is around the terminals: the end of the title bar, the sidebar and the status bar.

use super::{
    Connect, PaneView, ToggleAgentPanel, ToggleFilePanel, TogglePalette, ToggleSidebar, Workspace,
};
use crate::{
    chrome::{Shades, aside, badge, button, dot, not_ready, section, side_item, text},
    palette::shortcut,
    settings,
};
use gpui::{
    Action, App, Context, Div, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use mux_protocol::PaneId;
use std::{
    fs,
    path::{Path, PathBuf},
};
use terminal_view::{CopyCommandOutput, InsertCommand};

pub const STATUS_BAR_HEIGHT: f32 = 26.;
const SIDEBAR_WIDTH: f32 = 236.;

impl Workspace {
    /// The folder and branch of the focused pane, and the buttons for the panels.
    pub(super) fn title_end(&self, shades: &Shades, cx: &App) -> Div {
        let pane = self.focused_pane().and_then(|pane| self.panes.get(&pane));
        let folder = pane.map(folder);
        let danger = pane.is_some_and(|pane| settings::is_dangerous(&pane.program, cx));
        let danger = danger.then(|| text(12., shades.red, "⚠ Production"));
        let toggle = |id: &'static str, label: &'static str, is_open, action: Box<dyn Action>| {
            let (accent, raised) = (shades.accent, shades.raised);
            text(11.5, if is_open { accent } else { shades.muted }, label)
                .id(id)
                .debug_selector(move || id.into())
                .px(px(7.))
                .py(px(3.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(move |button| button.bg(raised))
                .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .children(danger)
            .children(folder)
            .children(self.branch.clone().map(|branch| format!("⎇ {branch}")))
            .child(toggle(
                "toggle-sidebar",
                "Sidebar",
                self.sidebar,
                Box::new(ToggleSidebar),
            ))
            .child(toggle(
                "toggle-files",
                "Files",
                self.panel == Some(super::Panel::Files),
                Box::new(ToggleFilePanel),
            ))
            .child(toggle(
                "toggle-agent",
                "Agent",
                self.panel == Some(super::Panel::Agent),
                Box::new(ToggleAgentPanel),
            ))
    }

    pub(super) fn sidebar(
        &self,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let focused = self.focused_pane();
        // In the order of the tabs, with the panes of one folder together.
        let mut folders: Vec<(String, Vec<PaneId>)> = Vec::new();
        for id in self.tabs.list().iter().flat_map(|tab| tab.layout.panes()) {
            let Some(pane) = self.panes.get(&id) else {
                continue;
            };
            let name = folder(pane);
            match folders.iter_mut().find(|(known, _)| *known == name) {
                Some((_, panes)) => panes.push(id),
                None => folders.push((name, vec![id])),
            }
        }
        let mut items = Vec::new();
        for (index, (name, panes)) in folders.into_iter().enumerate() {
            let is_current = focused.is_some_and(|pane| panes.contains(&pane));
            let first = panes[0];
            items.push(
                side_item(("folder", index), is_current, false, shades)
                    .child(text(12.5, shades.foreground, name).min_w_0().truncate())
                    .child(aside(panes.len().to_string(), shades.muted))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.reveal(first, window, cx);
                    })),
            );
            for id in panes {
                let pane = &self.panes[&id];
                let color = match pane.last_command {
                    _ if pane.attention => shades.yellow,
                    Some((Some(code), _)) if code != 0 => shades.red,
                    _ if Some(id) == focused => shades.accent,
                    _ => shades.dim,
                };
                let label = pane_name(pane);
                items.push(
                    side_item(("pane", id), false, true, shades)
                        .child(dot(color))
                        .child(text(12.5, shades.foreground, label).min_w_0().truncate())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.reveal(id, window, cx);
                        })),
                );
            }
        }
        let hosts = self.hosts.iter().enumerate().map(|(index, host)| {
            let open = self
                .panes
                .values()
                .any(|pane| pane.program.host.as_ref() == Some(&host.name));
            let color = match (host.danger, open) {
                (true, _) => shades.red,
                (_, true) => shades.green,
                _ => shades.dim,
            };
            let kind = match host.tags.first() {
                Some(tag) => tag.clone(),
                None => "ssh".into(),
            };
            let kind_color = if host.danger {
                shades.red
            } else {
                shades.muted
            };
            let connect = Connect(host.clone());
            side_item(("host", index), false, false, shades)
                .child(dot(color))
                .child(
                    text(12.5, shades.foreground, host.name.clone())
                        .min_w_0()
                        .truncate(),
                )
                .child(aside(kind, kind_color))
                .on_click(move |_, window, cx| {
                    window.dispatch_action(connect.boxed_clone(), cx);
                })
        });
        let no_hosts = self.hosts.is_empty().then(|| {
            text(12., shades.muted, "None in ~/.ssh/config")
                .px(px(16.))
                .py(px(4.))
        });
        let soon = |id: &'static str, label: &'static str, feature| {
            let item = side_item(id, false, false, shades)
                .debug_selector(move || id.into())
                .child(dot(shades.dim))
                .child(text(12.5, shades.muted, label))
                .child(badge("Soon", shades.yellow).ml_auto());
            not_ready(item, feature)
        };
        div()
            .id("sidebar")
            .debug_selector(|| "sidebar".into())
            .flex()
            .flex_col()
            .flex_none()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .py(px(4.))
            .bg(shades.panel)
            .border_r_1()
            .border_color(shades.border)
            .overflow_y_scroll()
            .child(section("Workspaces", shades))
            .children(items)
            .child(section("Hosts", shades))
            .children(hosts)
            .children(no_hosts)
            .child(section("Agents", shades))
            .child(soon("agents", "Agent status", "Agent status"))
            .child(section("Teleport", shades))
            .child(soon("teleport", "Teleport nodes", "Teleport"))
            .child(section("FTP", shades))
            .child(soon("ftp", "FTP servers", "FTP"))
            .child(section("Port Forward", shades))
            .child(soon("port-forward", "Forwarded ports", "Port forwarding"))
    }

    pub(super) fn status_bar(
        &self,
        shades: &Shades,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let pane = self.focused_pane().and_then(|pane| self.panes.get(&pane));
        let place = pane.map(|pane| match &pane.program.host {
            Some(host) => {
                let is_dangerous = settings::is_dangerous(&pane.program, cx);
                let color = if is_dangerous {
                    shades.red
                } else {
                    shades.green
                };
                text(11.5, color, format!("● {host}"))
            }
            None => {
                let cwd = pane.program.cwd.as_deref().map(short_path);
                text(11.5, shades.muted, cwd.unwrap_or_default())
            }
        });
        let program = pane.map(|pane| pane.program.name.clone());
        let size = pane.and_then(|pane| pane.view.read(cx).size());
        let size = size.map(|size| format!("{}×{}", size.cols, size.rows));
        let last = pane.and_then(|pane| pane.last_command);
        let last = last.map(|(code, ms)| {
            let time = terminal_view::duration(ms);
            match code {
                Some(0) => text(11.5, shades.green, format!("exit 0 · {time}")),
                Some(code) => text(11.5, shades.red, format!("exit {code} · {time}")),
                None => text(11.5, shades.muted, time),
            }
        });
        let accent = shades.accent;
        let keys = shortcut(&TogglePalette, window, cx).unwrap_or_default();
        let mcp = text(11.5, shades.muted, "MCP · off")
            .id("status-mcp")
            .debug_selector(|| "status-mcp".into())
            .cursor_pointer()
            .hover(move |item| item.text_color(accent));
        div()
            .debug_selector(|| "status-bar".into())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(18.))
            .h(px(STATUS_BAR_HEIGHT))
            .px(px(14.))
            .bg(shades.bar)
            .border_t_1()
            .border_color(shades.border)
            .text_size(px(11.5))
            .text_color(shades.muted)
            .whitespace_nowrap()
            .children(place.map(|place| place.min_w_0().truncate()))
            .children(program)
            .children(last)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(18.))
                    .ml_auto()
                    .child(not_ready(mcp, "The MCP server"))
                    .child("UTF-8")
                    .children(size)
                    .child(
                        div()
                            .id("status-commands")
                            .cursor_pointer()
                            .hover(move |item| item.text_color(accent))
                            .child(format!("{keys} Commands"))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(TogglePalette), cx);
                            }),
                    ),
            )
    }

    /// Tells for a moment that a feature is not there yet.
    pub(super) fn toast(&self, shades: &Shades) -> Option<Div> {
        let feature = self.not_ready.as_ref()?;
        Some(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(px(STATUS_BAR_HEIGHT + 14.))
                .flex()
                .justify_center()
                .child(
                    div()
                        .debug_selector(|| "not-ready".into())
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .px(px(14.))
                        .py(px(8.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(shades.yellow.opacity(0.45))
                        .bg(shades.raised)
                        .shadow_lg()
                        .child(badge("In development", shades.yellow))
                        .child(text(
                            12.5,
                            shades.foreground,
                            format!("{feature} is not available yet."),
                        )),
                ),
        )
    }
}

/// The bar over a pane. `title` is the one from the settings, if they have any. With `has_actions`, it
/// also has what to do about a command that failed.
pub(super) fn pane_header(
    pane: &PaneView,
    title: Option<String>,
    has_actions: bool,
    shades: &Shades,
) -> Div {
    let place = match &pane.program.host {
        Some(host) => format!("ssh · {host}"),
        None => pane
            .program
            .cwd
            .as_deref()
            .map(short_path)
            .unwrap_or_default(),
    };
    let is_custom = title.is_some();
    let has_failed = matches!(pane.last_command, Some((Some(code), _)) if code != 0);
    let name: SharedString = title.unwrap_or_else(|| pane_name(pane)).into();
    let color = if pane.program.host.is_some() {
        shades.green
    } else {
        shades.dim
    };
    div()
        .debug_selector(|| "pane-title".into())
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .h(px(super::PANE_TITLE_HEIGHT))
        .px(px(12.))
        .overflow_hidden()
        .bg(shades.bar)
        .child(dot(color))
        .child(
            // The directory gives way first.
            text(11.5, shades.foreground, name)
                .flex_none()
                .max_w(gpui::relative(0.5))
                .truncate(),
        )
        .when(!is_custom, |header| {
            header.child(text(11.5, shades.dim, place).min_w_0().truncate())
        })
        .when(has_actions && has_failed, |header| {
            let small = |id: &'static str, label: &'static str| {
                button(id, label, shades)
                    .text_size(px(11.))
                    .px(px(7.))
                    .py(px(0.))
            };
            header
                .child(not_ready(
                    small("send-to-agent", "✦ Send to Agent").ml_auto(),
                    "Send to Agent",
                ))
                .child(
                    small("copy-output", "Copy Output").on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(CopyCommandOutput), cx);
                    }),
                )
                .child(
                    small("insert-again", "Insert Again").on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(InsertCommand), cx);
                    }),
                )
        })
}

fn pane_name(pane: &PaneView) -> String {
    let program = &pane.program;
    [&program.name, &program.title]
        .into_iter()
        .find(|name| !name.trim().is_empty())
        .cloned()
        .unwrap_or_else(|| super::DEFAULT_TITLE.into())
}

/// What the pane is listed under: its host, or the name of its directory.
fn folder(pane: &PaneView) -> String {
    let program = &pane.program;
    if let Some(host) = &program.host {
        return host.clone();
    }
    let Some(cwd) = &program.cwd else {
        return super::DEFAULT_TITLE.into();
    };
    match cwd.file_name() {
        Some(name) if std::env::home_dir().as_deref() != Some(cwd) => {
            name.to_string_lossy().into_owned()
        }
        _ => short_path(cwd),
    }
}

/// With `~` for the home directory.
fn short_path(path: &Path) -> String {
    let home = std::env::home_dir();
    match home.and_then(|home| path.strip_prefix(home).ok().map(Path::to_owned)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

/// The branch that is checked out in the repository around `dir`, or the start of the commit.
pub(super) fn git_branch(dir: &Path) -> Option<String> {
    let git = dir
        .ancestors()
        .map(|dir| dir.join(".git"))
        .find(|git| git.exists())?;
    // A worktree has a file that tells where its directory is.
    let git = match fs::read_to_string(&git) {
        Ok(text) => git
            .parent()?
            .join(PathBuf::from(text.strip_prefix("gitdir:")?.trim())),
        Err(_) => git,
    };
    let head = fs::read_to_string(git.join("HEAD")).ok()?;
    let head = head.trim();
    match head.strip_prefix("ref: refs/heads/") {
        Some(branch) => Some(branch.to_owned()),
        None => head.get(..7).map(str::to_owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_branch_is_found_from_folders_and_worktrees() {
        let dir = std::env::temp_dir().join(format!("nt-branch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (inner, tree) = (dir.join("repo/src"), dir.join("tree"));
        fs::create_dir_all(&inner).unwrap();
        fs::create_dir_all(dir.join("repo/.git/worktrees/tree")).unwrap();
        fs::create_dir_all(&tree).unwrap();
        fs::write(dir.join("repo/.git/HEAD"), "ref: refs/heads/feat/ui\n").unwrap();
        assert_eq!(git_branch(&inner).as_deref(), Some("feat/ui"));

        fs::write(tree.join(".git"), "gitdir: ../repo/.git/worktrees/tree\n").unwrap();
        let head = dir.join("repo/.git/worktrees/tree/HEAD");
        fs::write(head, "0123456789abcdef\n").unwrap();
        assert_eq!(git_branch(&tree).as_deref(), Some("0123456"));
        fs::remove_dir_all(&dir).unwrap();
    }
}
