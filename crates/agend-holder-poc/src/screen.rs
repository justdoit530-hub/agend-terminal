//! Visible screen kept by alacritty_terminal. A reconnecting client reads
//! this grid. Raw PTY bytes are not stored and are not replayed.
//!
//! Adapted from suzuke/AgEnD crates/agend-holder/src/screen.rs (Apache-2.0),
//! plain-text snapshot only (no 1.1 frame / history viewport).

use alacritty_terminal::event::{Event, EventListener};
use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::{Config, Term};
use alacritty_terminal::vte::ansi::Processor;

use crate::protocol::Cursor;

pub const SCROLLBACK_ROWS: usize = 1_000;

struct Size {
    rows: u16,
    columns: u16,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }
    fn screen_lines(&self) -> usize {
        self.rows as usize
    }
    fn columns(&self) -> usize {
        self.columns as usize
    }
}

struct IgnoreEvents;

impl EventListener for IgnoreEvents {
    fn send_event(&self, _event: Event) {}
}

pub struct Screen {
    term: Term<IgnoreEvents>,
    parser: Processor,
    rows: u16,
    columns: u16,
}

impl Screen {
    pub fn new(rows: u16, columns: u16) -> Self {
        let config = Config {
            scrolling_history: SCROLLBACK_ROWS,
            ..Config::default()
        };
        Self {
            term: Term::new(config, &Size { rows, columns }, IgnoreEvents),
            parser: Processor::new(),
            rows,
            columns,
        }
    }

    pub fn size(&self) -> (u16, u16) {
        (self.rows, self.columns)
    }

    pub fn process(&mut self, bytes: &[u8]) {
        if !bytes.is_empty() {
            self.parser.advance(&mut self.term, bytes);
        }
    }

    pub fn resize(&mut self, rows: u16, columns: u16) {
        if (rows, columns) == self.size() {
            return;
        }
        self.rows = rows;
        self.columns = columns;
        self.term.resize(Size { rows, columns });
    }

    pub fn cursor(&self) -> Cursor {
        let point = self.term.grid().cursor.point;
        Cursor {
            row: u16::try_from(point.line.0).unwrap_or(0),
            col: u16::try_from(point.column.0).unwrap_or(0),
        }
    }

    /// Visible rows, trailing spaces removed, joined with `\n`.
    pub fn text(&self) -> String {
        let grid = self.term.grid();
        let mut rows = Vec::with_capacity(grid.screen_lines());
        for line in 0..grid.screen_lines() {
            let row = &grid[Line(i32::try_from(line).unwrap_or(i32::MAX))];
            let mut text = String::with_capacity(grid.columns());
            for column in 0..grid.columns() {
                let cell = &row[Column(column)];
                if cell
                    .flags
                    .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
                {
                    continue;
                }
                text.push(cell.c);
                if let Some(extra) = cell.zerowidth() {
                    text.extend(extra);
                }
            }
            rows.push(text.trim_end().to_string());
        }
        rows.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_comes_from_the_grid() {
        let mut screen = Screen::new(24, 80);
        screen.process(b"HOLDER_READY\r\n");
        assert!(screen.text().contains("HOLDER_READY"));
        assert_eq!(screen.size(), (24, 80));
    }
}
