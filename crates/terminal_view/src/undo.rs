//! Takes back changes to a text.

use std::ops::Range;

/// A text and the caret in it.
type State = (String, usize);

const MAX_STEPS: usize = 100;

// shortcut: keeps the whole text for each step. Keep only what changed if long texts need it.
#[derive(Default)]
pub struct History {
    past: Vec<State>,
    future: Vec<State>,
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
        if !goes_on {
            if self.past.len() == MAX_STEPS {
                self.past.remove(0);
            }
            self.past.push((text.to_owned(), caret));
        }
        self.future.clear();
        self.typed_to = is_typed.then_some(range.start + new.len());
    }

    /// Takes what is there now, and returns what was there before.
    pub fn undo(&mut self, text: &str, caret: usize) -> Option<State> {
        let state = self.past.pop()?;
        self.future.push((text.to_owned(), caret));
        self.typed_to = None;
        Some(state)
    }

    /// The opposite of `undo`.
    pub fn redo(&mut self, text: &str, caret: usize) -> Option<State> {
        let state = self.future.pop()?;
        self.past.push((text.to_owned(), caret));
        self.typed_to = None;
        Some(state)
    }
}
