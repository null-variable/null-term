//! What changed where an agent works, with comments on lines to send back to it.

use super::{AgentPanel, LeavePanel, row, small};
use crate::chrome::{Shades, button, main_button, panel_header, text};
use agent::diff::{self, FileDiff, Line, LineKind};
use gpui::{
    AnyElement, AppContext, Context, Div, Focusable, FontWeight, InteractiveElement, IntoElement,
    ListAlignment, ListState, ParentElement, Role, SharedString, StatefulInteractiveElement,
    Styled, Task, Window, div, list, px,
};
use mux_protocol::{AcpRequest, Chat, ChatState};

/// More of a line is not shown.
const MAX_CHARS: usize = 500;

pub struct Review {
    files: Vec<FileDiff>,
    rows: Vec<Row>,
    /// Lays out only the rows in view.
    list: ListState,
    problem: Option<SharedString>,
    comments: Vec<(Place, String)>,
    /// The line that the user comments on.
    selected: Option<Place>,
    /// Set until git has told the changes.
    loading: Option<Task<()>>,
}

/// A line, which can be found again after the files changed elsewhere.
#[derive(Clone, PartialEq)]
struct Place {
    path: String,
    line: Line,
}

enum Row {
    File(usize),
    Line(usize, usize),
    /// Has a comment, but is not in the changes any more.
    Lost(Place),
}

impl Review {
    fn set_files(&mut self, files: Vec<FileDiff>) {
        let is_there = |place: &Place| {
            let mut files = files.iter().filter(|file| file.path == place.path);
            files.any(|file| file.lines.contains(&place.line))
        };
        let places = self.comments.iter().map(|(place, _)| place);
        let lost = places.filter(|place| !is_there(place)).cloned();
        self.rows = lost.map(Row::Lost).collect();
        for (index, file) in files.iter().enumerate() {
            self.rows.push(Row::File(index));
            let lines = (0..file.lines.len()).map(|line| Row::Line(index, line));
            self.rows.extend(lines);
        }
        self.files = files;
        self.list.reset(self.rows.len());
    }

    fn place(&self, row: usize) -> Option<Place> {
        match self.rows.get(row)? {
            Row::File(_) => None,
            Row::Line(file, line) => {
                let file = &self.files[*file];
                let line = file.lines[*line].clone();
                let path = file.path.clone();
                (line.kind != LineKind::Note).then_some(Place { path, line })
            }
            Row::Lost(place) => Some(place.clone()),
        }
    }

    fn comment(&self, place: &Place) -> Option<&str> {
        let mut comments = self.comments.iter();
        let found = comments.find(|(other, _)| other == place);
        found.map(|(_, comment)| &**comment)
    }

    /// An empty comment removes the old one.
    fn set_comment(&mut self, place: Place, comment: &str) {
        self.comments.retain(|(other, _)| *other != place);
        // Its height changes.
        if let Some(row) =
            (0..self.rows.len()).find(|row| self.place(*row).as_ref() == Some(&place))
        {
            self.list.splice(row..row + 1, 1);
        }
        if !comment.trim().is_empty() {
            self.comments.push((place, comment.trim().into()));
        }
    }
}

impl Place {
    fn label(&self) -> String {
        let number = self.line.number.unwrap_or_default();
        format!("{}:{number}", self.path)
    }
}

/// The prompt that takes the comments to the agent.
fn feedback(comments: &[(Place, String)]) -> String {
    let mut text = String::from("Please address these review comments on the changes:");
    for (place, comment) in comments {
        let about = match place.line.kind {
            LineKind::Removed => " (removed line, numbered as before the change)",
            _ => "",
        };
        let (label, line) = (place.label(), &place.line.text);
        text.push_str(&format!("\n\n{label}{about}\n> {line}\n{comment}"));
    }
    text
}

pub fn plural(count: usize, thing: &str) -> String {
    let end = if count == 1 { "" } else { "s" };
    format!("{count} {thing}{end}")
}

fn mark(kind: LineKind) -> &'static str {
    match kind {
        LineKind::Same | LineKind::Note => " ",
        LineKind::Added => "+",
        LineKind::Removed => "−",
    }
}

/// How many lines a file gained and lost.
pub fn diff_counts(file: &FileDiff, shades: &Shades) -> impl Iterator<Item = Div> + use<> {
    let count = |kind, color| {
        let count = file.count(kind);
        (count > 0).then(|| text(11.5, color, format!("{}{count}", mark(kind))).flex_none())
    };
    let added = count(LineKind::Added, shades.green);
    added
        .into_iter()
        .chain(count(LineKind::Removed, shades.red))
}

