//! What is around the terminals: the end of the title bar, the sidebar and the status bar.

use super::{
    Connect, ConnectNode, Lookup, OpenSettings, PaneView, Panel, SendToAgent, ToggleAgentPanel,
    ToggleBroadcast, ToggleChanges, ToggleCommits, ToggleFilePanel, ToggleForward, TogglePalette,
    ToggleRecording, ToggleSidebar, ToggleUsage, Workspace, status_menu::Menu,
};
use crate::{
    chrome::{RADIUS, SIDE_ITEM, Shades, aside, badge, button, dot, section, side_item, text},
    file_panel::folder_panel,
    palette::{matches, shortcut},
    settings,
    source_panel::SourceView,
    teleport,
};
use config::HostKind;
use gpui::{
    Action, AnyElement, App, Context, Div, Hsla, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, ParentElement, Role, SharedString, StatefulInteractiveElement,
    Styled, Window, div, prelude::FluentBuilder, px,
};
use mux_protocol::{AgentState, PaneId};
use std::path::Path;
use terminal_view::{CopyCommandOutput, InsertCommand};

pub const STATUS_BAR_HEIGHT: f32 = 26.;
pub const SIDEBAR_WIDTH: f32 = 236.;
/// How many Teleport nodes the sidebar lists. The palette finds the others.
const MAX_NODES: usize = 20;

