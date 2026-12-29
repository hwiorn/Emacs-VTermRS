//! OSC 8 links as text spans on the main screen and in the scrollback. Those on the
//! alternate screen are in the cells of the backends, see `screen_links`.
//!
//! Backends do not report the links of rows that scroll away, so a span is dropped as soon as its
//! cells may have been overwritten, erased or moved in a way that cannot be
//! followed. A missing link is harmless; a wrong URL is not.

use crate::backend::{CursorPos, VtBackend, MAX_LINK};
use crate::images::{Layout, TextMove};
use std::collections::HashMap;
use std::sync::Arc;
use unicode_normalization::char::canonical_combining_class;
use unicode_width::UnicodeWidthChar;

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

impl LinkSpan {
    /// Return a copy with trailing ASCII spaces trimmed to match rendered Emacs
    /// buffer rows, or `None` if only spaces remain.
    pub fn trimmed_for_display(&self) -> Option<Self> {
        let trimmed = self.text.trim_end_matches(' ');
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.len() == self.text.len() {
            return Some(self.clone());
        }
        let dropped = (self.text.len() - trimmed.len()) as u16;
        Some(Self {
            uri: self.uri.clone(),
            line: self.line,
            col: self.col,
            end_col: self.end_col.saturating_sub(dropped),
            text: trimmed.to_string(),
            settled: self.settled,
        })
    }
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
    /// The spans were moved by a resize, so they must be shown again.
    reflowed: bool,
    /// The link that the backend gives to what is written there now, or 0.
    alt_link: u16,
    uris: UriTable,
}

/// The URIs of the links that the cells of a backend have by number.
#[derive(Default)]
struct UriTable {
    /// The URI of each link, from number 1 on.
    uris: Vec<Arc<str>>,
    numbers: HashMap<Arc<str>, u16>,
    free: Vec<u16>,
    /// How many new links get no number before `free_unused` is tried again.
    skipped: usize,
}

impl UriTable {
    /// Browsers take no longer ones either.
    const MAX_URI_BYTES: usize = 2048;
    /// `free_unused` looks at the whole screen, so only once for so many links.
    const LINKS_PER_SCAN: usize = 256;

    fn uri(&self, link: u16) -> Option<&Arc<str>> {
        self.uris.get(usize::from(link).checked_sub(1)?)
    }

    /// The number for links to URI on the screen of BACKEND, or 0 if it cannot have
    /// one.
    fn number(&mut self, uri: &str, backend: &dyn VtBackend) -> u16 {
        if uri.len() > Self::MAX_URI_BYTES {
            return 0;
        }
        if let Some(&number) = self.numbers.get(uri) {
            return number;
        }
        if self.free.is_empty() && self.uris.len() >= usize::from(MAX_LINK) {
            if self.skipped > 0 {
                self.skipped -= 1;
                return 0;
            }
            self.free_unused(backend);
            self.skipped = Self::LINKS_PER_SCAN.saturating_sub(self.free.len());
        }
        let uri: Arc<str> = uri.into();
        let number = if let Some(number) = self.free.pop() {
            self.uris[usize::from(number) - 1] = uri.clone();
            number
        } else if self.uris.len() < usize::from(MAX_LINK) {
            self.uris.push(uri.clone());
            self.uris.len() as u16
        } else {
            return 0;
        };
        self.numbers.insert(uri, number);
        number
    }

    /// Forget the links that no cell of BACKEND has any more.
    fn free_unused(&mut self, backend: &dyn VtBackend) {
        let mut used = vec![false; self.uris.len() + 1];
        for link in backend.held_links() {
            if let Some(used) = used.get_mut(usize::from(link)) {
                *used = true;
            }
        }
        let free = &mut self.free;
        self.numbers.retain(|_, &mut number| {
            let used = used[usize::from(number)];
            if !used {
                free.push(number);
            }
            used
        });
    }
}

