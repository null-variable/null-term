//! What happened in the folder of the focused pane: the changes since the last commit, the commits
//! of its branch, and what agents did and used there. Only shows it, and changes nothing.

use crate::{
    agent_panel::{diff_counts, diff_line, plural},
    chrome::{Shades, button, panel_header, right_panel, text},
    file_panel::WIDTH,
    file_view::Source,
    remote_files::age,
};
use agent::{
    diff::{self, FileDiff, LineKind},
    history::{self, Session, Tokens},
    log::{self, Commit},
    worktree,
};
use gpui::{
    AnyElement, Context, Div, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    ListAlignment, ListState, ParentElement, Render, Role, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, div, list, px,
};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MOST_COMMITS: usize = 500;
/// How often to look for changes, which agents make without the shell telling.
const CHECK_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SourceView {
    Changes,
    Commits,
    Usage,
}

/// The user wants to go on with a session of an agent.
pub struct ResumeSession {
    pub dir: PathBuf,
    pub command: String,
}

pub struct SourcePanel {
    root: Option<PathBuf>,
    /// `None` while the panel is hidden.
    shown: Option<SourceView>,
    branch: Option<String>,
    changes: Files,
    commits: Vec<Commit>,
    /// The one that the user opened.
    commit: Option<(Commit, Files)>,
    sessions: Vec<Session>,
    rows: Vec<Row>,
    /// Lays out only the rows in view.
    list: ListState,
    /// Why there is nothing to show.
    note: Option<SharedString>,
    _loading: Task<()>,
}

#[derive(Default)]
struct Files {
    files: Vec<FileDiff>,
    /// The paths of those whose lines are shown.
    open: HashSet<String>,
}

#[derive(Clone, Copy)]
enum Row {
    File(usize),
    Line(usize, usize),
    Commit(usize),
    Session(usize),
}

enum Loaded {
    Changes(Vec<FileDiff>),
    Commits(Vec<Commit>),
    Commit(Vec<FileDiff>),
    Sessions(Vec<Session>),
}

impl EventEmitter<ResumeSession> for SourcePanel {}
impl EventEmitter<Source> for SourcePanel {}

/// Runs git and reads files. The error is one to show.
fn read(
    root: &Path,
    view: SourceView,
    commit: Option<&str>,
) -> Result<(Option<String>, Loaded), String> {
    if view == SourceView::Usage {
        return Ok((None, Loaded::Sessions(history::sessions(root))));
    }
    if worktree::root(root).is_none() {
        return Err("This folder is not in a Git repository.".into());
    }
    let loaded = match (view, commit) {
        (SourceView::Commits, Some(id)) => diff::of_commit(root, id).map(Loaded::Commit),
        (SourceView::Commits, None) => log::commits(root, MOST_COMMITS).map(Loaded::Commits),
        _ => diff::changes(root).map(Loaded::Changes),
    };
    let loaded = loaded.map_err(|error| error.to_string())?;
    Ok((worktree::branch(root), loaded))
}

impl SourcePanel {
    pub fn new() -> Self {
        Self {
            root: None,
            shown: None,
            branch: None,
            changes: Files::default(),
            commits: Vec::new(),
            commit: None,
            sessions: Vec::new(),
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            note: None,
            _loading: Task::ready(()),
        }
    }

    #[cfg(all(test, unix))]
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn show(&mut self, view: Option<SourceView>, cx: &mut Context<Self>) {
        if self.shown != view {
            self.shown = view;
            self.commit = None;
            self.restart(cx);
        }
    }