impl Workspace {
    /// The folder and branch of the focused pane, and the button for the sidebar on the right.
    pub(super) fn title_end(&self, shades: &Shades, cx: &App) -> Div {
        let pane = self.focused_pane().and_then(|pane| self.panes.get(&pane));
        let folder = pane.map(folder);
        let danger = pane.is_some_and(|pane| settings::is_dangerous(&pane.program, cx));
        let danger = danger.then(|| text(12., shades.red, "⚠ Production"));
        // Closes the panel that is open.
        let toggle: Box<dyn Action> = match self.panel {
            Some(Panel::Agent) => Box::new(ToggleAgentPanel),
            Some(Panel::Source(SourceView::Changes)) => Box::new(ToggleChanges),
            Some(Panel::Source(SourceView::Commits)) => Box::new(ToggleCommits),
            Some(Panel::Source(SourceView::Usage)) => Box::new(ToggleUsage),
            _ => Box::new(ToggleFilePanel),
        };
        let raised = shades.raised;
        let color = match self.panel {
            Some(_) => shades.accent,
            None => shades.muted,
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
            .child(
                // As text, not as a colored picture.
                text(15., shades.muted, "⚙\u{fe0e}")
                    .id("open-settings")
                    .role(Role::Button)
                    .aria_label("Settings")
                    .debug_selector(|| "open-settings".into())
                    .px(px(6.))
                    .rounded(px(RADIUS))
                    .cursor_pointer()
                    .hover(move |button| button.bg(raised))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(OpenSettings), cx);
                    }),
            )
            .child(
                text(14., color, "◨")
                    .id("toggle-panel")
                    .role(Role::Button)
                    .aria_label("Right Sidebar")
                    .debug_selector(|| "toggle-panel".into())
                    .px(px(7.))
                    .rounded(px(RADIUS))
                    .cursor_pointer()
                    .hover(move |button| button.bg(raised))
                    .on_click(move |_, window, cx| {
                        window.dispatch_action(toggle.boxed_clone(), cx);
                    }),
            )
    }

    /// The sidebar on the right, with a tab for each panel.
    pub(super) fn right_sidebar(
        &self,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let open = self.panel?;
        let remote = self.remote_host(cx);
        let remote = remote.and_then(|host| self.remote_files.get(&host.name));
        let panel = match (open, remote) {
            (Panel::Files, Some(remote)) => remote.clone().into_any_element(),
            (Panel::Files, None) => {
                folder_panel(self.folder.as_ref(), self.no_folder(), shades, cx).into_any_element()
            }
            (Panel::Agent, _) => self.agent_panel.clone().into_any_element(),
            (Panel::Source(_), _) => self.source_panel.clone().into_any_element(),
        };
        let tab = |id: &'static str, label: &'static str, panel| {
            let is_open = open == panel;
            let (accent, muted) = (shades.accent, shades.muted);
            text(12., if is_open { shades.foreground } else { muted }, label)
                .id(id)
                .role(Role::Tab)
                .aria_label(label)
                .aria_selected(is_open)
                .debug_selector(move || id.into())
                .flex()
                .items_center()
                .h_full()
                .px(px(8.))
                .border_b_2()
                .border_color(if is_open {
                    accent
                } else {
                    gpui::transparent_black()
                })
                .cursor_pointer()
                .hover(move |tab| tab.text_color(accent))
                .on_click(cx.listener(move |this, _, _, cx| this.show_panel(Some(panel), cx)))
        };
        Some(
            div()
                .debug_selector(|| "right-sidebar".into())
                .flex()
                .flex_col()
                .flex_none()
                .h_full()
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .h(px(34.))
                        .px(px(6.))
                        .bg(shades.bar)
                        .border_l_1()
                        .border_b_1()
                        .border_color(shades.border)
                        .child(tab("panel-files", "Files", Panel::Files))
                        .child(tab(
                            "panel-changes",
                            "Changes",
                            Panel::Source(SourceView::Changes),
                        ))
                        .child(tab(
                            "panel-commits",
                            "Commits",
                            Panel::Source(SourceView::Commits),
                        ))
                        .child(tab("panel-agent", "Agent", Panel::Agent))
                        .child(tab(
                            "panel-usage",
                            "Usage",
                            Panel::Source(SourceView::Usage),
                        )),
                )
                .child(panel),
        )
    }

    fn pane_color(&self, pane: &PaneView, is_focused: bool, shades: &Shades, cx: &App) -> Hsla {
        match pane.last_command {
            _ if pane.attention => shades.yellow,
            _ if settings::is_dangerous(&pane.program, cx) => shades.red,
            Some((Some(code), _)) if code != 0 => shades.red,
            _ if pane.program.host.is_some() => shades.green,
            _ if is_focused => shades.accent,
            _ => shades.dim,
        }
    }

    /// Hides the sidebar on the left, or shows it again.
    pub(super) fn sidebar_button(&self, shades: &Shades) -> impl IntoElement + use<> {
        let raised = shades.raised;
        let color = if self.sidebar.hidden {
            shades.muted
        } else {
            shades.accent
        };
        text(14., color, "◧")
            .id("toggle-sidebar")
            .role(Role::Button)
            .aria_label("Left Sidebar")
            .debug_selector(|| "toggle-sidebar".into())
            .flex_none()
            .self_center()
            .ml(px(8.))
            .px(px(7.))
            .rounded(px(RADIUS))
            .cursor_pointer()
            .hover(move |button| button.bg(raised))
            .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleSidebar), cx))
    }

    /// The title of a part of the sidebar. A click folds the part or unfolds it.
    fn heading(&self, name: &'static str, shades: &Shades, cx: &mut Context<Self>) -> Div {
        let is_folded = self.sidebar.folded.contains(name);
        let accent = shades.accent;
        let title = div()
            .id(name)
            .role(Role::Button)
            .aria_label(name)
            .aria_expanded(!is_folded)
            .debug_selector(move || format!("fold-{name}"))
            .flex()
            .flex_1()
            .gap(px(6.))
            .cursor_pointer()
            .hover(move |title| title.text_color(accent))
            .child(name)
            .child(if is_folded { "▸" } else { "▾" })
            .on_click(cx.listener(move |this, _, window, cx| {
                if !this.sidebar.folded.remove(name) {
                    this.sidebar.folded.insert(name.into());
                }
                crate::sidebar::keep(&this.sidebar, cx);
                this.leave_hidden_search(window, cx);
                cx.notify();
            }));
        section("", shades).flex().items_center().child(title)
    }

    fn unfolded<T>(&self, name: &str, items: T) -> Option<T> {
        (!self.sidebar.folded.contains(name)).then_some(items)
    }

    /// The sessions of the window, and where new ones can go.
    pub(super) fn sidebar(
        &self,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut items = Vec::new();
        let active = self.tabs.active().map(|tab| tab.id);
        for (index, tab) in self.tabs.list().iter().enumerate() {
            let id = tab.id;
            let is_active = Some(id) == active;
            let panes = tab.layout.panes();
            let focused = self.panes.get(&tab.focused);
            let danger = focused.is_some_and(|pane| settings::is_dangerous(&pane.program, cx));
            let color = focused.and_then(|pane| {
                let look = pane.view.read(cx).look();
                let color = look.tab_bar.color?;
                color.resolve(pane.program.cwd.as_deref(), &look.colors)
            });
            let line = color.map(|color| {
                let line = div().absolute().left_0().top_0().bottom_0().w(px(2.));
                line.bg(gpui::rgb(color))
            });
            let wants_attention = |id: &PaneId| self.panes.get(id).is_some_and(|p| p.attention);
            let state = match focused {
                _ if panes.iter().any(wants_attention) => shades.yellow,
                Some(pane) => self.pane_color(pane, is_active, shades, cx),
                None => shades.dim,
            };
            let (accent, all) = (shades.accent, panes.clone());
            let close = text(12.5, shades.muted, "×")
                .id(("close-tab", tab.id))
                .role(Role::Button)
                .aria_label("Close Session")
                .debug_selector(move || format!("close-tab-{index}"))
                .flex_none()
                .when(!is_active, |close| {
                    close
                        .opacity(0.)
                        .group_hover(SIDE_ITEM, |close| close.opacity(1.))
                })
                .hover(move |close| close.text_color(accent))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.close(all.clone(), window, cx);
                    cx.stop_propagation();
                }));
            items.push(
                side_item(
                    ("tab", tab.id),
                    self.title(tab, cx),
                    is_active,
                    false,
                    shades,
                )
                .debug_selector(move || format!("tab-{index}"))
                .children(line)
                .child(dot(state))
                .child(
                    text(12.5, shades.foreground, self.title(tab, cx))
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                )
                .children(danger.then(|| badge("PROD", shades.red)))
                .children(
                    focused.map(|pane| aside(folder(pane), shades.muted).max_w(px(80.)).truncate()),
                )
                .child(close)
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.open_session_menu(id, event.position, window, cx);
                    }),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.activate(index, window, cx);
                })),
            );
            if panes.len() < 2 {
                continue;
            }
            for id in panes {
                let Some(pane) = self.panes.get(&id) else {
                    continue;
                };
                let color = self.pane_color(pane, is_active && id == tab.focused, shades, cx);
                items.push(
                    side_item(("pane", id), pane_name(pane), false, true, shades)
                        .child(dot(color))
                        .child(
                            text(12.5, shades.foreground, pane_name(pane))
                                .min_w_0()
                                .truncate(),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.reveal(id, window, cx);
                        })),
                );
            }
        }
        let in_focus = self.focused_pane();
        let repos = self.repos.iter().enumerate().map(|(index, repo)| {
            let is_active = in_focus.is_some_and(|pane| repo.panes.contains(&pane));
            let name = repo.root.file_name().unwrap_or(repo.root.as_os_str());
            let name = name.to_string_lossy().into_owned();
            let selector = format!("workspace-{name}");
            let branch = repo.branch.clone();
            let first = repo.panes[0];
            let red = shades.red;
            let remove = repo.is_linked.then(|| {
                let root = repo.root.clone();
                let selector = format!("remove-{selector}");
                text(11., shades.dim, "Remove")
                    .id(("remove-workspace", index))
                    .role(Role::Button)
                    .aria_label("Remove Worktree")
                    .debug_selector(move || selector)
                    .flex_none()
                    .hover(move |button| button.text_color(red))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // The row would go to its pane.
                        cx.stop_propagation();
                        this.remove_worktree(root.clone(), window, cx);
                    }))
            });
            side_item(("workspace", index), name.clone(), is_active, false, shades)
                .debug_selector(move || selector)
                .child(
                    text(12.5, shades.foreground, name)
                        .flex_1()
                        .min_w_0()
                        .truncate(),
                )
                .children(branch.map(|branch| {
                    aside(format!("⎇ {branch}"), shades.muted)
                        .max_w(px(110.))
                        .truncate()
                }))
                .children(remove)
                .on_click(cx.listener(move |this, _, window, cx| {
                    // Another of its panes may already have the focus.
                    if !is_active {
                        this.reveal(first, window, cx);
                    }
                }))
        });
        let repos: Vec<_> = repos.collect();
        let accent = shades.accent;
        let new_tab = text(14., shades.muted, "+")
            .id("new-tab")
            .role(Role::Button)
            .aria_label("New Session")
            .debug_selector(|| "new-tab".into())
            .ml_auto()
            .px(px(4.))
            .cursor_pointer()
            .hover(move |button| button.text_color(accent))
            .on_click(cx.listener(|this, _, window, cx| this.open_tab(window, cx)));
        let query = self.host_search.read(cx).text().to_owned();
        let found = self.hosts.iter().enumerate().filter(|(_, host)| {
            let text = format!("{} {}", host.name, host.tags.join(" "));
            matches(&text, &query)
        });
        let hosts = found.map(|(index, host)| {
            let open = self
                .panes
                .values()
                .any(|pane| pane.program.host.as_ref() == Some(&host.name));
            let is_ftp = host.kind == HostKind::Ftp;
            let files = self.remote_files.get(&host.name).filter(|_| is_ftp);
            let open = open || files.is_some_and(|files| files.read(cx).is_connected());
            let color = match (host.danger, open) {
                (true, _) => shades.red,
                (_, true) => shades.green,
                _ => shades.dim,
            };
            let kind = match host.tags.first() {
                Some(tag) => tag.clone(),
                None if is_ftp => "ftp".into(),
                None => "ssh".into(),
            };
            let kind_color = if host.danger {
                shades.red
            } else {
                shades.muted
            };
            let connect = Connect(host.clone());
            let edited = host.clone();
            let edit = text(11., shades.dim, "Edit")
                .id(("edit-host", index))
                .role(Role::Button)
                .aria_label("Edit Host")
                .debug_selector(move || format!("edit-host-{index}"))
                // In the place of the kind.
                .absolute()
                .top_0()
                .bottom_0()
                .right(px(16.))
                .flex()
                .items_center()
                .opacity(0.)
                .group_hover(SIDE_ITEM, |button| button.opacity(1.))
                .hover(move |button| button.text_color(accent))
                .on_click(cx.listener(move |this, _, window, cx| {
                    // The row would connect.
                    cx.stop_propagation();
                    this.edit_host(Some(edited.clone()), window, cx);
                }));
            let selector = format!("saved-{}", host.name);
            side_item(("host", index), host.name.clone(), false, false, shades)
                .debug_selector(move || selector)
                .child(dot(color))
                .child(
                    text(12.5, shades.foreground, host.name.clone())
                        .min_w_0()
                        .truncate(),
                )
                .child(aside(kind, kind_color).group_hover(SIDE_ITEM, |kind| kind.opacity(0.)))
                .child(edit)
                .on_click(move |_, window, cx| {
                    window.dispatch_action(connect.boxed_clone(), cx);
                })
        });
        let hosts: Vec<_> = hosts.collect();
        let can_search =
            !query.is_empty() || !self.hosts.is_empty() || !teleport::get(cx).nodes.is_empty();
        let host_search = can_search.then(|| {
            div()
                .debug_selector(|| "host-search".into())
                .flex_none()
                .h(px(26.))
                .mx(px(14.))
                .my(px(4.))
                .px(px(8.))
                .rounded(px(RADIUS))
                .border_1()
                .border_color(shades.border)
                .bg(shades.background)
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key != "escape" {
                        return;
                    }
                    cx.stop_propagation();
                    this.host_search
                        .update(cx, |search, cx| search.set_text(String::new(), cx));
                    this.show_active(window, cx);
                }))
                .child(self.host_search.clone())
        });
        let new_host = text(14., shades.muted, "+")
            .id("new-host")
            .role(Role::Button)
            .aria_label("New Host")
            .debug_selector(|| "new-host".into())
            .ml_auto()
            .px(px(4.))
            .cursor_pointer()
            .hover(move |button| button.text_color(accent))
            .on_click(cx.listener(|this, _, window, cx| this.edit_host(None, window, cx)));
        let new_worktree = text(14., shades.muted, "+")
            .id("new-worktree")
            .role(Role::Button)
            .aria_label("New Worktree")
            .debug_selector(|| "new-worktree".into())
            .ml_auto()
            .px(px(4.))
            .cursor_pointer()
            .hover(move |button| button.text_color(accent))
            .on_click(cx.listener(|this, _, window, cx| this.add_worktree(window, cx)));
        let new_agent = text(14., shades.muted, "+")
            .id("new-agent")
            .role(Role::Button)
            .aria_label("New Agent")
            .debug_selector(|| "new-agent".into())
            .ml_auto()
            .px(px(4.))
            .cursor_pointer()
            .hover(move |button| button.text_color(accent))
            .on_click(cx.listener(|this, _, window, cx| this.new_agent(window, cx)));
        let no_hosts = hosts.is_empty().then(|| {
            let note = match self.hosts.is_empty() {
                true => "No saved connections",
                false => "No matches",
            };
            text(12., shades.muted, note).px(px(16.)).py(px(4.))
        });
        let panes = self.tabs.list().iter().flat_map(|tab| tab.layout.panes());
        let agents: Vec<_> = panes
            .filter_map(|id| {
                let program = &self.panes.get(&id)?.program;
                let agent = program.agent.as_ref()?;
                let (label, color) = match agent.state {
                    AgentState::Idle => ("idle", shades.dim),
                    AgentState::Running => ("running", shades.blue),
                    AgentState::WaitingInput => ("needs input", shades.yellow),
                    AgentState::WaitingApproval => ("needs approval", shades.yellow),
                    AgentState::Done => ("done", shades.green),
                    AgentState::Error => ("error", shades.red),
                };
                let name = agent.app.clone().unwrap_or_else(|| program.name.clone());
                let item = side_item(
                    ("agent", id),
                    format!("{name}, {label}"),
                    false,
                    false,
                    shades,
                )
                .debug_selector(move || format!("agent-{id}"))
                .child(dot(color))
                .child(text(12.5, shades.foreground, name).min_w_0().truncate())
                .child(aside(label, color))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.reveal(id, window, cx);
                }));
                Some(item)
            })
            .collect();
        let no_agents = agents.is_empty().then(|| {
            text(12., shades.muted, "No agents running")
                .px(px(16.))
                .py(px(4.))
        });
        let teleport = self.teleport_items(shades, cx);
        let forwards = self.forward_items(shades);
        div()
            .id("sidebar")
            .debug_selector(|| "sidebar".into())
            .flex()
            .flex_col()
            .flex_none()
            .w(px(SIDEBAR_WIDTH))
            .h_full()
            .py(px(4.))
            .bg(shades.bar)
            .border_r_1()
            .border_color(shades.border)
            .overflow_y_scroll()
            .children(
                (!repos.is_empty())
                    .then(|| self.heading("Workspaces", shades, cx).child(new_worktree)),
            )
            .children(self.unfolded("Workspaces", repos).into_iter().flatten())
            .child(self.heading("Sessions", shades, cx).child(new_tab))
            .children(self.unfolded("Sessions", items).into_iter().flatten())
            .child(self.heading("Hosts", shades, cx).child(new_host))
            .children(self.unfolded("Hosts", host_search).into_iter().flatten())
            .children(self.unfolded("Hosts", hosts).into_iter().flatten())
            .children(self.unfolded("Hosts", no_hosts).into_iter().flatten())
            .child(self.heading("Agents", shades, cx).child(new_agent))
            .children(self.unfolded("Agents", agents).into_iter().flatten())
            .children(self.unfolded("Agents", no_agents).into_iter().flatten())
            .child(self.heading("Teleport", shades, cx))
            .children(self.unfolded("Teleport", teleport).into_iter().flatten())
            .child(self.heading("Port Forward", shades, cx))
            .children(
                self.unfolded("Port Forward", forwards)
                    .into_iter()
                    .flatten(),
            )
    }

    /// A click turns one on or off.
    fn forward_items(&self, shades: &Shades) -> Vec<AnyElement> {
        let forwards = self.hosts.iter().flat_map(|host| {
            let forwards = host.forwards.iter();
            forwards.map(move |forward| (host, forward))
        });
        let items = forwards.enumerate().map(|(index, (host, forward))| {
            let panes = self.forwarding(host, forward);
            // One that failed stays open to tell why. Windows does not know which `ssh` runs.
            let runs = |pane| cfg!(windows) || !self.panes[pane].program.ssh.is_empty();
            let color = if panes.iter().any(runs) {
                shades.green
            } else if panes.is_empty() {
                shades.dim
            } else {
                shades.yellow
            };
            let toggle = ToggleForward {
                host: host.clone(),
                forward: forward.clone(),
            };
            side_item(
                ("forward", index),
                format!("{forward}, {}", host.name),
                false,
                false,
                shades,
            )
            .aria_toggled((!panes.is_empty()).into())
            .debug_selector(move || format!("forward-{index}"))
            .child(dot(color))
            .child(
                text(12.5, shades.foreground, forward.clone())
                    .min_w_0()
                    .truncate(),
            )
            .child(aside(host.name.clone(), shades.muted))
            .on_click(move |_, window, cx| {
                window.dispatch_action(toggle.boxed_clone(), cx);
            })
            .into_any_element()
        });
        let items: Vec<_> = items.collect();
        if !items.is_empty() {
            return items;
        }
        let none = text(12., shades.muted, "No forwarded ports")
            .px(px(16.))
            .py(px(4.));
        vec![none.into_any_element()]
    }

    fn teleport_items(&self, shades: &Shades, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut teleport = teleport::get(cx);
        let note = |label: SharedString, color| {
            let note = text(12., color, label).px(px(16.)).py(px(4.));
            note.whitespace_normal().into_any_element()
        };
        let is_logged_in = matches!(teleport.status, Some(teleport::Status::LoggedIn(_)));
        // The nodes of a login stay while `tsh` looks again.
        if teleport.checking && !is_logged_in {
            let checking = text(12., shades.muted, "Checking…")
                .debug_selector(|| "teleport-checking".into())
                .px(px(16.))
                .py(px(4.));
            return vec![checking.into_any_element()];
        }
        let mut items = Vec::new();
        if let Some(problem) = teleport.problem {
            items.push(note(problem, shades.red));
        }
        let label = match (&teleport.program, &teleport.status) {
            (None, _) => {
                items.push(note("tsh is not installed".into(), shades.muted));
                return items;
            }
            (_, None) => return items,
            (_, Some(teleport::Status::LoggedOut)) => "Log in",
            (_, Some(teleport::Status::Expired { .. })) => "Log in again",
            (_, Some(teleport::Status::LoggedIn(login))) => {
                let has_problem = !items.is_empty();
                if teleport.clusters.len() > 1 {
                    let item = side_item(
                        "teleport-cluster",
                        format!("Cluster {}", login.cluster),
                        false,
                        false,
                        shades,
                    )
                    .debug_selector(|| "teleport-cluster".into())
                    .child(text(12.5, shades.muted, "Cluster"))
                    .child(
                        aside(login.cluster.clone(), shades.foreground)
                            .max_w(px(140.))
                            .truncate(),
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.choose_cluster(window, cx)));
                    items.push(item.into_any_element());
                }
                if !has_problem && teleport.nodes.is_empty() {
                    items.push(note("No nodes".into(), shades.muted));
                }
                let query = self.host_search.read(cx).text();
                teleport.nodes.retain(|node| {
                    let text = format!("{} {}", node.name, node.labels.join(" "));
                    matches(&text, query)
                });
                let more = teleport.nodes.len().saturating_sub(MAX_NODES);
                for node in teleport.nodes.into_iter().take(MAX_NODES) {
                    let is_open = self.panes.values().any(|pane| {
                        let host = pane.program.teleport_host();
                        let place = host.and_then(teleport::split_host_name);
                        place.is_some_and(|(cluster, _, name)| {
                            cluster == login.cluster && name == node.name
                        })
                    });
                    let color = if is_open { shades.green } else { shades.dim };
                    let id = SharedString::from(format!("node-{}", node.name));
                    let label = node.labels.first().cloned().unwrap_or_default();
                    let connect = ConnectNode {
                        node: node.name.clone(),
                        login: None,
                        stays: false,
                    };
                    let item = side_item(id.clone(), node.name.clone(), false, false, shades)
                        .debug_selector(move || id.to_string())
                        .child(dot(color))
                        .child(
                            text(12.5, shades.foreground, node.name)
                                .min_w_0()
                                .truncate(),
                        )
                        .child(aside(label, shades.muted).max_w(px(90.)).truncate())
                        .on_click(move |_, window, cx| {
                            window.dispatch_action(connect.boxed_clone(), cx);
                        });
                    items.push(item.into_any_element());
                }
                if more > 0 {
                    let item = side_item(
                        "more-nodes",
                        format!("{more} more in palette"),
                        false,
                        false,
                        shades,
                    )
                    .child(text(
                        12.,
                        shades.muted,
                        format!("{more} more in the palette"),
                    ))
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(TogglePalette), cx);
                    });
                    items.push(item.into_any_element());
                }
                let running = self.teleport_search.as_ref().map(|(lookup, _)| *lookup);
                for (id, lookup, label) in [
                    (
                        "teleport-services",
                        Lookup::Services,
                        "Databases and Kubernetes…",
                    ),
                    ("teleport-request", Lookup::Access, "Request access…"),
                ] {
                    let label = if running == Some(lookup) {
                        "Looking…"
                    } else {
                        label
                    };
                    let item = side_item(id, label, false, false, shades)
                        .debug_selector(move || id.into())
                        .child(text(12., shades.muted, label))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.look_up(lookup, window, cx);
                        }));
                    items.push(item.into_any_element());
                }
                return items;
            }
        };
        let log_in = side_item("teleport-login", label, false, false, shades)
            .debug_selector(|| "teleport-login".into())
            .child(dot(shades.dim))
            .child(text(12.5, shades.foreground, label))
            .on_click(cx.listener(|this, _, window, cx| this.log_in_to_teleport(None, window, cx)));
        items.push(log_in.into_any_element());
        items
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
        let choice = |id: &'static str, label: String, menu| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label.clone())
                .debug_selector(move || id.into())
                .cursor_pointer()
                .hover(move |item| item.text_color(accent))
                .child(label)
                .on_click(cx.listener(move |this, _, window, cx| this.open_menu(menu, window, cx)))
        };
        let encoding = choice("status-encoding", self.encoding(cx), Menu::Encoding);
        let text_size = self.text_size(cx);
        let text_size =
            text_size.map(|size| choice("status-text-size", format!("{size} px"), Menu::TextSize));
        let mcp = match crate::permissions::count(cx) {
            0 if settings::mcp(cx).enabled => text(11.5, shades.muted, "MCP · on"),
            0 => text(11.5, shades.muted, "MCP · off"),
            count => text(11.5, shades.yellow, format!("MCP · {count} waiting")),
        };
        let mcp = mcp
            .id("status-mcp")
            .debug_selector(|| "status-mcp".into())
            .when(crate::permissions::count(cx) > 0, |item| {
                item.cursor_pointer().on_click(|_, _, cx| {
                    // Not from within an update of this window.
                    cx.defer(|cx| {
                        if let Some(pane) = crate::permissions::first_pane(cx) {
                            crate::notifications::reveal(pane, cx);
                        }
                    });
                })
            });
        let tab = self.tabs.active();
        let targets = tab.map_or(0, |tab| self.broadcast_targets(tab, cx).len());
        let broadcast = self.broadcast.as_ref();
        let broadcast =
            broadcast.filter(|broadcast| tab.is_some_and(|tab| tab.id == broadcast.tab));
        let broadcast = broadcast.map(|_| {
            text(11.5, shades.yellow, format!("Broadcast: {targets}"))
                .id("status-broadcast")
                .role(Role::Button)
                .aria_label("Stop Broadcast")
                .debug_selector(|| "status-broadcast".into())
                .cursor_pointer()
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(ToggleBroadcast), cx);
                })
        });
        let pane = tab.and_then(|tab| self.panes.get(&tab.focused));
        let is_recorded = pane.is_some_and(|pane| pane.program.recording.is_some());
        let recording = is_recorded.then(|| {
            text(11.5, shades.red, "● Recording")
                .id("status-recording")
                .role(Role::Button)
                .aria_label("Stop Recording")
                .debug_selector(|| "status-recording".into())
                .cursor_pointer()
                .on_click(|_, window, cx| {
                    window.dispatch_action(Box::new(ToggleRecording), cx);
                })
        });
        let teleport = teleport::get(cx);
        let login = match &teleport.status {
            Some(teleport::Status::LoggedIn(login)) => login.until.map(|until| {
                let until = until.to_zoned_datetime(jiff::tz::TimeZone::system());
                let color = if teleport.ends_soon {
                    shades.yellow
                } else {
                    shades.muted
                };
                let until = until.strftime("%b %-d, %H:%M");
                text(11.5, color, format!("Teleport until {until}"))
            }),
            Some(teleport::Status::Expired { .. }) => {
                Some(text(11.5, shades.red, "Teleport login expired"))
            }
            _ => None,
        };
        let login = login.map(|login| {
            login
                .id("teleport-status")
                .role(Role::Button)
                .aria_label("Teleport Login")
                .debug_selector(|| "teleport-status".into())
                .cursor_pointer()
                .hover(move |item| item.text_color(accent))
                .on_click(
                    cx.listener(|this, _, window, cx| this.log_in_to_teleport(None, window, cx)),
                )
        });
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
            .children(place.map(|place| {
                place
                    .id("status-place")
                    .role(Role::Button)
                    .aria_label("Show Files")
                    .min_w_0()
                    .truncate()
                    .cursor_pointer()
                    .hover(move |item| item.text_color(accent))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_panel(Some(Panel::Files), cx);
                    }))
            }))
            .children(program)
            .children(last)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(px(18.))
                    .ml_auto()
                    .children(recording)
                    .children(broadcast)
                    .children(login)
                    .child(mcp)
                    .child(encoding)
                    .children(text_size)
                    .children(size)
                    .child(
                        div()
                            .id("status-commands")
                            .role(Role::Button)
                            .aria_label("Commands")
                            .cursor_pointer()
                            .hover(move |item| item.text_color(accent))
                            .child(format!("{keys} Commands"))
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(TogglePalette), cx);
                            }),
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
        .bg(shades.background)
        .border_b_1()
        .border_color(shades.border)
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
                .child(
                    small("send-to-agent", "✦ Send to Agent")
                        .ml_auto()
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(SendToAgent), cx);
                        }),
                )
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