pub fn diff_line(line: &Line, font: SharedString, shades: &Shades) -> Div {
    let color = match line.kind {
        LineKind::Same => shades.muted,
        LineKind::Added => shades.green,
        LineKind::Removed => shades.red,
        LineKind::Note => shades.dim,
    };
    let shown: String = line.text.chars().take(MAX_CHARS).collect();
    let shown = agent::visible(&shown.replace('\t', "    "));
    let number = line.number.map(|number| number.to_string());
    let code = div()
        .flex()
        .w_full()
        .gap(px(8.))
        .px(px(14.))
        .font_family(font)
        .text_size(px(12.))
        .text_color(color)
        .child(
            div()
                .flex()
                .flex_none()
                .justify_end()
                .w(px(36.))
                .children(number),
        )
        .child(div().flex_none().child(mark(line.kind)))
        .child(div().flex_1().min_w_0().child(shown));
    match line.kind {
        LineKind::Added | LineKind::Removed => code.bg(color.opacity(0.1)),
        _ => code,
    }
}

impl AgentPanel {
    pub(super) fn open_review(&mut self, cx: &mut Context<Self>) {
        self.review = Some(Review {
            files: Vec::new(),
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            problem: None,
            comments: Vec::new(),
            selected: None,
            loading: None,
        });
        // The field for messages is hidden now.
        cx.emit(LeavePanel);
        self.load_review(cx);
    }

    pub(super) fn close_review(&mut self, cx: &mut Context<Self>) {
        if self.review.take().is_some() {
            cx.emit(LeavePanel);
            cx.notify();
        }
    }

