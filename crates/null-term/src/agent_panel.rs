//! The Agent Panel: conversations with agents that speak the Agent Client Protocol. The mux holds
//! them, so they go on without the GUI.

mod review;

use self::review::Review;
use crate::{
    chats::{self, Chats},
    chrome::{
        RADIUS, Shades, aside, button, card, dot, main_button, panel_header, right_panel, text,
    },
    settings,
    workspace::short_path,
};
use config::AcpAgent;
use futures::channel::oneshot;
use gpui::{
    AnyElement, App, AppContext, Context, Div, Entity, EventEmitter, Focusable, FontWeight, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, ListAlignment, ListState, ParentElement, Render,
    Role, SharedString, Stateful, StatefulInteractiveElement, Styled, Window, div, list, px,
};
use ipc::Client;
use mux_protocol::{
    AcpRequest, AgentSession, Chat, ChatCost, ChatEntry, ChatId, ChatState, PlanState, PlanStep,
    Request, Response, ToolState, ToolUse,
};
use std::{path::PathBuf, sync::Arc};
use terminal_view::{TextArea, TextInput};

const WIDTH: f32 = 460.;
/// How many files of a tool use are listed.
const MAX_FILES: usize = 3;

/// The user is done typing here.
pub struct LeavePanel;

/// A conversation goes on in a terminal, with this shell command.
pub struct ResumeInTerminal {
    pub root: PathBuf,
    pub command: String,
}

pub struct AgentPanel {
    client: Arc<Client>,
    /// Where a new agent works: the repository or directory of the focused pane.
    pub root: Option<PathBuf>,
    /// Whether `root` is final. Otherwise the pane has yet to tell its directory.
    has_told: bool,
    /// Without one, the panel lists the conversations and the agents to start.
    shown: Option<ChatId>,
    /// Lays out only the entries in view.
    list: ListState,
    /// The conversation that `list` is about.
    listed: Option<ChatId>,
    input: Entity<TextInput>,
    /// The conversation whose next message `attachment` goes along with.
    attached: Option<ChatId>,
    /// Text from a terminal, which the user can change.
    attachment: Entity<TextArea>,
    /// Covers the conversation.
    review: Option<Review>,
    /// For the selected line of the review.
    comment: Entity<TextInput>,
    /// While the mux starts an agent.
    starting: bool,
    /// The earlier sessions of an agent in `root`, once the user asks for them.
    earlier: Option<(AcpAgent, Vec<AgentSession>)>,
    problem: Option<SharedString>,
}

impl EventEmitter<LeavePanel> for AgentPanel {}
impl EventEmitter<ResumeInTerminal> for AgentPanel {}

impl AgentPanel {
    pub fn new(client: Arc<Client>, cx: &mut Context<Self>) -> Self {
        cx.observe_global::<Chats>(|this, cx| this.on_change(cx))
            .detach();
        Self {
            client,
            root: None,
            has_told: false,
            shown: None,
            list: ListState::new(0, ListAlignment::Bottom, px(200.)),
            listed: None,
            input: cx.new(|cx| TextInput::new("Message the agent…", cx)),
            attached: None,
            attachment: cx.new(|cx| TextArea::new("Goes along with your message", cx)),
            review: None,
            comment: cx.new(|cx| TextInput::new("What should change here?", cx)),
            starting: false,
            earlier: None,
            problem: None,
        }
    }

    pub fn set_root(&mut self, root: Option<PathBuf>, has_told: bool, cx: &mut Context<Self>) {
        if self.has_told != has_told {
            self.has_told = has_told;
            cx.notify();
        }
        if self.root != root {
            self.root = root;
            self.earlier = None;
            cx.notify();
        }
    }

    pub fn is_typing(&self, window: &Window, cx: &App) -> bool {
        let mut inputs = [&self.input, &self.comment].into_iter();
        inputs.any(|input| input.focus_handle(cx).is_focused(window))
            || self.attachment.focus_handle(cx).is_focused(window)
    }

