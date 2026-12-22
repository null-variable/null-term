//! Neither program output nor client requests crash the terminal, and frames stay inside the grid.
#![no_main]

use libfuzzer_sys::{
    arbitrary::{self, Arbitrary},
    fuzz_target,
};
use mux_protocol::{GridSize, ScrollTo, SearchDir, TextPoint, TextRange};
use term::{Terminal, search};

#[derive(Arbitrary, Debug)]
enum Step {
    Output(Vec<u8>),
    EndSync,
    Resize(u8, u8),
    ScrollBottom,
    Scroll(i32),
    ScrollToLine(u32),
    ScrollToPrompt(bool),
    CommandOutput,
    Command,
    Search(String),
    Link(u32, u16),
    Text {
        from: (u32, u16),
        to: (u32, u16),
        block: bool,
    },
    Pack,
    SetScrollback(u8),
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
            Step::Link(line, col) => {
                let at = TextPoint { line, col };
                if let Some(link) = term.link(at) {
                    assert!((link.range.start..=link.range.end).contains(&at));
                }
            }
            Step::ScrollToLine(line) => term.scroll(ScrollTo::Line(line)),
            Step::ScrollToPrompt(back) => term.scroll(ScrollTo::Prompt(if back {
                SearchDir::Backward
            } else {
                SearchDir::Forward
            })),
            Step::CommandOutput => drop(term.command_output()),
            Step::Command => drop(term.command()),
            Step::Search(pattern) => {
                if let Ok(regex) = search::pattern(&pattern, false, false) {
                    let text = term.search_text();
                    let forward = text.find(&regex, None, SearchDir::Forward);
                    let mut backward = text.find(&regex, None, SearchDir::Backward);
                    backward.reverse();
                    if forward.len() < search::MAX_MATCHES {
                        assert_eq!(forward, backward);
                    }
                    for found in forward {
                        assert!(found.start <= found.end);
                        assert!(found.end.col < term.size().cols);
                    }
                }
            }
            Step::Pack => term.pack(),
            Step::SetScrollback(lines) => term.set_scrollback(lines.into()),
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