    /// Call also when something may have changed there. `None` if it is not on this computer.
    pub fn set_root(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.root != root {
            self.root = root;
            self.changes = Files::default();
            self.commit = None;
            self.restart(cx);
        } else if self.commit.is_none() && self.shown != Some(SourceView::Usage) {
            // A commit stays the same, and reading all sessions takes longer.
            self.load(cx);
        }
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        self.rows.clear();
        self.list.reset(0);
        self.note = Some(match self.root {
            Some(_) => "Loading…".into(),
            None => {
                "Only for folders of this computer, once the session has told its folder.".into()
            }
        });
        self.load(cx);
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(view)) = (self.root.clone(), self.shown) else {
            self._loading = Task::ready(());
            return;
        };
        let commit = self.commit.as_ref().map(|(commit, _)| commit.id.clone());
        self._loading = cx.spawn(async move |this, cx| {
            loop {
                let begin = Instant::now();
                let (root, commit) = (root.clone(), commit.clone());
                let reading = async move { read(&root, view, commit.as_deref()) };
                let result = cx.background_executor().spawn(reading).await;
                let is_gone = this.update(cx, |this, cx| this.take(result, cx)).is_err();
                if is_gone || view != SourceView::Changes {
                    return;
                }
                // Large repositories must not keep the computer busy.
                let mut wait = CHECK_INTERVAL.max(begin.elapsed() * 10);
                loop {
                    cx.background_executor().timer(wait).await;
                    wait = CHECK_INTERVAL;
                    if cx.update(|cx| cx.active_window().is_some()) {
                        break;
                    }
                }
            }
        });
    }

    fn take(&mut self, result: Result<(Option<String>, Loaded), String>, cx: &mut Context<Self>) {
        let (branch, loaded) = match result {
            Ok(loaded) => loaded,
            Err(problem) => {
                self.rows.clear();
                self.list.reset(0);
                self.note = Some(problem.into());
                cx.notify();
                return;
            }
        };
        self.branch = branch;
        let empty = match loaded {
            Loaded::Changes(files) => {
                self.changes.files = files;
                "Nothing changed since the last commit."
            }
            Loaded::Commits(commits) => {
                self.commits = commits;
                "This branch has no commits yet."
            }
            Loaded::Commit(files) => {
                if let Some((_, shown)) = &mut self.commit {
                    shown.files = files;
                }
                "This commit changed no files."
            }
            Loaded::Sessions(sessions) => {
                self.sessions = sessions;
                "No sessions of Claude Code, Codex or Gajae Code in this folder."
            }
        };
        self.set_rows(cx);
        self.note = self.rows.is_empty().then(|| empty.into());
    }

    fn files(&self) -> &Files {
        self.commit
            .as_ref()
            .map_or(&self.changes, |(_, files)| files)
    }

    /// Keeps the place that the user scrolled to.
    fn set_rows(&mut self, cx: &mut Context<Self>) {
        self.rows = match self.shown {
            Some(SourceView::Commits) if self.commit.is_none() => {
                (0..self.commits.len()).map(Row::Commit).collect()
            }
            Some(SourceView::Usage) => (0..self.sessions.len()).map(Row::Session).collect(),
            _ => {
                let Files { files, open } = self.files();
                let rows = files.iter().enumerate().flat_map(|(index, file)| {
                    let count = match open.contains(&file.path) {
                        true => file.lines.len(),
                        false => 0,
                    };
                    let lines = (0..count).map(move |line| Row::Line(index, line));
                    std::iter::once(Row::File(index)).chain(lines)
                });
                rows.collect()
            }
        };
        let top = self.list.logical_scroll_top();
        self.list.reset(self.rows.len());
        self.list.scroll_to(top);
        cx.notify();
    }

    fn toggle_file(&mut self, path: &str, cx: &mut Context<Self>) {
        let files = match &mut self.commit {
            Some((_, files)) => files,
            None => &mut self.changes,
        };
        if !files.open.remove(path) {
            files.open.insert(path.into());
        }
        self.set_rows(cx);
    }

    fn open_commit(&mut self, commit: Option<Commit>, cx: &mut Context<Self>) {
        self.commit = commit.map(|commit| (commit, Files::default()));
        self.restart(cx);
    }

    /// About all of what is shown.
    fn summary(&self) -> String {
        if self.rows.is_empty() {
            return String::new();
        }
        match self.shown {
            Some(SourceView::Usage) => {
                let mut tokens = Tokens::default();
                self.sessions
                    .iter()
                    .for_each(|session| tokens.add(session.tokens));
                let count = plural(self.sessions.len(), "session");
                let (input, output) = (short(tokens.input), short(tokens.output));
                format!("{count} · {input} in, {output} out")
            }
            Some(SourceView::Commits) if self.commit.is_none() => match self.commits.len() {
                MOST_COMMITS => format!("Newest {MOST_COMMITS} commits"),
                count => plural(count, "commit"),
            },
            _ => {
                let files = &self.files().files;
                let count = |kind| files.iter().map(|file| file.count(kind)).sum::<usize>();
                format!(
                    "{} · +{} −{}",
                    plural(files.len(), "file"),
                    count(LineKind::Added),
                    count(LineKind::Removed)
                )
            }
        }
    }

    fn header(&self, shades: &Shades, cx: &mut Context<Self>) -> Div {
        let small = |id: &'static str, label: &'static str| {
            button(id, label, shades)
                .debug_selector(move || id.into())
                .text_size(px(11.))
                .px(px(7.))
                .py(px(1.))
        };
        let back = self.commit.is_some().then(|| {
            small("source-back", "‹")
                .aria_label("All Commits")
                .on_click(cx.listener(|this, _, _, cx| this.open_commit(None, cx)))
        });
        let title = match (&self.commit, self.shown, &self.branch) {
            (Some((commit, _)), ..) => commit.id.chars().take(7).collect(),
            (_, Some(SourceView::Usage), _) => "Agents".into(),
            (.., Some(branch)) => format!("⎇ {}", agent::visible(branch)),
            _ => String::new(),
        };
        panel_header(shades)
            .children(back)
            .child(div().min_w_0().truncate().child(title))
            .child(
                text(11., shades.muted, self.summary())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::NORMAL),
            )
            .child(
                small("source-refresh", "Refresh")
                    .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
            )
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let look = terminal_view::appearance(cx);
        let shades = Shades::new(&look.colors);
        let raised = shades.raised;
        let line = || div().flex().items_center().gap(px(8.)).whitespace_nowrap();
        let first = |label: &str| {
            text(12.5, shades.foreground, agent::visible(label))
                .flex_1()
                .min_w_0()
                .truncate()
        };
        let block = |id: &'static str, name: String| {
            div()
                .id((id, index))
                .aria_label(name)
                .debug_selector(move || format!("{id}-{index}"))
                .px(px(14.))
                .py(px(5.))
                .hover(move |row| row.bg(raised))
        };
        match self.rows.get(index) {
            None => div().into_any_element(),
            Some(Row::File(file)) => {
                let files = self.files();
                let file = &files.files[*file];
                let is_open = files.open.contains(&file.path);
                let path = file.path.clone();
                let folded = path.clone();
                let fold = text(11., shades.muted, if is_open { "▾" } else { "▸" })
                    .id(("source-fold", index))
                    .role(Role::Button)
                    .aria_label("Show Lines Here")
                    .aria_expanded(is_open)
                    .debug_selector(move || format!("source-fold-{index}"))
                    .flex_none()
                    .px(px(3.))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_file(&folded, cx);
                        cx.stop_propagation();
                    }));
                block("source-file", path.clone())
                    .role(Role::Button)
                    .cursor_pointer()
                    .child(
                        line()
                            .child(fold)
                            .child(first(&path))
                            .children(diff_counts(file, &shades)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let Some(root) = this.root.clone() else {
                            return;
                        };
                        let commit = this.commit.as_ref().map(|(commit, _)| commit.id.clone());
                        let path = path.clone();
                        cx.emit(Source::Changes { root, commit, path });
                    }))
                    .into_any_element()
            }
            Some(Row::Line(file, line)) => {
                let line = &self.files().files[*file].lines[*line];
                diff_line(line, look.font.family.clone().into(), &shades).into_any_element()
            }
            Some(Row::Commit(commit)) => {
                let commit = self.commits[*commit].clone();
                let time = UNIX_EPOCH + Duration::from_secs(commit.time);
                let id: String = commit.id.chars().take(7).collect();
                let about = format!("{id} · {} · {}", commit.author, since(time));
                let refs = (!commit.refs.is_empty()).then(|| {
                    text(11., shades.accent, agent::visible(&commit.refs))
                        .max_w(px(130.))
                        .truncate()
                });
                block("source-commit", commit.subject.clone())
                    .role(Role::Button)
                    .cursor_pointer()
                    .child(line().child(first(&commit.subject)).children(refs))
                    .child(text(11., shades.muted, agent::visible(&about)).truncate())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.open_commit(Some(commit.clone()), cx);
                    }))
                    .into_any_element()
            }
            Some(Row::Session(session)) => {
                let session = &self.sessions[*session];
                let model = session.model.as_deref().unwrap_or("unknown model");
                let about = format!("{} · {model} · {}", session.agent, since(session.time));
                let (dir, command) = (session.dir.clone(), session.resume.clone());
                let resume = button(("source-resume", index), "Resume", &shades)
                    .debug_selector(move || format!("source-resume-{index}"))
                    .text_size(px(11.))
                    .px(px(7.))
                    .py(px(1.))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        let (dir, command) = (dir.clone(), command.clone());
                        cx.emit(ResumeSession { dir, command });
                    }));
                block("source-session", session.title.clone())
                    .child(line().child(first(&session.title)).child(resume))
                    .child(text(11., shades.muted, agent::visible(&about)).truncate())
                    .child(text(11., shades.muted, used(session.tokens)).truncate())
                    .into_any_element()
            }
        }
    }
}