    /// Shows the text to the user, who adds a question and sends it.
    pub fn attach(
        &mut self,
        chat: ChatId,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show(Some(chat), cx);
        self.attached = Some(chat);
        self.attachment
            .update(cx, |area, cx| area.set_text(text, cx));
        window.focus(&self.input.focus_handle(cx), cx);
    }

    /// Without its text field, the panel must not keep the keyboard.
    fn on_change(&mut self, cx: &mut Context<Self>) {
        match self.chat(cx).map(|chat| &chat.state) {
            Some(ChatState::Failed(_)) => cx.emit(LeavePanel),
            // One that was never listed is so new that the panel has yet to hear of it.
            None if self.shown.is_some() && self.listed == self.shown => self.show(None, cx),
            _ => {}
        }
        cx.notify();
    }

    fn chat<'a>(&self, cx: &'a App) -> Option<&'a Chat> {
        let id = self.shown?;
        chats::all(cx).iter().find(|chat| chat.id == id)
    }

    fn request(
        &self,
        request: AcpRequest,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Result<Response, String>, &mut Context<Self>) + 'static,
    ) {
        let (reply, response) = oneshot::channel();
        self.client.request(Request::Acp(request), move |result| {
            let _ = reply.send(result.map_err(|error| error.to_string()));
        });
        cx.spawn(async move |this, cx| {
            // Without an answer the mux is gone, which the window tells.
            let Ok(result) = response.await else { return };
            let _ = this.update(cx, |this, cx| {
                then(this, result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn check(&mut self, result: Result<Response, String>) {
        self.problem = result.err().map(Into::into);
    }

    fn show(&mut self, chat: Option<ChatId>, cx: &mut Context<Self>) {
        self.shown = chat;
        self.problem = None;
        self.close_review(cx);
        if chat.is_none() {
            cx.emit(LeavePanel);
        }
        cx.notify();
    }

    fn find_earlier(&mut self, agent: AcpAgent, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone().filter(|_| !self.starting) else {
            return;
        };
        self.starting = true;
        self.problem = None;
        self.earlier = None;
        let request = AcpRequest::Sessions {
            cmd: agent.command.clone(),
            root: root.clone(),
        };
        self.request(request, cx, move |this, result, _| {
            this.starting = false;
            match result {
                // The user may have gone elsewhere in the meantime.
                Ok(Response::Sessions(sessions)) if this.root.as_ref() == Some(&root) => {
                    this.earlier = Some((agent, sessions));
                }
                other => this.check(other),
            }
        });
        cx.notify();
    }

    /// Ends the conversation here first, as two agents must not write to one session.
    fn move_to_terminal(
        &mut self,
        chat: ChatId,
        root: PathBuf,
        command: String,
        cx: &mut Context<Self>,
    ) {
        self.request(AcpRequest::Close { chat }, cx, |this, result, cx| {
            if result.is_ok() {
                cx.emit(ResumeInTerminal { root, command });
            }
            this.check(result);
        });
    }

    fn start(&mut self, agent: &AcpAgent, session: Option<String>, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone().filter(|_| !self.starting) else {
            return;
        };
        self.starting = true;
        self.problem = None;
        let request = AcpRequest::Start {
            name: agent.name.clone(),
            cmd: agent.command.clone(),
            root,
            session,
        };
        self.request(request, cx, |this, result, _| {
            this.starting = false;
            match result {
                Ok(Response::Chat(chat)) => {
                    this.shown = Some(chat);
                    this.earlier = None;
                }
                other => this.check(other),
            }
        });
        cx.notify();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = self.chat(cx) else { return };
        let (chat, is_ready) = (chat.id, chat.state == ChatState::Ready);
        let text = self.input.read(cx).text().to_owned();
        let attached =
            (self.attached == Some(chat)).then(|| self.attachment.read(cx).text().to_owned());
        let parts = [Some(text.as_str()), attached.as_deref()];
        let parts = parts
            .into_iter()
            .flatten()
            .filter(|part| !part.trim().is_empty());
        let message = parts.collect::<Vec<_>>().join("\n\n");
        if !is_ready || message.is_empty() {
            return;
        }
        if attached.is_some() {
            self.detach(window, cx);
        }
        self.input
            .update(cx, |input, cx| input.set_text(String::new(), cx));
        let prompt = AcpRequest::Prompt {
            chat,
            text: message,
        };
        self.request(prompt, cx, move |this, result, cx| {
            if let Some(text) = attached
                && result.is_err()
                && this.attached.is_none()
            {
                this.attached = Some(chat);
                this.attachment
                    .update(cx, |area, cx| area.set_text(text, cx));
            }
            // The user gets the text back, unless there is a new one.
            if result.is_err() && this.input.read(cx).text().is_empty() {
                this.input.update(cx, |input, cx| input.set_text(text, cx));
            }
            this.check(result);
        });
    }

    /// The keyboard must not stay with a field that is gone.
    fn detach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.attached = None;
        window.focus(&self.input.focus_handle(cx), cx);
        cx.notify();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "enter" if self.review.is_some() => self.save_comment(cx),
            "escape" if self.review.is_some() => self.cancel_comment(cx),
            "enter" => self.send(window, cx),
            "escape" => cx.emit(LeavePanel),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Keeps the place that the user scrolled to while entries are added.
    fn count_entries(&mut self, chat: ChatId, count: usize) {
        let old = self.list.item_count();
        if self.listed != Some(chat) || count < old {
            self.list.reset(count);
            self.listed = Some(chat);
        } else if count > old {
            self.list.splice(old..old, count - old);
        }
    }

    fn start_screen(&self, shades: &Shades, cx: &mut Context<Self>) -> Div {
        let open: Vec<_> = chats::all(cx)
            .iter()
            .map(|chat| {
                let id = chat.id;
                card(shades)
                    .id(("agent-chat", id))
                    .role(Role::Button)
                    .aria_label(chat.name.clone())
                    .debug_selector(move || format!("agent-chat-{id}"))
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .cursor_pointer()
                    .child(dot(state_color(&chat.state, shades)))
                    .child(chat.name.clone())
                    .child(aside(short_path(&chat.root), shades.muted))
                    .on_click(cx.listener(move |this, _, _, cx| this.show(Some(id), cx)))
            })
            .collect();
        let agents = settings::acp_agents(cx).to_vec();
        let hint = match &self.root {
            _ if agents.is_empty() => {
                "Add an agent that speaks the Agent Client Protocol as [[acp_agents]] with a name \
                 and a command to config.toml."
                    .into()
            }
            None if !self.has_told => "This session has not told its folder yet.".into(),
            None => "Go to a pane in a local directory to start an agent there.".into(),
            Some(_) if self.starting => "Starting the agent…".into(),
            Some(root) => format!("A new agent works in {}", short_path(root)),
        };
        let can_start = self.root.is_some() && !self.starting;
        let agents = agents.into_iter().enumerate().filter(|_| can_start);
        let agents = agents.map(|(index, agent)| {
            let known = agent.clone();
            let new = button(
                ("agent-start", index),
                format!("New {} Conversation", agent.name),
                shades,
            )
            .debug_selector(move || format!("agent-start-{index}"))
            .flex_1()
            .on_click(cx.listener(move |this, _, _, cx| this.start(&agent, None, cx)));
            let earlier = button(("agent-earlier", index), "Earlier…", shades)
                .debug_selector(move || format!("agent-earlier-{index}"))
                .on_click(cx.listener(move |this, _, _, cx| this.find_earlier(known.clone(), cx)));
            row().child(new).child(earlier)
        });
        let agents: Vec<_> = agents.collect();
        let earlier = self.earlier.as_ref().filter(|_| can_start);
        let earlier = earlier.map(|(agent, sessions)| {
            let title = if sessions.is_empty() {
                format!("{} has no conversation to go on with here.", agent.name)
            } else {
                format!("Earlier with {}", agent.name)
            };
            let sessions = sessions.iter().enumerate().map(|(index, session)| {
                let (agent, id) = (agent.clone(), session.id.clone());
                let title = match session.title.trim() {
                    "" => &session.id,
                    title => title,
                };
                card(shades)
                    .id(("agent-session", index))
                    .role(Role::Button)
                    .aria_label(title.to_owned())
                    .debug_selector(move || format!("agent-session-{index}"))
                    .cursor_pointer()
                    .child(div().min_w_0().truncate().child(title.to_owned()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.start(&agent, Some(id.clone()), cx);
                    }))
            });
            let sessions: Vec<_> = sessions.collect();
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().text_color(shades.muted).child(title))
                .children(sessions)
        });
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(14.))
            .children(open)
            .child(div().text_color(shades.muted).child(hint))
            .children(agents)
            .children(earlier)
    }

    fn conversation(&mut self, chat: &Chat, shades: &Shades, cx: &mut Context<Self>) -> Div {
        let id = chat.id;
        self.count_entries(id, chat.entries.len());
        let colors = *shades;
        let entries = list(self.list.clone(), move |index, _, cx| {
            let chat = chats::all(cx).iter().find(|chat| chat.id == id);
            let entry = chat.and_then(|chat| chat.entries.get(index));
            div()
                .px(px(14.))
                .py(px(6.))
                .children(entry.map(|entry| show_entry(entry, &colors)))
                .into_any_element()
        });
        let plan = (!chat.plan.is_empty()).then(|| show_plan(&chat.plan, shades));
        let attached = (self.attached == Some(id)).then(|| {
            card(shades)
                .id("agent-attached")
                .debug_selector(|| "agent-attached".into())
                .flex_none()
                .mx(px(14.))
                .mb(px(8.))
                .child(
                    row()
                        .child(aside("Goes along with your message", shades.muted))
                        .child(
                            small(button("agent-detach", "Remove", shades))
                                .debug_selector(|| "agent-detach".into())
                                .ml_auto()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.detach(window, cx);
                                })),
                        ),
                )
                .child(
                    div()
                        .debug_selector(|| "agent-attached-text".into())
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(RADIUS))
                        .border_1()
                        .border_color(shades.border)
                        .bg(shades.background)
                        .child(self.attachment.clone()),
                )
        });
        let bottom = match &chat.state {
            ChatState::Failed(reason) => div()
                .debug_selector(|| "agent-failed".into())
                .text_color(shades.red)
                .child(format!("The conversation is over: {reason}")),
            state => {
                let stop = (*state == ChatState::Running).then(|| {
                    button("agent-stop", "Stop", shades)
                        .debug_selector(|| "agent-stop".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.request(AcpRequest::Cancel { chat: id }, cx, |this, result, _| {
                                this.check(result);
                            });
                        }))
                });
                let send = (*state == ChatState::Ready).then(|| {
                    main_button("agent-send", "Send ⏎", shades)
                        .debug_selector(|| "agent-send".into())
                        .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
                });
                let starting = (*state == ChatState::Starting)
                    .then(|| text(12., shades.muted, "Starting…").flex_none());
                let input = self.field(&self.input, shades);
                let input = input.debug_selector(|| "agent-input".into());
                row()
                    .child(input)
                    .children(starting)
                    .children(stop)
                    .children(send)
            }
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(div().flex_1().min_h_0().child(entries.size_full()))
            .children(plan)
            .children(attached)
            .child(
                div()
                    .flex_none()
                    .px(px(14.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(shades.border)
                    .child(bottom),
            )
    }

    fn field(&self, input: &Entity<TextInput>, shades: &Shades) -> Div {
        div()
            .flex_1()
            .min_w_0()
            .px(px(10.))
            .py(px(6.))
            .rounded(px(RADIUS))
            .border_1()
            .border_color(shades.border)
            .bg(shades.background)
            .child(div().h(px(20.)).child(input.clone()))
    }

    fn header(&self, chat: Option<&Chat>, shades: &Shades, cx: &mut Context<Self>) -> Div {
        let Some(chat) = chat else {
            return panel_header(shades).child("Agent");
        };
        let id = chat.id;
        let usage = chat.usage.as_ref().map(|usage| {
            let mut label = format!(
                "{} / {} tokens",
                thousands(usage.used),
                thousands(usage.size)
            );
            if let Some(cost) = &usage.cost {
                label = format!("{label} · {}", price(cost));
            }
            text(11., shades.muted, label)
        });
        let terminal = resume_command(chat, settings::acp_agents(cx)).map(|command| {
            let root = chat.root.clone();
            small(button("agent-terminal", "Terminal", shades))
                .debug_selector(|| "agent-terminal".into())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.move_to_terminal(id, root.clone(), command.clone(), cx);
                }))
        });
        panel_header(shades)
            .child(
                small(button("agent-back", "‹", shades))
                    .debug_selector(|| "agent-back".into())
                    .on_click(cx.listener(|this, _, _, cx| this.show(None, cx))),
            )
            .child(dot(state_color(&chat.state, shades)))
            .child(div().min_w_0().truncate().child(chat.name.clone()))
            .child(
                row()
                    .flex_none()
                    .ml_auto()
                    .children(usage)
                    .children(terminal)
                    .child(
                        small(button("agent-review", "Review", shades))
                            .debug_selector(|| "agent-review".into())
                            .on_click(cx.listener(|this, _, _, cx| this.open_review(cx))),
                    )
                    .child(
                        small(button("agent-close", "End", shades))
                            .debug_selector(|| "agent-close".into())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let close = AcpRequest::Close { chat: id };
                                this.request(close, cx, |this, result, _| this.check(result));
                            })),
                    ),
            )
    }
}

