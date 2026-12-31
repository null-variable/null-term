//! The files that are open in place of the terminals, with a tab for each.

use super::Workspace;
use crate::{
    chrome::{SIDE_ITEM, Shades, text},
    file_view::{FileView, OpenFile, Source},
    remote_files::{RemoteFiles, Sent},
};
use gpui::{
    AnyElement, App, AppContext, Context, Div, Entity, Focusable, InteractiveElement, IntoElement,
    ParentElement, PromptLevel, Role, StatefulInteractiveElement, Styled, Window, WindowHandle,
    div, prelude::FluentBuilder, px,
};

#[derive(Default)]
pub(super) struct Files {
    open: Vec<Entity<FileView>>,
    /// `None` while the terminals are in view.
    shown: Option<Entity<FileView>>,
}

impl Files {
    pub fn shown(&self) -> Option<&Entity<FileView>> {
        self.shown.as_ref()
    }

    pub fn has_unsaved(&self, cx: &App) -> bool {
        self.open.iter().any(|file| file.read(cx).is_unsaved(cx))
    }
}

/// A window with something that is not saved. Leaves out the one that is being updated.
pub fn unsaved_window(cx: &App) -> Option<WindowHandle<Workspace>> {
    let windows = cx.windows().into_iter();
    let mut windows = windows.filter_map(|window| window.downcast::<Workspace>());
    windows.find(|window| {
        window
            .read(cx)
            .is_ok_and(|workspace| workspace.files.has_unsaved(cx))
    })
}

/// Goes on once the user agreed to lose what is not saved in any window.
pub fn after_files(cx: &mut App, then: impl FnOnce(&mut App) + 'static) {
    // The window that this comes from can only be read once it is done.
    cx.defer(move |cx| {
        let Some(window) = unsaved_window(cx) else {
            return then(cx);
        };
        let _ = window.update(cx, |workspace, window, cx| {
            window.activate_window();
            workspace.ask_about_files(window, cx, |_, cx| after_files(cx, then));
        });
    });
}

impl Workspace {
    pub fn open_file(&mut self, source: Source, window: &mut Window, cx: &mut Context<Self>) {
        self.open_file_of(source, None, window, cx);
    }

    /// `remote` sends the file back if it is one of a host.
    pub(super) fn open_file_of(
        &mut self,
        source: Source,
        remote: Option<Entity<RemoteFiles>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut open = self.files.open.iter();
        let file = open.find(|file| file.read(cx).source == source).cloned();
        let file = file.unwrap_or_else(|| {
            let file = cx.new(|cx| FileView::new(source, remote, window, cx));
            cx.observe(&file, |_, _, cx| cx.notify()).detach();
            cx.subscribe_in(&file, window, |this, _, open: &OpenFile, window, cx| {
                this.open_file(Source::File(open.0.clone()), window, cx);
            })
            .detach();
            self.files.open.push(file.clone());
            file
        });
        self.show_file(Some(file), cx);
        self.show_active(window, cx);
    }

    fn show_file(&mut self, file: Option<Entity<FileView>>, cx: &mut Context<Self>) {
        self.files.shown = file;
        for file in &self.files.open {
            let is_shown = self.files.shown.as_ref() == Some(file);
            file.update(cx, |file, cx| file.set_shown(is_shown, cx));
        }
        cx.notify();
    }

    /// Brings the terminals back in view.
    pub(super) fn leave_file(&mut self, cx: &mut Context<Self>) {
        if self.files.shown.is_some() {
            self.show_file(None, cx);
        }
    }

    pub(super) fn focus_file(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(file) = &self.files.shown
            && !self.is_covered()
            && !file.read(cx).has_focus(window, cx)
        {
            window.focus(&file.focus_handle(cx), cx);
        }
    }

    fn forget_file(
        &mut self,
        file: &Entity<FileView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.files.open.iter().position(|open| open == file) else {
            return;
        };
        self.files.open.remove(index);
        file.update(cx, |file, cx| file.forget_picture(cx));
        if self.files.shown.as_ref() == Some(file) {
            let next = self.files.open.get(index).or(self.files.open.last());
            self.show_file(next.cloned(), cx);
        }
        self.show_active(window, cx);
    }

    /// Asks first if something is not saved, or does not reach its host.
    pub(super) fn close_file(
        &mut self,
        file: Entity<FileView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // What is on its way mostly arrives before anybody could answer.
        let arriving = file.update(cx, |file, cx| file.settles(cx));
        let Some(arriving) = arriving else {
            return self.ask_to_close(file, window, cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            arriving.await;
            let _ = this.update_in(cx, |this, window, cx| this.ask_to_close(file, window, cx));
        })
        .detach();
    }