/// The links of the screen of BACKEND, with rows as lines and the URIS of their numbers.
fn screen_links(backend: &dyn VtBackend, uris: &UriTable) -> Vec<LinkSpan> {
    let mut spans: Vec<LinkSpan> = Vec::new();
    for row in 0..backend.get_rows() {
        let links = backend.row_links(row);
        if links.iter().all(|&link| link == 0) {
            continue;
        }
        // The link of the last span, if it goes on.
        let mut open = 0;
        for ((col, link), cell) in (0..).zip(links).zip(backend.get_screen_line(row)) {
            if cell.width == 0 && col > 0 {
                // The second half of a wide character.
                if let Some(span) = spans.last_mut().filter(|_| open != 0) {
                    span.end_col = col + 1;
                }
                continue;
            }
            let Some(uri) = uris.uri(link) else {
                open = 0;
                continue;
            };
            if open != link {
                spans.push(LinkSpan {
                    uri: uri.to_string(),
                    line: row.into(),
                    col,
                    end_col: col,
                    text: String::new(),
                    settled: false,
                });
                open = link;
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
        self.open.is_none() && self.spans.iter().all(|s| s.line < scrolled)
    }

    /// Forget everything, e.g. because a resize reflows the text.
    pub fn clear(&mut self) {
        self.open = None;
        self.spans.clear();
    }

    /// Whether there are no spans or open links.
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty() && self.open.is_none()
    }

    /// Follow text that was wrapped again from layout OLD to layout NEW.
    ///
    /// A span that is on more than one row now is split, so that every span is
    /// on one row. Spans of one line of text that fit on one row again are
    /// joined.
    pub fn reflow(&mut self, old: &Layout, new: &Layout, moves: &[TextMove]) {
        if self.spans.is_empty() {
            return;
        }
        let mut result: Vec<LinkSpan> = Vec::with_capacity(self.spans.len());
        // The spans of one line of text keep their order, so that they can be
        // joined again.
        let mut group: Vec<LinkSpan> = Vec::new();
        let mut group_index: Option<usize> = None;
        for span in std::mem::take(&mut self.spans) {
            let index = move_index_line(span.line, moves);
            if group_index != index {
                result.extend(reflow_group(&group, old, new, moves));
                group.clear();
                group_index = index;
            }
            group.push(span);
        }
        result.extend(reflow_group(&group, old, new, moves));
        self.spans = result;
        self.reflowed = true;
    }

    pub fn start(&mut self, backend: &dyn VtBackend, scrolled: i64, uri: String) {
        self.finish(backend, scrolled);
        self.open = Some(OpenLink::at_cursor(backend, scrolled, uri));
    }

    pub fn set_insert_mode(&mut self, insert_mode: bool) {
        self.insert_mode = insert_mode;
    }

    /// The link for text on the alternate screen of BACKEND from now on, to URI or none.
    pub fn link_on_alt_screen(&mut self, uri: Option<&str>, backend: &dyn VtBackend) -> u16 {
        self.alt_link = uri.map_or(0, |uri| self.uris.number(uri, backend));
        self.on_alt_screen |= self.alt_link != 0;
        self.alt_link
    }

    pub fn alt_link(&self) -> u16 {
        self.alt_link
    }

    /// Whether the backend was given a link at any time.
    pub fn were_on_alt_screen(&self) -> bool {
        !self.uris.uris.is_empty()
    }

    pub fn left_alt_screen(&mut self) {
        self.on_alt_screen = false;
    }

    /// The links on the alternate screen, which BACKEND shows.
    pub fn on_alt_screen(&self, backend: &dyn VtBackend) -> Vec<LinkSpan> {
        match self.on_alt_screen {
            true => screen_links(backend, &self.uris),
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
                let merged = self.spans.last_mut().is_some_and(|last| {
                    let contiguous = last.uri == link.uri
                        && last.line == line
                        && last.end_col == from
                        && last.col + last.text.chars().map(width).sum::<u16>() == last.end_col;
                    if contiguous {
                        last.text.push_str(text);
                        last.end_col = to;
                        last.settled = false;
                    }
                    contiguous
                });
                if !merged {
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
        let reflowed = self.reflowed;
        self.reflowed = false;
        let mut probed = false;
        let mut result = Vec::new();
        for s in self.spans.iter_mut().rev() {
            let Some(display) = s.trimmed_for_display() else {
                s.settled = s.line < scrolled;
                continue;
            };
            if all || reflowed || !s.settled || !std::mem::replace(&mut probed, true) {
                let was_settled = s.settled;
                s.settled = s.line < scrolled;
                result.push((display, was_settled));
            }
        }
        self.shown = !result.is_empty();
        Some(result)
    }
}

/// The width of C in columns.
fn width(c: char) -> u16 {
    u16::try_from(UnicodeWidthChar::width(c).unwrap_or(0)).unwrap_or(0)
}

/// The move of the line of text that LINE is on.
fn move_index_line(line: i64, moves: &[TextMove]) -> Option<usize> {
    let after = moves.partition_point(|text| text.old_first <= line);
    after.checked_sub(1)
}

/// The spans that GROUP becomes when the text around it is wrapped again.
///
/// GROUP holds the spans of one line of text, in order.
fn reflow_group(
    group: &[LinkSpan],
    old: &Layout,
    new: &Layout,
    moves: &[TextMove],
) -> Vec<LinkSpan> {
    let Some(index) = group.first().and_then(|span| move_index_line(span.line, moves)) else {
        // The text is not in the layout: it did not move.
        return group.to_vec();
    };
    let Some(text) = moves.get(index) else {
        return group.to_vec();
    };
    let new_cols = new.cols.max(1);
    let mut result: Vec<LinkSpan> = Vec::with_capacity(group.len());
    // Extra columns skipped if a wide character does not fit and `new` lacks
    // explicit trailing-spacer metadata (e.g. uniform layouts in unit tests).
    let mut extra_skip = 0i64;
    for span in group {
        let row = span.line - text.old_first;
        if row >= text.old_rows {
            // Below the text of the layout: it did not move either.
            result.push(span.clone());
            continue;
        }
        let mut offset = old.logical_offset(text.old_first, span.line, i64::from(span.col));
        let mut placed_any = false;
        for c in span.text.chars() {
            let w = i64::from(width(c));
            if w == 0 && placed_any {
                if let Some(last) = result.last_mut() {
                    last.text.push(c);
                    continue;
                }
            }
            let (mut line, mut new_col) =
                new.pos_at_offset(text.new_first, text.new_rows, offset + extra_skip);
            let row_w = new.row_width(line);
            if w > 1
                && new_col + w > new_cols
                && line + 1 < text.new_first + text.new_rows
                && row_w == new_cols
            {
                let skip = new_cols - new_col;
                extra_skip += skip;
                (line, new_col) =
                    new.pos_at_offset(text.new_first, text.new_rows, offset + extra_skip);
            }
            let new_col = new_col.min(new_cols - 1);
            let end_col = (new_col + w).min(new_cols);
            match result.last_mut() {
                Some(last)
                    if last.uri == span.uri
                        && last.line == line
                        && i64::from(last.end_col) == new_col =>
                {
                    // The text of the span goes on where the last one ended.
                    last.end_col = end_col as u16;
                    last.text.push(c);
                }
                _ => result.push(LinkSpan {
                    uri: span.uri.clone(),
                    line,
                    col: new_col as u16,
                    end_col: end_col as u16,
                    text: c.to_string(),
                    settled: false,
                }),
            }
            placed_any = true;
            offset += w;
        }
    }
    result
}

#[cfg(test)]
mod reflow_tests {
    use super::*;
    use crate::images::WrappedRow;

    fn span(uri: &str, line: i64, col: u16, text: &str) -> LinkSpan {
        LinkSpan {
            uri: uri.to_string(),
            line,
            col,
            end_col: col + text.chars().count() as u16,
            text: text.to_string(),
            settled: false,
        }
    }

    fn move_of(old_first: i64, old_rows: i64, new_first: i64, new_rows: i64) -> TextMove {
        TextMove {
            old_first,
            old_rows,
            new_first,
            new_rows,
        }
    }

    fn uniform_layout(rows: usize, cols: i64) -> Layout {
        let mut list = vec![WrappedRow::plain(true, cols as u16); rows];
        if let Some(last) = list.last_mut() {
            last.wrapped = false;
        }
        Layout {
            rows: list,
            last_line: rows as i64 - 1,
            cols,
        }
    }

    #[test]
    fn a_span_follows_the_text_it_is_on() {
        let mut links = Links::default();
        links.spans.push(span("u:1", 0, 4, "abcdefghij"));
        // The text of the line took one row of 20 columns, now it takes two of 10.
        links.reflow(&uniform_layout(1, 20), &uniform_layout(2, 10), &[move_of(0, 1, 0, 2)]);
        assert_eq!(links.spans.len(), 2);
        assert_eq!(links.spans[0].text, "abcdef");
        assert_eq!((links.spans[0].line, links.spans[0].col), (0, 4));
        assert_eq!(links.spans[1].text, "ghij");
        assert_eq!((links.spans[1].line, links.spans[1].col), (1, 0));
        // And a wider window joins the parts again.
        links.reflow(&uniform_layout(2, 10), &uniform_layout(1, 20), &[move_of(0, 2, 0, 1)]);
        assert_eq!(links.spans.len(), 1);
        assert_eq!(links.spans[0].text, "abcdefghij");
        assert_eq!((links.spans[0].line, links.spans[0].col), (0, 4));
        assert_eq!(links.spans[0].end_col, 14);
    }

    #[test]
    fn two_links_of_one_line_keep_their_own_text() {
        let mut links = Links::default();
        links.spans.push(span("u:1", 0, 0, "abcd"));
        links.spans.push(span("u:2", 0, 4, "efgh"));
        links.reflow(&uniform_layout(1, 20), &uniform_layout(1, 20), &[move_of(0, 1, 0, 1)]);
        assert_eq!(links.spans.len(), 2);
        assert_eq!(links.spans[0].uri, "u:1");
        assert_eq!(links.spans[0].text, "abcd");
        assert_eq!(links.spans[1].uri, "u:2");
        assert_eq!(links.spans[1].text, "efgh");
    }

    #[test]
    fn a_wide_character_that_does_not_fit_goes_to_the_next_row() {
        // The text "ab가cd" in a row of four columns: "ab" and the wide character
        // fill the first row, and "cd" goes to the next one.
        let mut links = Links::default();
        links.spans.push(span("u:1", 0, 2, "가cd"));
        links.reflow(&uniform_layout(1, 20), &uniform_layout(2, 4), &[move_of(0, 1, 0, 2)]);
        assert_eq!(links.spans.len(), 2);
        assert_eq!(links.spans[0].text, "가");
        assert_eq!((links.spans[0].line, links.spans[0].col), (0, 2));
        assert_eq!(links.spans[0].end_col, 4);
        assert_eq!(links.spans[1].text, "cd");
        assert_eq!((links.spans[1].line, links.spans[1].col), (1, 0));
        // A row of three columns does not fit the wide character, so it goes to
        // the next row, and the text behind it follows it there.
        let mut links = Links::default();
        links.spans.push(span("u:1", 0, 2, "가cd"));
        links.reflow(&uniform_layout(1, 20), &uniform_layout(3, 3), &[move_of(0, 1, 0, 3)]);
        assert_eq!(links.spans.len(), 2);
        assert_eq!(links.spans[0].text, "가c");
        assert_eq!((links.spans[0].line, links.spans[0].col), (1, 0));
        assert_eq!(links.spans[1].text, "d");
        assert_eq!((links.spans[1].line, links.spans[1].col), (2, 0));
    }

    #[test]
    fn a_span_below_the_text_of_the_layout_stays_where_it_is() {
        let mut links = Links::default();
        links.spans.push(span("u:1", 5, 3, "text"));
        links.reflow(&uniform_layout(2, 20), &uniform_layout(3, 10), &[move_of(0, 2, 0, 3)]);
        assert_eq!(links.spans.len(), 1);
        assert_eq!((links.spans[0].line, links.spans[0].col), (5, 3));
        assert_eq!(links.spans[0].text, "text");
    }

    #[test]
    fn reflow_tracks_wide_char_padding_and_trims_trailing_spaces() {
        // Narrowing "1234567가LINK" (20 -> 8): row 0 leaves a trailing spacer before '가'.
        let mut links = Links::default();
        links.spans.push(span("u:1", 0, 9, "LINK"));
        let wide = Layout {
            rows: vec![WrappedRow::plain(false, 20)],
            last_line: 0,
            cols: 20,
        };
        let narrow = Layout {
            rows: vec![
                WrappedRow { wrapped: true, starts_wide: false, cols: 8, trailing_spacer: true },
                WrappedRow { wrapped: false, starts_wide: true, cols: 8, trailing_spacer: false },
            ],
            last_line: 1,
            cols: 8,
        };
        let to_narrow = wide.text_moves(&narrow, 0);
        links.reflow(&wide, &narrow, &to_narrow);
        assert_eq!(links.spans.len(), 1);
        assert_eq!((links.spans[0].line, links.spans[0].col, links.spans[0].end_col), (1, 2, 6));
        assert_eq!(links.spans[0].text, "LINK");

        // Widening back (8 -> 20): trailing spacer on row 0 must not shift LINK to col 10.
        let to_wide = narrow.text_moves(&wide, 0);
        links.reflow(&narrow, &wide, &to_wide);
        assert_eq!(links.spans.len(), 1);
        assert_eq!((links.spans[0].line, links.spans[0].col, links.spans[0].end_col), (0, 9, 13));
        assert_eq!(links.spans[0].text, "LINK");

        // Splitting a link right after a space keeps the space internally so
        // widening rejoins it intact, while projection trims trailing spaces.
        let mut spaced = Links::default();
        spaced.spans.push(span("u:sp", 0, 0, "hello world"));
        spaced.reflow(&uniform_layout(1, 20), &uniform_layout(2, 6), &[move_of(0, 1, 0, 2)]);
        let displayed: Vec<_> = spaced
            .between(0..10)
            .filter_map(LinkSpan::trimmed_for_display)
            .collect();
        assert_eq!(displayed.len(), 2);
        assert_eq!((displayed[0].line, displayed[0].col, displayed[0].end_col), (0, 0, 5));
        assert_eq!(displayed[0].text, "hello");
        assert_eq!((displayed[1].line, displayed[1].col, displayed[1].end_col), (1, 0, 5));
        assert_eq!(displayed[1].text, "world");
        spaced.reflow(&uniform_layout(2, 6), &uniform_layout(1, 20), &[move_of(0, 2, 0, 1)]);
        assert_eq!(spaced.spans.len(), 1);
        assert_eq!((spaced.spans[0].line, spaced.spans[0].col, spaced.spans[0].end_col), (0, 0, 11));
        assert_eq!(spaced.spans[0].text, "hello world");

        // Multi-space link round-trips intact even when a middle row is all spaces.
        let mut spaces3 = Links::default();
        spaces3.spans.push(span("u:sp3", 0, 0, "a   b"));
        spaces3.reflow(&uniform_layout(1, 20), &uniform_layout(3, 2), &[move_of(0, 1, 0, 3)]);
        let collected = spaces3.collect(0, 0, true).unwrap();
        let texts: Vec<_> = collected.iter().map(|(s, _)| s.text.as_str()).collect();
        assert_eq!(texts, ["b", "a"]);
        spaces3.reflow(&uniform_layout(3, 2), &uniform_layout(1, 20), &[move_of(0, 3, 0, 1)]);
        assert_eq!(spaces3.spans.len(), 1);
        assert_eq!(spaces3.spans[0].text, "a   b");

        // A combining mark stays attached to its base character at a row end.
        let mut comb = Links::default();
        comb.spans.push(LinkSpan {
            uri: "u:c".to_string(),
            line: 0,
            col: 0,
            end_col: 4,
            text: "abce\u{0301}d".to_string(),
            settled: false,
        });
        comb.reflow(&uniform_layout(1, 20), &uniform_layout(2, 4), &[move_of(0, 1, 0, 2)]);
        assert_eq!(comb.spans.len(), 2);
        assert_eq!(comb.spans[0].text, "abce\u{0301}");
        assert_eq!(comb.spans[1].text, "d");
        assert_eq!((comb.spans[1].line, comb.spans[1].col), (1, 0));
    }
}

#[cfg(all(test, feature = "backend-alacritty"))]
mod uri_table_tests {
    use super::*;
    use crate::backend::alacritty::AlacrittyBackend;

    #[test]
    fn full_table_is_cheap_and_recovers() {
        let mut backend = AlacrittyBackend::new(50, 60).unwrap();
        let mut table = UriTable::default();
        for i in 0..2500 {
            let link = table.number(&format!("http://{i}"), &backend);
            assert_eq!(link != 0, i < 2047, "{i}");
            backend.set_link(link).unwrap();
            backend.process_input(b"x").unwrap();
        }
        // Links that are there already still work.
        assert_eq!(table.number("http://7", &backend), 8);
        backend.process_input(b"\x1b[H\x1b[2J").unwrap();
        let new = (0..600).map(|i| table.number(&format!("http://new{i}"), &backend));
        let missing = new.filter(|&link| link == 0).count();
        assert!(missing <= UriTable::LINKS_PER_SCAN, "{missing}");
    }
}