impl Render for AgentPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        // shortcut: copies the conversation for each frame. Share it if long ones get slow.
        let chat = self.chat(cx).cloned();
        let (header, content) = match (&chat, &self.review) {
            (Some(chat), Some(review)) => (
                self.review_header(review, chat, &shades, cx),
                self.review_screen(review, chat, &shades, cx),
            ),
            (Some(chat), None) => (
                self.header(Some(chat), &shades, cx),
                self.conversation(chat, &shades, cx),
            ),
            (None, _) => (
                self.header(None, &shades, cx),
                self.start_screen(&shades, cx),
            ),
        };
        let problem = self.problem.clone().map(|problem| {
            div()
                .debug_selector(|| "agent-problem".into())
                .flex_none()
                .px(px(14.))
                .py(px(8.))
                .text_color(shades.red)
                .child(problem)
        });
        right_panel(WIDTH, &shades)
            .debug_selector(|| "agent-panel".into())
            .on_key_down(cx.listener(Self::on_key_down))
            .child(header)
            .child(content)
            .children(problem)
    }
}

/// `None` while the agent is busy, or if it is not known how to go on in a terminal.
fn resume_command(chat: &Chat, agents: &[AcpAgent]) -> Option<String> {
    let session = chat.session.as_deref()?;
    // It comes from the agent and becomes part of a shell command.
    let is_plain = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    let is_safe =
        session.starts_with(|c: char| c.is_ascii_alphanumeric()) && session.chars().all(is_plain);
    if chat.state != ChatState::Ready || !is_safe {
        return None;
    }
    let agent = agents.iter().find(|agent| agent.name == chat.name)?;
    Some(agent.resume.as_ref()?.replace("{{session}}", session))
}

