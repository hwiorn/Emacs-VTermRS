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
    /// The last cell of the starting row was empty, so if it is filled at the
    /// end, the link did it.
    last_cell_was_empty: bool,
    /// The start may be the last cell of the row before `line` instead.
    uncertain: bool,
}

#[derive(Default)]
pub struct Links {
    open: Option<OpenLink>,
    spans: Vec<LinkSpan>,
    /// The last `collect` returned spans, so their properties may need removal.
    shown: bool,
}

/// Whether the last cell of ROW holds a character or the second half of one.
fn last_cell_filled(backend: &dyn VtBackend, row: u16) -> bool {
    let last = backend.get_cols().saturating_sub(1);
    !matches!(backend.get_screen_cell(row, last).char(), ' ' | '\0')
        || (last > 0 && backend.get_screen_cell(row, last - 1).width > 1)
}

/// Whether the next character may go to the row after the cursor row. Backends
/// report the last column both before it is written and while a wrap is
/// pending, so this can be a false alarm when the cell was filled earlier.
fn may_wrap(backend: &dyn VtBackend) -> bool {
    let CursorPos { row, col } = backend.get_cursor();
    let cols = backend.get_cols();
    col >= cols
        || (col + 1 == cols && last_cell_filled(backend, row))
        // wezterm stays on the first half of a wide character at the end.
        || (col + 2 == cols && backend.get_screen_cell(row, col).width > 1)
}

/// Where a write puts its text, as far as links are concerned.
#[derive(Debug, PartialEq, Eq)]
enum Text {
    None,
    /// On the cursor row, from the cursor or, after moving back, anywhere.
    CursorRow { goes_back: bool },
    /// Only on later rows.
    LaterRows,
}

fn scan_text(bytes: &[u8]) -> Text {
    let mut first_row = true;
    let mut text_seen = false;
    let mut goes_back = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            0x1b => {
                i += 1;
                if bytes.get(i) == Some(&b'[') {
                    i += 1;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                } else {
                    while i < bytes.len() && (0x20..=0x2f).contains(&bytes[i]) {
                        i += 1;
                    }
                }
            }
            b'\n' | 0x0b | 0x0c => {
                if text_seen {
                    break;
                }
                first_row = false;
            }
            b'\r' | 0x08 if first_row => goes_back = true,
            b if b >= 0x20 && b != 0x7f => {
                if !first_row {
                    return Text::LaterRows;
                }
                text_seen = true;
            }
            _ => {}
        }
        i += 1;
    }
    if text_seen {
        // `text CR LF` does not come back to the row.
        let row = &bytes[..i.min(bytes.len())];
        let end = row
            .iter()
            .rposition(|&b| b != b'\r')
            .map_or(0, |last| last + 1);
        let goes_back = goes_back && row[..end].iter().any(|b| matches!(b, b'\r' | 0x08));
        Text::CursorRow { goes_back }
    } else {
        Text::None
    }
}

impl OpenLink {
    fn at_cursor(backend: &dyn VtBackend, scrolled: i64, uri: String) -> Self {
        let CursorPos { row, col } = backend.get_cursor();
        let line = scrolled + row as i64;
        if may_wrap(backend) {
            Self {
                uri,
                line: line + 1,
                col: 0,
                last_cell_was_empty: false,
                uncertain: true,
            }
        } else {
            Self {
                uri,
                line,
                col,
                last_cell_was_empty: !last_cell_filled(backend, row),
                uncertain: false,
            }
        }
    }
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
        self.open = Some(OpenLink::at_cursor(backend, scrolled, uri));
    }

    /// Forget the open link without keeping its text.
    pub fn cancel(&mut self) {
        self.open = None;
    }

    /// End the text of the open link before a control character moves the
    /// cursor. Returns the URI to go on with afterwards.
    pub fn suspend(&mut self, backend: &dyn VtBackend, scrolled: i64) -> Option<String> {
        let uri = self.open.as_ref()?.uri.clone();
        self.finish(backend, scrolled);
        Some(uri)
    }

    pub fn has_open_link(&self) -> bool {
        self.open.is_some()
    }

    /// End the open link and keep the text written since it started.
    pub fn finish(&mut self, backend: &dyn VtBackend, scrolled: i64) {
        let Some(link) = self.open.take() else {
            return;
        };
        let cols = backend.get_cols();
        let cursor = backend.get_cursor();
        let end_line = scrolled + cursor.row as i64;
        if link.uncertain && end_line < link.line {
            return;
        }
        // Include the last cell only when this link certainly filled it.
        let filled_last_cell =
            end_line == link.line && link.last_cell_was_empty && may_wrap(backend);
        let end_col = if filled_last_cell { cols } else { cursor.col };
        // Rows that already left the screen can no longer be read.
        for line in link.line.max(scrolled)..=end_line {
            let row = line - scrolled;
            if row >= backend.get_rows() as i64 {
                break;
            }
            let from = if line == link.line { link.col } else { 0 };
            let to = if line == end_line {
                end_col
            } else if row + 1 < backend.get_rows() as i64
                && backend.get_screen_cell(row as u16 + 1, 0).width > 1
            {
                // A wide character that does not fit goes to the next row and
                // can leave old text in the last cell.
                cols - 1
            } else {
                cols
            };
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
        if let Some(link) = self.open.take() {
            self.open = Some(OpenLink::at_cursor(backend, scrolled, link.uri));
        }
    }

    fn drop_after(&mut self, line: i64, col: u16) {
        self.spans
            .retain(|s| s.line < line || (s.line == line && s.end_col <= col));
    }

    /// Drop the spans that BYTES, about to be written, can overwrite.
    pub fn before_write(&mut self, backend: &dyn VtBackend, scrolled: i64, bytes: &[u8]) {
        let cursor = backend.get_cursor();
        let line = scrolled + cursor.row as i64;
        match scan_text(bytes) {
            Text::None => {}
            Text::CursorRow { goes_back: true } => self.drop_after(line, 0),
            // With a pending wrap this also drops a link in the last cell,
            // because the text might go there after all.
            Text::CursorRow { goes_back: false } => {
                self.drop_after(line, cursor.col.min(backend.get_cols().saturating_sub(1)))
            }
            Text::LaterRows => self.drop_after(line, u16::MAX),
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