    fn load_review(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.chat(cx).map(|chat| chat.root.clone()) else {
            return;
        };
        let Some(review) = &mut self.review else {
            return;
        };
        let search = cx.background_spawn(async move { diff::changes(&root) });
        review.loading = Some(cx.spawn(async move |this, cx| {
            let result = search.await;
            let _ = this.update(cx, |this, cx| {
                let Some(review) = &mut this.review else {
                    return;
                };
                review.loading = None;
                review.problem = None;
                match result {
                    Ok(files) => review.set_files(files),
                    Err(error) => review.problem = Some(error.to_string().into()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn select_line(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(review) = &mut self.review else {
            return;
        };
        let Some(place) = review.place(row) else {
            return;
        };
        let old = review.comment(&place).unwrap_or_default().to_owned();
        review.selected = Some(place);
        self.comment.update(cx, |input, cx| input.set_text(old, cx));
        window.focus(&self.comment.focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn save_comment(&mut self, cx: &mut Context<Self>) {
        let comment = self.comment.read(cx).text().to_owned();
        if let Some(review) = &mut self.review
            && let Some(place) = review.selected.take()
        {
            review.set_comment(place, &comment);
            cx.emit(LeavePanel);
            cx.notify();
        }
    }

    /// Leaves the comment as it was.
    pub(super) fn cancel_comment(&mut self, cx: &mut Context<Self>) {
        if let Some(review) = &mut self.review {
            review.selected = None;
        }
        cx.emit(LeavePanel);
        cx.notify();
    }

    fn send_feedback(&mut self, cx: &mut Context<Self>) {
        let (Some(chat), Some(review)) = (self.shown, &self.review) else {
            return;
        };
        let text = feedback(&review.comments);
        let prompt = AcpRequest::Prompt { chat, text };
        self.request(prompt, cx, |this, result, cx| {
            // The comments stay if the agent did not get them.
            if result.is_ok() {
                this.close_review(cx);
            }
            this.check(result);
        });
    }

    pub(super) fn review_header(
        &self,
        review: &Review,
        chat: &Chat,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = |kind| -> usize { review.files.iter().map(|file| file.count(kind)).sum() };
        let summary = match review.files.len() {
            0 => String::new(),
            files => format!(
                "{} · +{} −{}",
                plural(files, "file"),
                count(LineKind::Added),
                count(LineKind::Removed)
            ),
        };
        let comments = (!review.comments.is_empty()).then(|| {
            let label = plural(review.comments.len(), "comment");
            if chat.state != ChatState::Ready {
                return text(11., shades.muted, label).into_any_element();
            }
            small(main_button(
                "review-send",
                format!("{label} → Send Feedback"),
                shades,
            ))
            .debug_selector(|| "review-send".into())
            .on_click(cx.listener(|this, _, _, cx| this.send_feedback(cx)))
            .into_any_element()
        });
        panel_header(shades)
            .child(
                small(button("review-back", "‹", shades))
                    .debug_selector(|| "review-back".into())
                    .on_click(cx.listener(|this, _, _, cx| this.close_review(cx))),
            )
            .child("Review")
            .child(
                text(11., shades.muted, summary)
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::NORMAL),
            )
            .child(
                row().flex_none().ml_auto().children(comments).child(
                    small(button("review-refresh", "Refresh", shades))
                        .on_click(cx.listener(|this, _, _, cx| this.load_review(cx))),
                ),
            )
    }

    pub(super) fn review_screen(
        &self,
        review: &Review,
        chat: &Chat,
        shades: &Shades,
        cx: &mut Context<Self>,
    ) -> Div {
        let hint = match &review.problem {
            Some(problem) => Some((problem.clone(), shades.red)),
            None if !review.rows.is_empty() => None,
            None if review.loading.is_some() => Some(("Reading the changes…".into(), shades.muted)),
            None => Some((
                "Nothing changed since the last commit.".into(),
                shades.muted,
            )),
        };
        let hint = hint.map(|(hint, color)| div().p(px(14.)).text_color(color).child(hint));
        let rows = list(
            review.list.clone(),
            cx.processor(|this, row, _, cx| this.review_row(row, cx)),
        );
        let bottom = match &review.selected {
            // The agent will not get any more comments.
            _ if matches!(chat.state, ChatState::Failed(_)) => {
                text(12., shades.muted, "The conversation is over.")
            }
            None => text(12., shades.muted, "Click a line to comment on it."),
            Some(place) => div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(text(11.5, shades.muted, agent::visible(&place.label())).truncate())
                .child(
                    row().child(self.field(&self.comment, shades)).child(
                        main_button("review-save", "Comment ⏎", shades)
                            .on_click(cx.listener(|this, _, _, cx| this.save_comment(cx))),
                    ),
                ),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .children(hint)
            .child(div().flex_1().min_h_0().child(rows.size_full()))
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

    fn review_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let look = terminal_view::appearance(cx);
        let shades = Shades::new(&look.colors);
        let font = SharedString::from(look.font.family.clone());
        let Some(review) = &self.review else {
            return div().into_any_element();
        };
        let (line, lost) = match review.rows.get(index) {
            None => return div().into_any_element(),
            Some(Row::File(file)) => {
                let file = &review.files[*file];
                return row()
                    .px(px(14.))
                    .pt(px(12.))
                    .pb(px(4.))
                    .child(
                        text(12., shades.foreground, agent::visible(&file.path))
                            .min_w_0()
                            .truncate(),
                    )
                    .children(diff_counts(file, &shades))
                    .into_any_element();
            }
            Some(Row::Line(file, line)) => (&review.files[*file].lines[*line], None),
            Some(Row::Lost(place)) => {
                let label = format!("{} is not in the changes any more", place.label());
                (&place.line, Some(agent::visible(&label)))
            }
        };
        let place = review.place(index);
        let is_selected = place.is_some() && place == review.selected;
        let can_comment = place.is_some();
        let comment = place.and_then(|place| review.comment(&place).map(str::to_owned));
        let comment = comment.map(|comment| {
            div()
                .mx(px(14.))
                .my(px(4.))
                .px(px(10.))
                .py(px(6.))
                .border_l_2()
                .border_color(shades.accent)
                .bg(shades.background)
                .child(comment)
        });
        let code = diff_line(line, font, &shades);
        let code = if is_selected {
            code.bg(shades.accent.opacity(0.25))
        } else {
            code
        };
        let lost = lost.map(|lost| {
            let lost = text(11.5, shades.yellow, lost).truncate();
            lost.px(px(14.)).pt(px(8.))
        });
        let row = div()
            .id(("review-line", index))
            .debug_selector(move || format!("review-line-{index}"))
            .children(lost)
            .child(code)
            .children(comment);
        if !can_comment {
            return row.into_any_element();
        }
        row.role(Role::Button)
            .aria_label(format!("{} {}", mark(line.kind), line.text))
            .aria_selected(is_selected)
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| this.select_line(index, window, cx)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(kind: LineKind, number: u32, text: &str) -> Line {
        Line {
            kind,
            number: Some(number),
            text: text.into(),
        }
    }

    fn file(lines: Vec<Line>) -> FileDiff {
        FileDiff {
            path: "a.rs".into(),
            lines,
        }
    }

    #[test]
    fn comments_outlive_their_line_and_go_to_the_agent() {
        let mut review = Review {
            files: Vec::new(),
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            problem: None,
            comments: Vec::new(),
            selected: None,
            loading: None,
        };
        let (old, new) = (
            line(LineKind::Removed, 3, "old"),
            line(LineKind::Added, 3, "new"),
        );
        review.set_files(vec![file(vec![old.clone(), new])]);
        assert!(review.place(0).is_none(), "the name of the file");
        review.set_comment(review.place(1).unwrap(), "keep it");
        review.set_comment(review.place(2).unwrap(), "wrong");
        review.set_comment(review.place(2).unwrap(), " why? ");

        review.set_files(vec![file(vec![old])]);
        assert!(matches!(review.rows[0], Row::Lost(_)));
        assert_eq!(review.rows.len(), 3);
        assert_eq!(
            feedback(&review.comments),
            "Please address these review comments on the changes:\n\n\
             a.rs:3 (removed line, numbered as before the change)\n> old\nkeep it\n\n\
             a.rs:3\n> new\nwhy?"
        );
        review.set_comment(review.place(0).unwrap(), " ");
        assert_eq!(review.comments.len(), 1);
    }
}