fn small(button: Stateful<Div>) -> Stateful<Div> {
    button.px(px(8.)).py(px(2.))
}

fn row() -> Div {
    div().flex().items_center().gap(px(8.))
}

fn state_color(state: &ChatState, shades: &Shades) -> Hsla {
    match state {
        ChatState::Starting => shades.dim,
        ChatState::Ready => shades.green,
        ChatState::Running => shades.blue,
        ChatState::Failed(_) => shades.red,
    }
}

fn show_entry(entry: &ChatEntry, shades: &Shades) -> AnyElement {
    match entry {
        ChatEntry::User(text) => div()
            .flex()
            .justify_end()
            .child(
                card(shades)
                    .max_w(px(WIDTH * 0.8))
                    .bg(shades.accent.opacity(0.12))
                    .child(text.clone()),
            )
            .into_any_element(),
        ChatEntry::Agent(text) => div().child(text.clone()).into_any_element(),
        ChatEntry::Thought(text) => div()
            .italic()
            .text_color(shades.muted)
            .child(text.clone())
            .into_any_element(),
        ChatEntry::Notice(text) => div()
            .text_color(shades.yellow)
            .child(text.clone())
            .into_any_element(),
        ChatEntry::Tool(tool) => show_tool(tool, shades).into_any_element(),
    }
}

