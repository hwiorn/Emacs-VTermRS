//! OSC 8 links as text spans on the main screen and in the scrollback. Those on the
//! alternate screen are in the cells of the backends, see `screen_links`.
//!
//! Backends do not report the links of rows that scroll away, so a span is dropped as soon as its
//! cells may have been overwritten, erased or moved in a way that cannot be
//! followed. A missing link is harmless; a wrong URL is not.

use crate::backend::{CursorPos, VtBackend};
use unicode_normalization::char::canonical_combining_class;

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

/// The first character of a write at the end of a row.
pub struct FirstChar {
    /// The bytes up to its end.
    pub len: usize,
    line: i64,
    col: u16,
}

#[derive(Default)]
pub struct Links {
    open: Option<OpenLink>,
    spans: Vec<LinkSpan>,
    /// The last `collect` returned spans, so their properties may need removal.
    shown: bool,
    /// Text may push older text into the last cell.
    insert_mode: bool,
    /// Text on the alternate screen was linked since it is shown.
    on_alt_screen: bool,
    /// The backend links what is written there now.
    open_on_alt_screen: bool,
}

/// The links of the screen of BACKEND, with rows as lines.
pub fn screen_links(backend: &dyn VtBackend) -> Vec<LinkSpan> {
    let mut spans: Vec<LinkSpan> = Vec::new();
    for row in 0..backend.get_rows() {
        let links = backend.row_links(row);
        if links.iter().all(Option::is_none) {
            continue;
        }
        let mut open = false;
        for ((col, uri), cell) in (0..).zip(links).zip(backend.get_screen_line(row)) {
            if cell.width == 0 && col > 0 {
                // The second half of a wide character.
                if let Some(span) = spans.last_mut().filter(|_| open) {
                    span.end_col = col + 1;
                }
                continue;
            }
            let Some(uri) = uri else {
                open = false;
                continue;
            };
            if !open || spans.last().is_none_or(|span| span.uri != uri) {
                spans.push(LinkSpan {
                    uri,
                    line: row.into(),
                    col,
                    end_col: col,
                    text: String::new(),
                    settled: false,
                });
                open = true;
            }
            if let Some(span) = spans.last_mut() {
                span.end_col = col + 1;
                let chars = &cell.chars[..(cell.char_count as usize).min(cell.chars.len())];
                match chars.iter().all(|&c| c == '\0') {
                    true => span.text.push(' '),
                    false => span.text.extend(chars.iter().filter(|&&c| c != '\0')),
                }
            }
        }
    }
    spans.retain_mut(|span| {
        span.text.truncate(span.text.trim_end().len());
        !span.text.is_empty()
    });
    spans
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

/// The end of the first character of BYTES, with the marks that combine with
/// it, or `None` when BYTES holds only escape sequences and control characters.
fn first_char_end(bytes: &[u8]) -> Option<usize> {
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
                i += 1;
            }
            b if b >= 0x20 && b != 0x7f => {
                let run = bytes[i..].iter().take(MAX_CHAR_BYTES).position(|&b| b < 0x20);
                let end = run.map_or(bytes.len().min(i + MAX_CHAR_BYTES), |len| i + len);
                let text = String::from_utf8_lossy(&bytes[i..end]);
                let len: usize = text
                    .chars()
                    .enumerate()
                    .take_while(|&(n, c)| n == 0 || combines(c))
                    .map(|(_, c)| c.len_utf8())
                    .sum();
                return Some((i + len).min(end));
            }
            _ => i += 1,
        }
    }
    None
}

/// Longest character with combining marks that is kept in one piece.
const MAX_CHAR_BYTES: usize = 32;

/// Whether C joins the character before it, including conjoining Hangul.
pub fn combines(c: char) -> bool {
    canonical_combining_class(c) != 0 || matches!(c, '\u{1160}'..='\u{11ff}')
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
        self.open.is_none() && !self.open_on_alt_screen && self.spans.iter().all(|s| s.line < scrolled)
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

    pub fn set_insert_mode(&mut self, insert_mode: bool) {
        self.insert_mode = insert_mode;
    }

    /// Note whether the backend links what is written on the alternate screen now.
    pub fn set_on_alt_screen(&mut self, open: bool) {
        self.on_alt_screen |= open;
        self.open_on_alt_screen = open;
    }

    pub fn open_on_alt_screen(&self) -> bool {
        self.open_on_alt_screen
    }

    pub fn left_alt_screen(&mut self) {
        self.on_alt_screen = false;
    }

    /// The links on the alternate screen, which BACKEND shows.
    pub fn on_alt_screen(&self, backend: &dyn VtBackend) -> Vec<LinkSpan> {
        match self.on_alt_screen {
            true => screen_links(backend),
            false => Vec::new(),
        }
    }

    /// The same after a redraw, or `None` when there is nothing to do.
    pub fn collect_on_alt_screen(&mut self, backend: &dyn VtBackend) -> Option<Vec<LinkSpan>> {
        let spans = self.on_alt_screen(backend);
        let had_some = std::mem::replace(&mut self.shown, !spans.is_empty());
        (had_some || self.shown).then_some(spans)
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
        let last_cell_was_empty = link.last_cell_was_empty && !self.insert_mode;
        let cols = backend.get_cols();
        let cursor = backend.get_cursor();
        let end_line = scrolled + cursor.row as i64;
        if link.uncertain && end_line < link.line {
            return;
        }
        // Include the last cell only when this link certainly filled it.
        let filled_last_cell =
            end_line == link.line && last_cell_was_empty && may_wrap(backend);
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
                let filled = line == link.line
                    && last_cell_was_empty
                    && last_cell_filled(backend, row as u16);
                cols - u16::from(!filled)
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

    /// Drop the spans that BYTES, about to be written, can overwrite. BYTES must
    /// not contain characters that move the cursor.
    ///
    /// If it is unclear whether the text overwrites the last column or wraps,
    /// only the returned part may be written, followed by `after_first_char`.
    pub fn before_write(
        &mut self,
        backend: &dyn VtBackend,
        scrolled: i64,
        bytes: &[u8],
    ) -> Option<FirstChar> {
        let len = first_char_end(bytes)?;
        let cursor = backend.get_cursor();
        let line = scrolled + cursor.row as i64;
        let unclear = may_wrap(backend)
            && self.spans.iter().any(|s| s.line == line && s.end_col > cursor.col);
        if !unclear {
            self.drop_after(line, cursor.col);
            return None;
        }
        self.spans.retain(|s| s.line <= line);
        Some(FirstChar {
            len,
            line,
            col: cursor.col,
        })
    }

    /// Drop the spans that FIRST overwrote because it did not wrap.
    pub fn after_first_char(&mut self, backend: &dyn VtBackend, scrolled: i64, first: FirstChar) {
        if scrolled + backend.get_cursor().row as i64 == first.line {
            self.drop_after(first.line, first.col);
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

    /// The spans that start in LINES, oldest first.
    pub fn between(&self, lines: std::ops::Range<i64>) -> impl Iterator<Item = &LinkSpan> {
        self.spans.iter().filter(move |span| lines.contains(&span.line))
    }

    pub fn forget_before(&mut self, oldest_line: i64) {
        self.spans.retain(|span| span.line >= oldest_line);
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
