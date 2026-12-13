#![allow(dead_code)]

use crate::backend::{
    Cell, CellAttrs, Color, CursorPos, DamageRegion, Modifiers, TermKey, VtBackend,
};
use crate::event::EventSender;
use crate::scrollback::{RingScrollback, ScrollbackLine};
use anyhow::Result;

pub struct TerminalState {
    backend: Box<dyn VtBackend>,
    scrollback: RingScrollback,
    rows: u16,
    cols: u16,
    alt_screen: bool,
    event_sender: Option<EventSender>,
}

impl TerminalState {
    pub fn new(backend: Box<dyn VtBackend>, scrollback_capacity: usize) -> Self {
        let rows = backend.get_rows();
        let cols = backend.get_cols();

        Self {
            backend,
            scrollback: RingScrollback::new(scrollback_capacity),
            rows,
            cols,
            alt_screen: false,
            event_sender: None,
        }
    }

    pub fn set_event_sender(&mut self, sender: EventSender) {
        self.event_sender = Some(sender);
    }

    pub fn process_input(&mut self, data: &[u8]) -> Result<DamageRegion> {
        self.backend.process_input(data)?;

        let damage = self.backend.get_damage();
        self.backend.clear_damage();

        Ok(damage)
    }

    pub fn push_scrollback_line(&mut self, line: ScrollbackLine) {
        self.scrollback.push(line);
    }

    pub fn get_cell(&self, row: i32, col: u16) -> Cell {
        if row < 0 {
            let sb_index = (-1i64 - row as i64) as usize;
            self.scrollback
                .get_line(sb_index)
                .and_then(|line| line.cells.get(col as usize).cloned())
                .unwrap_or_else(Self::empty_cell)
        } else if row >= self.rows as i32 {
            Self::empty_cell()
        } else {
            self.backend.get_screen_cell(row as u16, col)
        }
    }

    pub fn get_line(&self, row: i32) -> Vec<Cell> {
        if row < 0 {
            let sb_index = (-1i64 - row as i64) as usize;
            self.scrollback
                .get_line(sb_index)
                .map(|line| line.cells)
                .unwrap_or_else(|| vec![Self::empty_cell(); self.cols as usize])
        } else if row >= self.rows as i32 {
            vec![Self::empty_cell(); self.cols as usize]
        } else {
            (0..self.cols)
                .map(|col| self.backend.get_screen_cell(row as u16, col))
                .collect()
        }
    }

    pub fn get_rows_batch(&self, start_row: i32, end_row: i32) -> Vec<Vec<Cell>> {
        (start_row..end_row).map(|row| self.get_line(row)).collect()
    }

    pub fn get_screen_rows_batch(&self, start_row: u16, end_row: u16) -> Vec<Vec<Cell>> {
        self.backend.get_screen_rows_batch(start_row, end_row)
    }

    pub fn get_scrollback_lines_batch(
        &self,
        start_index: usize,
        end_index: usize,
    ) -> Vec<Vec<Cell>> {
        (start_index..end_index)
            .filter_map(|i| self.scrollback.get_line(i).map(|line| line.cells))
            .collect()
    }

    pub fn scrollback_len(&self) -> usize {
        self.scrollback.len()
    }

    pub fn total_lines(&self) -> usize {
        self.scrollback.len() + self.rows as usize
    }

    pub fn screen_start_line(&self) -> i64 {
        self.scrollback.len() as i64
    }

    pub fn get_rows(&self) -> u16 {
        self.rows
    }

    pub fn get_cols(&self) -> u16 {
        self.cols
    }

    pub fn get_cursor(&self) -> CursorPos {
        self.backend.get_cursor()
    }

    pub fn get_title(&self) -> Option<String> {
        self.backend.get_title()
    }

    pub fn get_directory(&self) -> Option<String> {
        self.backend.get_directory()
    }

    pub fn is_alt_screen(&self) -> bool {
        self.alt_screen
    }