fn show_tool(tool: &ToolUse, shades: &Shades) -> Div {
    let (mark, color) = match tool.state {
        ToolState::Pending => ("○", shades.muted),
        ToolState::Running => ("●", shades.blue),
        ToolState::Done => ("✓", shades.green),
        ToolState::Failed => ("✗", shades.red),
    };
    let files = tool.files.iter().take(MAX_FILES);
    let files = files.map(|file| text(11.5, shades.muted, short_path(file)).truncate());
    let more = tool.files.len().saturating_sub(MAX_FILES);
    let more = (more > 0).then(|| text(11.5, shades.muted, format!("+{more} more")));
    card(shades)
        .gap(px(4.))
        .child(
            row().child(text(12., color, mark).flex_none()).child(
                text(12., shades.foreground, tool.title.clone())
                    .min_w_0()
                    .truncate(),
            ),
        )
        .children(files)
        .children(more)
}

fn show_plan(plan: &[PlanStep], shades: &Shades) -> impl IntoElement + use<> {
    let steps: Vec<_> = plan
        .iter()
        .map(|step| {
            let (mark, color) = match step.state {
                PlanState::Pending => ("○", shades.muted),
                PlanState::Running => ("●", shades.blue),
                PlanState::Done => ("✓", shades.green),
            };
            row()
                .flex_none()
                .child(text(12., color, mark).flex_none())
                .child(
                    text(12., shades.foreground, step.text.clone())
                        .min_w_0()
                        .truncate(),
                )
        })
        .collect();
    div()
        .id("agent-plan")
        .debug_selector(|| "agent-plan".into())
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(4.))
        .max_h(px(140.))
        .overflow_y_scroll()
        .px(px(14.))
        .py(px(8.))
        .border_t_1()
        .border_color(shades.border)
        .child(
            text(11.5, shades.muted, "Plan")
                .flex_none()
                .font_weight(FontWeight::SEMIBOLD),
        )
        .children(steps)
}

fn thousands(count: u64) -> String {
    match count {
        0..1000 => count.to_string(),
        _ => format!("{}k", count / 1000),
    }
}

fn price(cost: &ChatCost) -> String {
    // Less than a cent would look like nothing.
    let decimals = if cost.micros < 10_000 { 4 } else { 2 };
    let amount = format!("{:.decimals$}", cost.micros as f64 / 1e6);
    match &*cost.currency {
        "USD" => format!("${amount}"),
        currency => format!("{amount} {currency}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prices_show_small_amounts_and_other_currencies() {
        let price = |micros, currency: &str| {
            let currency = currency.into();
            price(&ChatCost { micros, currency })
        };
        assert_eq!(price(1_234_000, "USD"), "$1.23");
        assert_eq!(price(1_200, "USD"), "$0.0012");
        assert_eq!(price(500_000, "EUR"), "0.50 EUR");
    }
}
