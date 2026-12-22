//! Text picked with the mouse. Lives in the client, so dragging needs no round trip.

use mux_protocol::{TextPoint, TextRange};

/// Two positions between cells, where `col` counts the cells to the left.
pub type Span = (TextPoint, TextPoint);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    Cell,
    Block,
    Word,
    Line,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub unit: Unit,
    /// What the first click covered. Stays selected whichever way the drag goes.
    pub anchor: Span,
    /// What the pointer covers now.
    pub head: Span,
}

impl Selection {
    /// `None` when no cell is covered. `cols` is the width of the grid.
    pub fn range(&self, cols: u16) -> Option<TextRange> {
        let mut start = self.anchor.0.min(self.head.0);
        let mut end = self.anchor.1.max(self.head.1);
        let block = self.unit == Unit::Block;
        if block {
            let (a, b) = (self.anchor.0.col, self.head.0.col);
            (start.col, end.col) = (a.min(b), a.max(b));
            if start.col == end.col {
                return None;
            }
        }
        if start >= end {
            return None;
        }
        if start.col >= cols {
            start = TextPoint {
                line: start.line + 1,
                col: 0,
            };
        }
        end = match end.col.checked_sub(1) {
            Some(col) => TextPoint { col, ..end },
            None => TextPoint {
                line: end.line - 1,
                col: cols.saturating_sub(1),
            },
        };
        (start <= end).then_some(TextRange { start, end, block })
    }
}

/// First and last selected column on a line.
pub fn columns(range: &TextRange, line: u32, cols: u16) -> Option<(u16, u16)> {
    if !(range.start.line..=range.end.line).contains(&line) {
        return None;
    }
    let first = if range.block || line == range.start.line {
        range.start.col
    } else {
        0
    };
    let last = if range.block || line == range.end.line {
        range.end.col
    } else {
        cols.saturating_sub(1)
    };
    Some((first, last))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(line: u32, col: u16) -> TextPoint {
        TextPoint { line, col }
    }

    fn drag(unit: Unit, anchor: TextPoint, head: TextPoint) -> Option<(TextPoint, TextPoint)> {
        let selection = Selection {
            unit,
            anchor: (anchor, anchor),
            head: (head, head),
        };
        selection.range(10).map(|range| (range.start, range.end))
    }

    #[test]
    fn drags_cover_the_same_cells_in_both_directions() {
        let covered = Some((at(1, 3), at(2, 4)));
        assert_eq!(drag(Unit::Cell, at(1, 3), at(2, 5)), covered);
        assert_eq!(drag(Unit::Cell, at(2, 5), at(1, 3)), covered);
        assert_eq!(drag(Unit::Cell, at(1, 3), at(1, 3)), None);
    }

    #[test]
    fn line_edges_do_not_add_cells() {
        let covered = Some((at(1, 0), at(1, 9)));
        assert_eq!(drag(Unit::Cell, at(0, 10), at(2, 0)), covered);
        assert_eq!(drag(Unit::Cell, at(0, 10), at(1, 0)), None);
    }

    #[test]
    fn blocks_take_the_same_columns_from_every_line() {
        assert_eq!(
            drag(Unit::Block, at(1, 6), at(3, 2)),
            Some((at(1, 2), at(3, 5)))
        );
        assert_eq!(drag(Unit::Block, at(1, 2), at(3, 2)), None);
    }

    #[test]
    fn the_first_word_stays_selected_when_dragging_back() {
        let selection = Selection {
            unit: Unit::Word,
            anchor: (at(0, 4), at(0, 7)),
            head: (at(0, 0), at(0, 3)),
        };
        let range = selection.range(10).unwrap();
        assert_eq!((range.start, range.end), (at(0, 0), at(0, 6)));
    }

    #[test]
    fn columns_run_to_the_edge_between_the_ends() {
        let mut range = TextRange {
            start: at(1, 3),
            end: at(3, 4),
            block: false,
        };
        let all = |range: &TextRange| [0, 1, 2, 3, 4].map(|line| columns(range, line, 10));
        assert_eq!(
            all(&range),
            [None, Some((3, 9)), Some((0, 9)), Some((0, 4)), None]
        );
        range.block = true;
        assert_eq!(all(&range)[2], Some((3, 4)));
    }
}