    fn ask_to_close(
        &mut self,
        file: Entity<FileView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = file.read(cx);
        let (name, is_edited, sent) = (view.source.name(), view.is_edited(), view.sent(cx));
        if !is_edited && matches!(sent, Sent::Yes) {
            self.forget_file(&file, window, cx);
            return;
        }
        // It may be closed since.
        if self.asking || !self.files.open.contains(&file) {
            return;
        }
        self.asking = true;
        let (title, detail, first) = if is_edited {
            let detail = "They are lost if you don't save them.";
            (format!("Save the changes to {name}?"), detail, "Save")
        } else {
            let title = format!("{name} has not reached the host. Close it anyway?");
            let lost = "What you saved is lost if you close it.";
            match sent {
                Sent::Conflict(_) => {
                    let detail = "The file there has changed in the meantime. What you saved is \
                                  lost if you close it.";
                    (title, detail, "Overwrite")
                }
                Sent::Sending => (title, "It is still on its way.", "Keep Waiting"),
                Sent::Yes | Sent::No => (title, lost, "Try Again"),
            }
        };
        let second = if is_edited {
            "Don't Save"
        } else {
            "Close Anyway"
        };
        let answers = [first, second, "Cancel"];
        let answer = window.prompt(PromptLevel::Warning, &title, Some(detail), &answers, cx);
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update(cx, |this, _| this.asking = false);
            match answer {
                Ok(0) if is_edited => {
                    let saving = file.update(cx, |file, cx| file.save(false, cx));
                    // If it fails, the file tells why.
                    if !saving.await {
                        return;
                    }
                }
                Ok(0) => file.update(cx, |file, cx| file.send_anyway(cx)),
                Ok(1) => {
                    let _ = this.update_in(cx, |this, window, cx| {
                        this.discard_file(&file, window, cx);
                    });
                    return;
                }
                _ => return,
            }
            let _ = this.update_in(cx, |this, window, cx| this.close_file(file, window, cx));
        })
        .detach();
    }

    /// Closes a file along with what is not saved.
    fn discard_file(
        &mut self,
        file: &Entity<FileView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        file.update(cx, |file, cx| file.discard(cx));
        self.forget_file(file, window, cx);
    }

    /// Goes on if the user agrees to lose what is not saved in this window.
    pub(super) fn ask_about_files(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Window, &mut App) + 'static,
    ) {
        if self.asking {
            return;
        }
        self.asking = true;
        let edited = self.files.open.iter().map(|file| file.read(cx));
        let names = edited.filter(|file| file.is_unsaved(cx));
        let names: Vec<_> = names.map(|file| file.source.name()).collect();
        let title = "Some files are not saved. Close them anyway?";
        let detail = names.join("\n");
        let answers = ["Don't Save", "Cancel"];
        let answer = window.prompt(PromptLevel::Warning, title, Some(&detail), &answers, cx);
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let is_agreed = answer == Ok(0);
            let _ = this.update_in(cx, |this, window, cx| {
                this.asking = false;
                if !is_agreed {
                    return;
                }
                let edited = this.files.open.iter();
                let edited = edited.filter(|file| file.read(cx).is_unsaved(cx)).cloned();
                for file in edited.collect::<Vec<_>>() {
                    this.discard_file(&file, window, cx);
                }
            });
            if is_agreed {
                let _ = cx.update(then);
            }
        })
        .detach();
    }

    /// The terminals or the open file, and the tabs to choose between them.
    pub(super) fn center(
        &self,
        terminals: Div,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.files.open.is_empty() {
            return terminals.into_any_element();
        }
        let tab = |id: usize, name: String, is_shown: bool| {
            let raised = shades.raised;
            let color = match is_shown {
                true => shades.foreground,
                false => shades.muted,
            };
            div()
                .id(("file-tab", id))
                .group(SIDE_ITEM)
                .role(Role::Tab)
                .aria_label(name.clone())
                .aria_selected(is_shown)
                .debug_selector(move || format!("file-tab-{id}"))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .h_full()
                .px(px(12.))
                .border_r_1()
                .border_color(shades.border)
                .cursor_pointer()
                .when(is_shown, |tab| tab.bg(shades.background))
                .hover(move |tab| tab.bg(raised))
                .child(text(12., color, name).max_w(px(200.)).truncate())
        };
        let shown = self.files.shown.as_ref();
        let first = tab(0, "Terminal".into(), shown.is_none()).on_click(cx.listener(
            |this, _, window, cx| {
                this.leave_file(cx);
                this.show_active(window, cx);
            },
        ));
        let files = self.files.open.iter().enumerate().map(|(index, file)| {
            let view = file.read(cx);
            let is_shown = shown == Some(file);
            let (opened, closed) = (file.clone(), file.clone());
            let accent = shades.accent;
            let close = text(12.5, shades.muted, "×")
                .id(("close-file", index))
                .role(Role::Button)
                .aria_label("Close File")
                .debug_selector(move || format!("close-file-{}", index + 1))
                .hover(move |close| close.text_color(accent))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.close_file(closed.clone(), window, cx);
                    cx.stop_propagation();
                }));
            let kind = match &view.source {
                Source::File(_) => String::new(),
                Source::Remote { host, .. } => format!(" ({})", agent::visible(host)),
                Source::Changes { .. } => " (changes)".into(),
            };
            let name = format!("{}{kind}", view.source.name());
            tab(index + 1, name, is_shown)
                .children(
                    view.is_edited()
                        .then(|| crate::chrome::dot(shades.accent).flex_none()),
                )
                .child(close)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_file(Some(opened.clone()), cx);
                    this.show_active(window, cx);
                }))
        });
        let tabs = div()
            .id("file-tabs")
            .role(Role::TabList)
            .debug_selector(|| "file-tabs".into())
            .flex()
            .flex_none()
            .h(px(34.))
            .overflow_x_scroll()
            .bg(shades.bar)
            .border_b_1()
            .border_color(shades.border)
            .child(first)
            .children(files);
        let content = match shown {
            Some(file) => div()
                .flex_1()
                .min_h_0()
                .child(file.clone())
                .into_any_element(),
            None => terminals.min_h_0().into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(tabs)
            .child(content)
            .into_any_element()
    }
}
