//! Tells screen readers about new output, without the user having to look for it.

use accesskit::{Live, Node, Role};
use gpui::{
    App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId, Pixels,
    Position, SharedString, Style, Window, relative, size,
};
use std::panic::Location;

/// The lines up to the cursor, whose own line may still grow.
#[derive(Debug, PartialEq)]
pub struct Heard {
    pub cols: u16,
    pub lines: Vec<String>,
}

impl Heard {
    /// The finished lines in `now` that were not there before. What the user typed is on the line of
    /// the cursor, so it is left out.
    pub fn news(&self, now: &Self) -> String {
        // Lines wrap at other places.
        if self.cols != now.cols {
            return String::new();
        }
        let Some((_, finished)) = now.lines.split_last() else {
            return String::new();
        };
        let Some((partial, old)) = self.lines.split_last() else {
            return finished.join("\n");
        };
        // The screen may have scrolled by any number of lines.
        let kept = (0..=old.len()).find_map(|scrolled| {
            let kept = &old[scrolled..];
            // Nothing is left that could show how far.
            if scrolled > 0 && kept.is_empty() && partial.is_empty() {
                return None;
            }
            let rest = now.lines.strip_prefix(kept)?.first()?;
            rest.starts_with(partial.as_str()).then_some(kept.len())
        });
        let fresh: Vec<&str> = match kept {
            Some(kept) => finished
                .iter()
                .skip(kept)
                .enumerate()
                .map(|(index, line)| match index {
                    0 => line.strip_prefix(partial.as_str()).unwrap_or(line),
                    _ => line,
                })
                .collect(),
            // Too much came at once, or a program drew over its lines.
            None => finished
                .iter()
                .enumerate()
                .filter(|(row, line)| self.lines.get(*row) != Some(line))
                .map(|(_, line)| line.as_str())
                .collect(),
        };
        let fresh = fresh.into_iter().filter(|line| !line.trim().is_empty());
        fresh.collect::<Vec<_>>().join("\n")
    }
}

/// Shows nothing. Screen readers say its text whenever that changes.
pub struct Announcement(pub SharedString);

impl Element for Announcement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some("announcement".into())
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = Style {
            position: Position::Absolute,
            size: size(relative(1.).into(), relative(1.).into()),
            ..Style::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    // Windows and Linux say the name, which only this role takes from the value that macOS says.
    fn a11y_role(&self) -> Option<Role> {
        Some(Role::Label)
    }

    fn write_a11y_info(&self, node: &mut Node) {
        node.set_value(self.0.to_string());
        node.set_live(Live::Polite);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(lines: &[&str]) -> Heard {
        Heard {
            cols: 80,
            lines: lines.iter().map(|line| line.to_string()).collect(),
        }
    }

    #[test]
    fn only_finished_new_lines_are_news() {
        let news = |old: &[&str], new: &[&str]| heard(old).news(&heard(new));
        assert_eq!(news(&["$"], &["$ ls"]), "");
        assert_eq!(news(&["$ ls"], &["$ ls", "a", "", "b", "$"]), "a\nb");
        // The rest of a line that was announced in part.
        assert_eq!(news(&["load"], &["loading", "$"]), "ing");
        // Scrolled by two lines.
        assert_eq!(news(&["a", "b", "c"], &["c", "d", "$"]), "d");
        // Scrolled by more than a screen.
        assert_eq!(news(&["a", "b", "$ x"], &["p", "q", "$"]), "p\nq");
        // Drawn over.
        assert_eq!(news(&["one", "10%", ""], &["one", "20%", ""]), "20%");
        assert_eq!(news(&["a", "b", "$"], &["$"]), "");
        assert_eq!(news(&["a", "$"], &["a", "$"]), "");
    }

    #[test]
    fn another_width_is_no_news() {
        let mut narrow = heard(&["a", "b", "$"]);
        narrow.cols = 40;
        assert_eq!(heard(&["ab", "$"]).news(&narrow), "");
    }
}