/// Opens the palette, for those who do not know its shortcut.
pub(super) fn command_box(shades: &Shades, window: &Window, cx: &App) -> impl IntoElement + use<> {
    let accent = shades.accent;
    let keys = shortcut(&TogglePalette, window, cx).unwrap_or_default();
    div()
        .id("command-box")
        .debug_selector(|| "command-box".into())
        .flex()
        .items_center()
        .gap(px(8.))
        .w(px(440.))
        .min_w_0()
        .my(px(6.))
        .px(px(12.))
        .overflow_hidden()
        .rounded(px(RADIUS))
        .border_1()
        .border_color(shades.border)
        .bg(shades.background)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |bar| bar.border_color(accent))
        .child(text(12.5, shades.muted, "›"))
        .child(
            text(12.5, shades.muted, "Run a command or connect to a host")
                .min_w_0()
                .truncate(),
        )
        .child(aside(keys, shades.muted))
        .on_click(|_, window, cx| window.dispatch_action(Box::new(TogglePalette), cx))
}

/// The name of its program, or else its title.
pub(super) fn pane_name(pane: &PaneView) -> String {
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
pub fn short_path(path: &Path) -> String {
    let home = std::env::home_dir();
    match home.and_then(|home| path.strip_prefix(home).ok().map(Path::to_owned)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}
