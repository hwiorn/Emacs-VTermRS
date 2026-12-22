//! OSC 8 links as text spans on the main screen and in the scrollback.
//!
//! Backends do not store links per cell, so a span is dropped as soon as its
//! cells may have been overwritten, erased or moved in a way that cannot be
//! followed. A missing link is harmless; a wrong URL is not.

use crate::backend::{CursorPos, VtBackend};

/// Oldest spans are forgotten beyond this number.
const MAX_SPANS: usize = 512;

/// Linked text on one row. `line` counts from the first line the terminal ever
/// showed, so it stays valid while the screen scrolls into the scrollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSpan {
    pub uri: String,
    pub line: i64,
    pub col: u16,
    pub end_col: u16,
    pub text: String,
    /// Already handed out while in the scrollback, whose text does not change.
    settled: bool,
}

struct OpenLink {
    uri: String,
    line: i64,
    col: u16,
}

#[derive(Default)]
pub struct Links {
    open: Option<OpenLink>,
    spans: Vec<LinkSpan>,
    /// The last `collect` returned spans, so their properties may need removal.
    shown: bool,
}

/// Cursor position where the next character goes. Backends report the last
/// column while a wrap is pending; the character then goes to the next row.
fn write_position(backend: &dyn VtBackend, scrolled: i64) -> (i64, u16) {
    let CursorPos { row, col } = backend.get_cursor();
    let cols = backend.get_cols();
    let wraps = col >= cols
        || (col + 1 == cols
            && !matches!(backend.get_screen_cell(row, col).char(), ' ' | '\0'));
    let line = scrolled + row as i64;
    if wraps {
        (line + 1, 0)
    } else {
        (line, col)
    }
}

/// Whether BYTES contain text, as opposed to control sequences only, and
/// whether a carriage return or backspace moves back on the first row.
fn scan_text(bytes: &[u8]) -> (bool, bool) {
    let mut first_row = true;
    let mut goes_back = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            0x1b if bytes.get(i + 1) == Some(&b'[') => {
                i += 2;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
            }
            0x1b => i += 1,
            b'\n' | 0x0b | 0x0c => first_row = false,
            b'\r' | 0x08 if first_row => {
                let line_feed_follows = matches!(bytes.get(i + 1), Some(b'\n' | b'\r'));
                goes_back |= !line_feed_follows;
            }
            b if b >= 0x20 && b != 0x7f => return (true, goes_back),
            _ => {}
        }
        i += 1;
    }
    (false, goes_back)
}

impl Links {
    /// Whether nothing on the screen can be invalidated.
    pub fn idle(&self, scrolled: i64) -> bool {
        self.open.is_none() && self.spans.iter().all(|s| s.line < scrolled)
    }

    /// Forget everything, e.g. because a resize reflows the text.
    pub fn clear(&mut self) {
        self.open = None;
        self.spans.clear();
    }

    pub fn start(&mut self, backend: &dyn VtBackend, scrolled: i64, uri: String) {
        self.finish(backend, scrolled);
        let (line, col) = write_position(backend, scrolled);
        self.open = Some(OpenLink { uri, line, col });
    }

    /// End the open link and keep the text written since it started.
    pub fn finish(&mut self, backend: &dyn VtBackend, scrolled: i64) {
        let Some(link) = self.open.take() else {
            return;
        };
        let cols = backend.get_cols();
        let (mut end_line, mut end_col) = write_position(backend, scrolled);
        if end_col == 0 && end_line > link.line {
            end_line -= 1;
            end_col = cols;
        }
        // Rows that already left the screen can no longer be read.
        for line in link.line.max(scrolled)..=end_line {
            let row = line - scrolled;
            if row >= backend.get_rows() as i64 {
                break;
            }
            let from = if line == link.line { link.col } else { 0 };
            let to = if line == end_line { end_col } else { cols };
            let text: String = backend
                .get_screen_line(row as u16)
                .iter()
                .take(to as usize)
                .skip(from as usize)
                .flat_map(|cell| &cell.chars[..(cell.char_count as usize).min(cell.chars.len())])
                .filter(|&&c| c != '\0')
                .collect();
            let text = text.trim_end();
            if !text.is_empty() {
                self.spans.push(LinkSpan {
                    uri: link.uri.clone(),
                    line,
                    col: from,
                    end_col: to,
                    text: text.to_string(),
                    settled: false,
                });
            }
        }
        let extra = self.spans.len().saturating_sub(MAX_SPANS);
        self.spans.drain(..extra);
    }

    /// The cursor moved inside an open link: only the text after that counts.
    pub fn cursor_moved(&mut self, backend: &dyn VtBackend, scrolled: i64) {
        if let Some(link) = &mut self.open {
            (link.line, link.col) = write_position(backend, scrolled);
        }
    }

    fn drop_after(&mut self, line: i64, col: u16) {
        self.spans
            .retain(|s| s.line < line || (s.line == line && s.end_col <= col));
    }

    /// Drop the spans that BYTES, about to be written, can overwrite.
    pub fn before_write(&mut self, backend: &dyn VtBackend, scrolled: i64, bytes: &[u8]) {
        let (has_text, goes_back) = scan_text(bytes);
        if has_text {
            let (line, col) = write_position(backend, scrolled);
            self.drop_after(line, if goes_back { 0 } else { col });
        }
    }

    pub fn row_tail_changed(&mut self, backend: &dyn VtBackend, scrolled: i64) {
        let cursor = backend.get_cursor();
        let line = scrolled + cursor.row as i64;
        self.spans
            .retain(|s| s.line != line || s.end_col <= cursor.col);
    }

    pub fn row_erased(&mut self, backend: &dyn VtBackend, scrolled: i64) {
        let line = scrolled + backend.get_cursor().row as i64;
        self.spans.retain(|s| s.line != line);
    }

    pub fn screen_tail_erased(&mut self, backend: &dyn VtBackend, scrolled: i64) {
        let cursor = backend.get_cursor();
        self.drop_after(scrolled + cursor.row as i64, cursor.col);
    }

    pub fn rows_moved(&mut self, backend: &dyn VtBackend, scrolled: i64) {
        self.spans.retain(|s| s.line < scrolled);
        self.cursor_moved(backend, scrolled);
    }

    /// Spans to show, newest first, each with whether it was settled before, or `None` when there is nothing to do.
    /// Scrollback spans are returned once, except the newest settled one: if
    /// its properties are gone, the caller asks again with ALL.
    /// Spans before OLDEST_LINE left the buffer and are forgotten.
    pub fn collect(&mut self, scrolled: i64, oldest_line: i64, all: bool) -> Option<Vec<(LinkSpan, bool)>> {
        self.spans.retain(|s| s.line >= oldest_line);
        if self.spans.is_empty() && !self.shown {
            return None;
        }
        let mut probed = false;
        let result: Vec<_> = self
            .spans
            .iter_mut()
            .rev()
            .filter(|s| all || !s.settled || !std::mem::replace(&mut probed, true))
            .map(|s| {
                let was_settled = s.settled;
                s.settled = s.line < scrolled;
                (s.clone(), was_settled)
            })
            .collect();
        self.shown = !result.is_empty();
        Some(result)
    }
}
