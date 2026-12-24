//! Asks for a new branch to work on in a worktree of its own.

use crate::{
    chrome::{Shades, button, dialog, field, main_button, over_window, text},
    workspace::short_path,
};
use agent::worktree;
use gpui::{
    AppContext, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement,
    IntoElement, KeyDownEvent, ParentElement, Render, SharedString, StatefulInteractiveElement,
    Styled, Window, div, px,
};
use std::path::PathBuf;
use terminal_view::TextInput;

pub enum WorktreeFormEvent {
    /// The worktree is at `path`. The command to run there may be empty.
    Created {
        path: PathBuf,
        command: String,
    },
    Close,
}

pub struct WorktreeForm {
    /// The branch starts from the commit that this repository or worktree is at.
    from: Option<PathBuf>,
    branch: Entity<TextInput>,
    command: Entity<TextInput>,
    /// While git is at work.
    creating: bool,
    problem: Option<SharedString>,
}

impl EventEmitter<WorktreeFormEvent> for WorktreeForm {}

impl WorktreeForm {
    pub fn new(from: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        Self {
            from,
            branch: cx.new(|cx| TextInput::new("feat/my-change", cx)),
            command: cx.new(|cx| TextInput::new("Optional, such as claude", cx)),
            creating: false,
            problem: None,
        }
    }

    #[cfg(all(test, unix))]
    pub fn has_problem(&self) -> bool {
        self.problem.is_some()
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        if self.creating {
            return;
        }
        cx.notify();
        let Some(from) = self.from.clone() else {
            return;
        };
        let branch = self.branch.read(cx).text().trim().to_owned();
        if branch.is_empty() {
            self.problem = Some("Enter a name for the branch".into());
            return;
        }
        let command = self.command.read(cx).text().trim().to_owned();
        self.creating = true;
        self.problem = None;
        // Git can take long in large repositories, and runs the user's hooks.
        let creating = cx.background_executor().spawn(async move {
            let path = worktree::place(&from, &branch)?;
            worktree::add(&from, &branch, &path)?;
            Ok::<_, std::io::Error>(path)
        });
        cx.spawn(async move |this, cx| {
            let result = creating.await;
            let _ = this.update(cx, |this, cx| {
                this.creating = false;
                match result {
                    Ok(path) => cx.emit(WorktreeFormEvent::Created { path, command }),
                    Err(error) => this.problem = Some(error.to_string().into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(WorktreeFormEvent::Close),
            "enter" => self.create(cx),
            "tab" | "up" | "down" => {
                let branch = self.branch.focus_handle(cx);
                let next = if branch.is_focused(window) {
                    self.command.focus_handle(cx)
                } else {
                    branch
                };
                window.focus(&next, cx);
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

impl Focusable for WorktreeForm {
    fn focus_handle(&self, cx: &gpui::App) -> FocusHandle {
        self.branch.focus_handle(cx)
    }
}

impl Render for WorktreeForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        let note = match &self.from {
            None => "Open a shell in a Git repository first.".into(),
            Some(_) if self.creating => "Creating the worktree…".into(),
            Some(from) => format!("Starts from the current commit of {}", short_path(from)),
        };
        let problem = self.problem.clone();
        // Git explains some problems in several lines.
        let problem = problem.map(|problem| text(12., shades.red, problem).whitespace_normal());
        let create = self.from.is_some().then(|| {
            main_button("worktree-create", "Create", &shades)
                .debug_selector(|| "worktree-create".into())
                .on_click(cx.listener(|this, _, _, cx| this.create(cx)))
        });
        let form = dialog("worktree-form", &shades)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(text(14., shades.foreground, "New Worktree"))
            .child(field("Branch", self.branch.clone(), &shades))
            .child(field("Run", self.command.clone(), &shades))
            .child(text(11.5, shades.muted, note).truncate())
            .children(problem)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button("worktree-cancel", "Cancel", &shades)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(WorktreeFormEvent::Close))),
                    )
                    .children(create),
            );
        over_window(form)
    }
}