    pub fn set_alt_screen(&mut self, alt: bool) {
        self.alt_screen = alt;
    }

    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
        self.backend.resize(rows, cols)?;
        self.rows = self.backend.get_rows();
        self.cols = self.backend.get_cols();
        Ok(())
    }

    pub fn keyboard_unichar(&mut self, c: char, modifiers: Modifiers) {
        self.backend.keyboard_unichar(c, modifiers);
    }

    pub fn keyboard_key(&mut self, key: TermKey, modifiers: Modifiers) {
        self.backend.keyboard_key(key, modifiers);
    }

    pub fn keyboard_start_paste(&mut self) {
        self.backend.keyboard_start_paste();
    }

    pub fn keyboard_end_paste(&mut self) {
        self.backend.keyboard_end_paste();
    }

    pub fn output_read(&mut self, buf: &mut [u8]) -> usize {
        self.backend.output_read(buf)
    }

    pub fn is_eol(&self, row: i32, col: u16) -> bool {
        if row < 0 {
            let sb_index = (-1i64 - row as i64) as usize;
            if let Some(line) = self.scrollback.get_line(sb_index) {
                for c in col as usize..line.cells.len() {
                    let ch = line.cells[c].char();
                    if ch != ' ' && ch != '\0' {
                        return false;
                    }
                }
            }
            true
        } else if row >= self.rows as i32 {
            true
        } else {
            self.backend.is_screen_eol(row as u16, col)
        }
    }

    pub fn clear_scrollback(&mut self) {
        self.scrollback.clear();
    }

    pub fn pop_scrollback(&mut self) -> Option<ScrollbackLine> {
        self.scrollback.pop()
    }

    pub fn backend(&self) -> &dyn VtBackend {
        self.backend.as_ref()
    }

    pub fn backend_mut(&mut self) -> &mut dyn VtBackend {
        self.backend.as_mut()
    }

    fn empty_cell() -> Cell {
        Cell::new(' ')
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockBackend {
        rows: u16,
        cols: u16,
        screen: Vec<Vec<Cell>>,
        cursor: CursorPos,
    }

    impl MockBackend {
        fn new(rows: u16, cols: u16) -> Self {
            let screen = (0..rows)
                .map(|r| {
                    (0..cols)
                        .map(|c| {
                            let mut cell = Cell::new(' ');
                            if r == 0 && c < 10 {
                                cell.chars[0] = ('A' as u8 + c as u8) as char;
                            }
                            cell
                        })
                        .collect()
                })
                .collect();

            Self {
                rows,
                cols,
                screen,
                cursor: CursorPos { row: 0, col: 0 },
            }
        }

        fn set_line(&mut self, row: u16, text: &str) {
            for (col, ch) in text.chars().enumerate() {
                if col < self.cols as usize && (row as usize) < self.screen.len() {
                    self.screen[row as usize][col].chars[0] = ch;
                }
            }
        }
    }

    impl VtBackend for MockBackend {
        fn new(rows: u16, cols: u16) -> Result<Self> {
            Ok(Self::new(rows, cols))
        }

        fn process_input(&mut self, _data: &[u8]) -> Result<()> {
            Ok(())
        }

        fn get_screen_cell(&self, row: u16, col: u16) -> Cell {
            if (row as usize) < self.screen.len() && (col as usize) < self.cols as usize {
                self.screen[row as usize][col as usize].clone()
            } else {
                Cell::new(' ')
            }
        }

        fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
            self.rows = rows;
            self.cols = cols;
            Ok(())
        }

        fn get_cursor(&self) -> CursorPos {
            self.cursor
        }

        fn is_screen_eol(&self, _row: u16, _col: u16) -> bool {
            true
        }

        fn get_title(&self) -> Option<String> {
            None
        }

        fn get_directory(&self) -> Option<String> {
            None
        }

        fn get_damage(&self) -> DamageRegion {
            DamageRegion::default()
        }

        fn clear_damage(&mut self) {}

        fn keyboard_unichar(&mut self, _c: char, _modifiers: Modifiers) {}
        fn keyboard_key(&mut self, _key: TermKey, _modifiers: Modifiers) {}
        fn keyboard_start_paste(&mut self) {}
        fn keyboard_end_paste(&mut self) {}

        fn output_read(&mut self, _buf: &mut [u8]) -> usize {
            0
        }

        fn get_rows(&self) -> u16 {
            self.rows
        }

        fn get_cols(&self) -> u16 {
            self.cols
        }
    }

    #[test]
    fn test_terminal_state_basic() {
        let backend = Box::new(MockBackend::new(24, 80));
        let state = TerminalState::new(backend, 1000);

        assert_eq!(state.get_rows(), 24);
        assert_eq!(state.get_cols(), 80);
        assert_eq!(state.scrollback_len(), 0);
        assert_eq!(state.total_lines(), 24);
    }

    #[test]
    fn test_terminal_state_screen_access() {
        let backend = Box::new(MockBackend::new(24, 80));
        let state = TerminalState::new(backend, 1000);

        let cell = state.get_cell(0, 0);
        assert_eq!(cell.char(), 'A');

        let cell = state.get_cell(0, 1);
        assert_eq!(cell.char(), 'B');
    }

    #[test]
    fn test_terminal_state_scrollback_push() {
        let backend = Box::new(MockBackend::new(24, 80));
        let mut state = TerminalState::new(backend, 1000);

        let line = ScrollbackLine {
            cells: vec![Cell::new('X'); 80],
            wrapped: false,
        };

        state.push_scrollback_line(line);

        assert_eq!(state.scrollback_len(), 1);
        assert_eq!(state.total_lines(), 25);

        let cell = state.get_cell(-1, 0);
        assert_eq!(cell.char(), 'X');
    }

    #[test]
    fn test_terminal_state_scrollback_ordering() {
        let backend = Box::new(MockBackend::new(24, 80));
        let mut state = TerminalState::new(backend, 1000);

        for i in 0..5 {
            let line = ScrollbackLine {
                cells: vec![Cell::new(('0' as u8 + i) as char); 80],
                wrapped: false,
            };
            state.push_scrollback_line(line);
        }

        assert_eq!(state.scrollback_len(), 5);

        // row=-1 is most recent (pushed last = '4')
        assert_eq!(state.get_cell(-1, 0).char(), '4');
        // row=-2 is second most recent ('3')
        assert_eq!(state.get_cell(-2, 0).char(), '3');
        // row=-5 is oldest ('0')
        assert_eq!(state.get_cell(-5, 0).char(), '0');
    }

    #[test]
    fn test_terminal_state_scroll_up_simulation() {
        let backend = Box::new(MockBackend::new(5, 80));
        let mut state = TerminalState::new(backend, 100);

        for i in 0..10 {
            let line = ScrollbackLine {
                cells: vec![Cell::new(('A' as u8 + i) as char); 80],
                wrapped: false,
            };
            state.push_scrollback_line(line);
        }

        assert_eq!(state.scrollback_len(), 10);
        assert_eq!(state.total_lines(), 15);

        // Simulate scroll up: read from oldest scrollback to screen
        // Scrollback: row -10 (oldest 'A') to row -1 (newest 'J')
        // Screen: row 0 to row 4

        // Oldest scrollback line
        assert_eq!(state.get_cell(-10, 0).char(), 'A');
        // Newest scrollback line
        assert_eq!(state.get_cell(-1, 0).char(), 'J');

        // Read all lines in order (oldest to newest)
        let mut content = String::new();
        for row in -10..0 {
            content.push(state.get_cell(row, 0).char());
        }
        assert_eq!(content, "ABCDEFGHIJ");
    }

    #[test]
    fn test_terminal_state_scrollback_pop() {
        let backend = Box::new(MockBackend::new(5, 80));
        let mut state = TerminalState::new(backend, 100);

        for i in 0..3 {
            let line = ScrollbackLine {
                cells: vec![Cell::new(('X' as u8 + i) as char); 80],
                wrapped: false,
            };
            state.push_scrollback_line(line);
        }

        assert_eq!(state.scrollback_len(), 3);

        // Pop returns most recent first
        let popped = state.pop_scrollback().unwrap();
        assert_eq!(popped.cells[0].char(), 'Z');
        assert_eq!(state.scrollback_len(), 2);

        let popped = state.pop_scrollback().unwrap();
        assert_eq!(popped.cells[0].char(), 'Y');
        assert_eq!(state.scrollback_len(), 1);
    }

    #[test]
    fn test_terminal_state_scrollback_clear() {
        let backend = Box::new(MockBackend::new(5, 80));
        let mut state = TerminalState::new(backend, 100);

        for _ in 0..5 {
            state.push_scrollback_line(ScrollbackLine {
                cells: vec![Cell::new('X'); 80],
                wrapped: false,
            });
        }

        assert_eq!(state.scrollback_len(), 5);

        state.clear_scrollback();
        assert_eq!(state.scrollback_len(), 0);

        // After clear, negative rows return empty cells
        let cell = state.get_cell(-1, 0);
        assert_eq!(cell.char(), ' ');
    }

    #[test]
    fn test_terminal_state_get_line() {
        let backend = Box::new(MockBackend::new(5, 10));
        let mut state = TerminalState::new(backend, 100);

        let line = ScrollbackLine {
            cells: "SCROLLBACK".chars().map(Cell::new).collect(),
            wrapped: false,
        };
        state.push_scrollback_line(line);

        // Get scrollback line
        let sb_line = state.get_line(-1);
        let text: String = sb_line.iter().map(|c| c.char()).collect();
        assert_eq!(text, "SCROLLBACK");

        // Get screen line (from MockBackend, first row has 'ABCDEFGHIJ')
        let screen_line = state.get_line(0);
        let text: String = screen_line.iter().take(10).map(|c| c.char()).collect();
        assert_eq!(text, "ABCDEFGHIJ");
    }

    #[test]
    fn test_terminal_state_get_rows_batch() {
        let backend = Box::new(MockBackend::new(5, 10));
        let mut state = TerminalState::new(backend, 100);

        for i in 0..3 {
            let line = ScrollbackLine {
                cells: vec![Cell::new(('1' as u8 + i) as char); 10],
                wrapped: false,
            };
            state.push_scrollback_line(line);
        }

        // Get batch spanning scrollback and screen
        let batch = state.get_rows_batch(-3, 2);
        assert_eq!(batch.len(), 5);

        // Scrollback rows
        assert_eq!(batch[0][0].char(), '1'); // row -3 (oldest)
        assert_eq!(batch[1][0].char(), '2'); // row -2
        assert_eq!(batch[2][0].char(), '3'); // row -1 (newest)

        // Screen rows
        assert_eq!(batch[3][0].char(), 'A'); // row 0
        assert_eq!(batch[4][0].char(), ' '); // row 1
    }

    #[test]
    fn test_terminal_state_scrollback_index_stability() {
        let backend = Box::new(MockBackend::new(5, 10));
        let mut state = TerminalState::new(backend, 100);

        // Push initial lines
        for i in 0..5 {
            let line = ScrollbackLine {
                cells: vec![Cell::new(('A' as u8 + i) as char); 10],
                wrapped: false,
            };
            state.push_scrollback_line(line);
        }

        // Record oldest line content
        let oldest_before = state.get_cell(-(state.scrollback_len() as i32), 0).char();
        assert_eq!(oldest_before, 'A');

        // Push more lines
        for i in 0..3 {
            let line = ScrollbackLine {
                cells: vec![Cell::new(('X' as u8 + i) as char); 10],
                wrapped: false,
            };
            state.push_scrollback_line(line);
        }

        // Oldest line should still be 'A' at the same relative position
        let oldest_after = state.get_cell(-(state.scrollback_len() as i32), 0).char();
        assert_eq!(oldest_after, 'A');

        // New lines should be at the end (most recent)
        assert_eq!(state.get_cell(-1, 0).char(), 'Z');
        assert_eq!(state.get_cell(-2, 0).char(), 'Y');
        assert_eq!(state.get_cell(-3, 0).char(), 'X');
    }
}