fn since(time: SystemTime) -> String {
    let passed = SystemTime::now().duration_since(time).unwrap_or_default();
    match age(passed.as_secs()) {
        now if now == "now" => now,
        age => format!("{age} ago"),
    }
}

fn used(tokens: Tokens) -> String {
    let Tokens {
        input,
        cached,
        output,
    } = tokens;
    let cached = match input {
        0 => String::new(),
        _ => format!(" ({}% cached)", cached * 100 / input),
    };
    format!("{} in{cached}, {} out", short(input), short(output))
}

fn short(count: u64) -> String {
    match count {
        0..1000 => count.to_string(),
        1000..1_000_000 => format!("{}k", count / 1000),
        _ => format!("{:.1}M", count as f64 / 1e6),
    }
}

impl Render for SourcePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shades = Shades::new(&terminal_view::appearance(cx).colors);
        let about = self.commit.as_ref().map(|(commit, _)| {
            div()
                .flex_none()
                .px(px(14.))
                .py(px(8.))
                .border_b_1()
                .border_color(shades.border)
                .child(text(
                    12.5,
                    shades.foreground,
                    agent::visible(&commit.subject),
                ))
                .child(text(11., shades.muted, agent::visible(&commit.author)))
        });
        let note = self.note.clone().map(|note| {
            text(12., shades.muted, note)
                .debug_selector(|| "source-note".into())
                .p(px(14.))
        });
        let rows = list(
            self.list.clone(),
            cx.processor(|this, row, _, cx| this.row(row, cx)),
        );
        right_panel(WIDTH, &shades)
            .debug_selector(|| "source-panel".into())
            .child(self.header(&shades, cx))
            .children(about)
            .children(note)
            .child(div().flex_1().min_h_0().child(rows.size_full()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_short() {
        let tokens = |input, cached, output| Tokens {
            input,
            cached,
            output,
        };
        assert_eq!(used(tokens(0, 0, 0)), "0 in, 0 out");
        assert_eq!(
            used(tokens(1_250_000, 1_000_000, 4200)),
            "1.2M in (80% cached), 4k out"
        );
    }
}
