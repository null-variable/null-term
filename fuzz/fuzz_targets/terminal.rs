//! Neither program output nor client requests crash the terminal, and frames stay inside the grid.
#![no_main]

use libfuzzer_sys::{
    arbitrary::{self, Arbitrary},
    fuzz_target,
};
use mux_protocol::{GridSize, ScrollTo, TextPoint, TextRange};
use term::Terminal;

#[derive(Arbitrary, Debug)]
enum Step {
    Output(Vec<u8>),
    EndSync,
    Resize(u8, u8),
    ScrollBottom,
    Scroll(i32),
    Text {
        from: (u32, u16),
        to: (u32, u16),
        block: bool,
    },
    Pack,
}

fn size(cols: u8, rows: u8) -> GridSize {
    GridSize {
        cols: cols.into(),
        rows: rows.into(),
        cell_px: (8, 16),
    }
}

fuzz_target!(|steps: Vec<Step>| {
    let mut term = Terminal::new(size(20, 5));
    for step in steps {
        match step {
            Step::Output(bytes) => drop(term.advance(&bytes)),
            Step::EndSync => drop(term.end_sync()),
            Step::Resize(cols, rows) => term.resize(size(cols, rows)),
            Step::ScrollBottom => term.scroll(ScrollTo::Bottom),
            Step::Scroll(lines) => term.scroll(ScrollTo::Delta(lines)),
            Step::Text { from, to, block } => {
                let point = |(line, col)| TextPoint { line, col };
                let (from, to) = (point(from), point(to));
                let (start, end) = (from.min(to), from.max(to));
                term.text(TextRange { start, end, block });
            }
            Step::Pack => term.pack(),
        }
        let frame = term.frame(0);
        assert_eq!(frame.changed.len(), frame.rows as usize);
        for (_, row) in &frame.changed {
            let mut next = 0;
            for run in &row.runs {
                assert!(run.col >= next);
                next = run.col + run.cols;
            }
            assert!(next <= frame.cols);
        }
        if let Some(cursor) = frame.cursor {
            assert!(cursor.col < frame.cols && cursor.row < frame.rows);
        }
    }
});
