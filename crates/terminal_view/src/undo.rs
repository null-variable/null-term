//! Takes back changes to a text.

use std::ops::Range;

const MAX_STEPS: usize = 100;

/// What to put back in place of `range`, and the caret after that.
struct Step {
    range: Range<usize>,
    text: String,
    caret: usize,
}

#[derive(Default)]
pub struct History {
    past: Vec<Step>,
    future: Vec<Step>,
    /// Where the last typed character ends. The next one there belongs to the same step.
    typed_to: Option<usize>,
}

impl History {
    /// Call before `new` takes the place of `range`. Each typed word is one step.
    pub fn record(&mut self, text: &str, caret: usize, range: &Range<usize>, new: &str) {
        if range.is_empty() && new.is_empty() {
            return;
        }
        let is_typed = new.chars().count() == 1;
        let goes_on = is_typed
            && range.is_empty()
            && self.typed_to == Some(range.start)
            && !new.starts_with(char::is_whitespace);
        let end = range.start + new.len();
        match self.past.last_mut().filter(|_| goes_on) {
            Some(step) => step.range.end = end,
            None => {
                if self.past.len() == MAX_STEPS {
                    self.past.remove(0);
                }
                self.past.push(Step {
                    range: range.start..end,
                    text: text[range.clone()].to_owned(),
                    caret,
                });
            }
        }
        self.future.clear();
        self.typed_to = is_typed.then_some(end);
    }

    /// Changes `text` back, and returns where the caret was.
    pub fn undo(&mut self, text: &mut String, caret: usize) -> Option<usize> {
        self.typed_to = None;
        go(&mut self.past, &mut self.future, text, caret)
    }

    /// The opposite of `undo`.
    pub fn redo(&mut self, text: &mut String, caret: usize) -> Option<usize> {
        self.typed_to = None;
        go(&mut self.future, &mut self.past, text, caret)
    }
}

/// Takes the last step of `from`, and leaves the way back in `to`.
fn go(from: &mut Vec<Step>, to: &mut Vec<Step>, text: &mut String, caret: usize) -> Option<usize> {
    let step = from.pop()?;
    let range = step.range.start..step.range.start + step.text.len();
    to.push(Step {
        range,
        text: text[step.range.clone()].to_owned(),
        caret,
    });
    text.replace_range(step.range, &step.text);
    Some(step.caret)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_steps_go_back_and_forth() {
        let mut history = History::default();
        let (mut text, mut caret) = (String::from("한글 text"), 0);
        let mut states = vec![(text.clone(), caret)];
        for (range, new, is_step) in [
            (0..0, "a", true),
            (1..1, "b", false),
            (2..2, " ", true),
            (3..6, "x", true),
            (0..text.len() + 1, "", true),
            (0..0, "pasted 글", true),
            (7..10, "", true),
        ] {
            history.record(&text, caret, &range, new);
            caret = range.start + new.len();
            text.replace_range(range, new);
            if !is_step {
                states.pop();
            }
            states.push((text.clone(), caret));
        }
        for _ in 0..2 {
            for (before, at) in states.iter().rev().skip(1) {
                caret = history.undo(&mut text, caret).unwrap();
                assert_eq!((&text, caret), (before, *at));
            }
            assert_eq!(history.undo(&mut text, caret), None);
            for (after, at) in states.iter().skip(1) {
                caret = history.redo(&mut text, caret).unwrap();
                assert_eq!((&text, caret), (after, *at));
            }
            assert_eq!(history.redo(&mut text, caret), None);
        }
        // Only what changed is kept.
        let kept = history.past.iter().map(|step| step.text.len());
        assert!(kept.sum::<usize>() < 30);
    }
}
