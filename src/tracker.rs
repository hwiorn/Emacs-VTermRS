//! Feeds terminal output to a backend and keeps track of what the backend does not
//! know: where links and images are.

use anyhow::Result;
use parking_lot::{
    MappedRwLockReadGuard, MappedRwLockWriteGuard, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard,
};
use unicode_normalization::UnicodeNormalization;

use crate::backend::VtBackend;
use crate::event::{EventSender, ImagePlace, TermEvent};
use crate::image_update::ImageStore;
use crate::images::{ImageLog, ImageOp, Layout, ShownImages, WrappedRow};
use crate::links::Links;
use crate::prompts::Prompts;
use crate::osc_interceptor::{OscInterceptor, RowShift, ScreenMark};

/// A backend, or a box with one.
pub trait AsBackend {
    fn as_backend(&self) -> &(dyn VtBackend + 'static);
    fn as_backend_mut(&mut self) -> &mut (dyn VtBackend + 'static);
}

impl<B: VtBackend + 'static> AsBackend for B {
    fn as_backend(&self) -> &(dyn VtBackend + 'static) {
        self
    }
    fn as_backend_mut(&mut self) -> &mut (dyn VtBackend + 'static) {
        self
    }
}

impl AsBackend for Box<dyn VtBackend + Send> {
    fn as_backend(&self) -> &(dyn VtBackend + 'static) {
        &**self
    }
    fn as_backend_mut(&mut self) -> &mut (dyn VtBackend + 'static) {
        &mut **self
    }
}

/// Where the links and images of a terminal are.
#[derive(Default)]
pub struct Tracker {
    pub links: Mutex<Links>,
    pub images: Mutex<ImageLog>,
    pub prompts: Mutex<Prompts>,
    shown: Mutex<ShownImages>,
    store: Mutex<ImageStore>,
    /// The start of a character whose other bytes did not arrive yet. Backends
    /// get it whole, so that they can be resized at any time.
    partial: Mutex<Vec<u8>>,
}

impl Tracker {
    /// Replace the image events in EVENTS, which came from the last output, by
    /// updates for clients, and follow where the images are.
    pub fn image_updates(&self, events: Vec<TermEvent>) -> Vec<TermEvent> {
        let ops = self.images.lock().take();
        let mut shown = self.shown.lock();
        crate::image_update::image_updates(events, ops, &mut shown, &mut self.store.lock())
    }

    /// Updates that show the images of `screen_images` to a client without any.
    pub fn all_image_updates(&self, first_line: i64) -> Vec<TermEvent> {
        let mut shown = self.shown.lock();
        let places = shown.places(first_line);
        let mut store = self.store.lock();
        store.prune(&shown);
        let updates = store.updates(&places);
        updates.into_iter().map(|update| TermEvent::ImageUpdate(Box::new(update))).collect()
    }

    /// The images on the screen or in scrollback from FIRST_LINE onward.
    pub fn screen_images(&self, first_line: i64) -> Vec<ImagePlace> {
        let mut shown = self.shown.lock();
        let places = shown.places(first_line);
        self.store.lock().prune(&shown);
        places
    }

    /// Drop tracked scrollback links, prompts, and images older than FIRST_LINE.
    pub fn forget_before(&self, first_line: i64) {
        self.links.lock().forget_before(first_line);
        self.prompts.lock().forget_before(first_line);
        let mut shown = self.shown.lock();
        shown.forget_before(first_line);
        self.store.lock().prune(&shown);
    }

    /// The same as `links_between` for the alternate screen, which BACKEND shows.
    pub fn alt_screen_links(&self, backend: &dyn VtBackend) -> Vec<(u16, u16, String, String)> {
        let spans = self.links.lock().on_alt_screen(backend);
        spans.into_iter().map(|span| (span.line as u16, span.col, span.text, span.uri)).collect()
    }

    /// The row, column, text and URI of each link in LINES, with rows counted
    /// from the first of them.
    pub fn links_between(&self, lines: std::ops::Range<i64>) -> Vec<(u16, u16, String, String)> {
        let first = lines.start;
        self.links
            .lock()
            .between(lines)
            .filter_map(|span| span.trimmed_for_display())
            .map(|span| ((span.line - first) as u16, span.col, span.text, span.uri))
            .collect()
    }
}

/// What is needed to follow the output of a terminal.
pub struct Feeder<'a, B: AsBackend> {
    pub tracker: &'a Tracker,
    pub backend: &'a RwLock<B>,
    pub interceptor: &'a Mutex<OscInterceptor>,
    pub sender: EventSender,
    /// Whether lines that leave the main screen are reported.
    pub keeps_history: bool,
    pub cols: u16,
}

impl<B: AsBackend> Feeder<'_, B> {
    fn read(&self) -> MappedRwLockReadGuard<'_, dyn VtBackend + 'static> {
        RwLockReadGuard::map(self.backend.read(), |backend| backend.as_backend())
    }

    fn write_lock(&self) -> MappedRwLockWriteGuard<'_, dyn VtBackend + 'static> {
        RwLockWriteGuard::map(self.backend.write(), |backend| backend.as_backend_mut())
    }

    /// Resize the backend and follow what that does to the text.
    pub fn resize(&self, rows: u16, cols: u16) -> Result<()> {
        // Finish any open main-screen link before resizing so its text so far
        // reflows alongside completed spans, then resume at the post-resize cursor.
        let open_uri = {
            let backend = self.read();
            (!backend.is_alt_screen())
                .then(|| {
                    self.tracker
                        .links
                        .lock()
                        .suspend(&*backend, self.sender.scrolled_lines())
                })
                .flatten()
        };
        let layout = (cols != self.cols && self.follows_lines())
            .then(|| self.layout(self.cols))
            .flatten();
        if layout.is_some() {
            self.sender.note_scrolled_lines();
        }
        self.write_lock().resize(rows, cols)?;
        if let Some(old) = layout {
            self.log_reflow(&old, cols);
        }
        if let Some(uri) = open_uri {
            let backend = self.read();
            if !backend.is_alt_screen() {
                self.tracker
                    .links
                    .lock()
                    .start(&*backend, self.sender.scrolled_lines(), uri);
            }
        }
        let mut interceptor = self.interceptor.lock();
        interceptor.set_screen_size(rows, cols);
        if interceptor.scroll_region().margins.is_some() {
            crate::backend::reset_margins(&mut *self.write_lock())?;
            interceptor.forget_margins();
        }
        drop(interceptor);
        Ok(())
    }

    /// Process DATA: intercept its sequences and feed the rest, which is returned,
    /// to the backend.
    pub fn write(&self, data: &[u8]) -> Result<Vec<u8>> {
        let (filtered, marks) = {
            let mut interceptor = self.interceptor.lock();
            let region = interceptor.scroll_region();
            let filtered = interceptor.process(data);
            let marks = interceptor.take_screen_marks();
            let _ = interceptor.take_clear_scrollback_seen();
            let insert_mode = interceptor.take_insert_mode_used();
            drop(interceptor);
            self.tracker.links.lock().set_insert_mode(insert_mode);
            self.tracker.images.lock().region = region;
            (filtered, marks)
        };
        // The start of a character waits for its other bytes, unless something else
        // follows it.
        let mut partial = std::mem::take(&mut *self.tracker.partial.lock());
        let held = partial.len();
        let text = if held > 0 {
            partial.extend_from_slice(&filtered);
            &partial
        } else {
            &filtered
        };
        let mut end = text.len() - partial_character_len(text);
        if marks.last().is_some_and(|&(offset, _)| offset + held > end) {
            end = text.len();
        }
        *self.tracker.partial.lock() = text[end..].to_vec();
        let mut start = 0;
        for (offset, mark) in marks {
            self.feed_text(&text[start..offset + held])?;
            start = offset + held;
            crate::backend::apply_screen_mark(&mut *self.write_lock(), &mark)?;
            if mark == ScreenMark::ClearScrollback {
                self.tracker.forget_before(self.sender.scrolled_lines());
                continue;
            }
            if matches!(mark, ScreenMark::PromptStart | ScreenMark::PromptEnd) {
                self.track_prompt(mark == ScreenMark::PromptStart);
                continue;
            }
            self.track_image_mark(&mark);
            self.link_on_alt_screen(&mark)?;
            self.track_link_mark(mark);
        }
        self.feed_text(&text[start..end])?;
        // Only now: marks later in this write may belong to a new link.
        let scrolled = self.sender.scrolled_lines();
        if self.tracker.links.lock().idle(scrolled) {
            self.interceptor.lock().stop_tracking_links();
        }
        Ok(filtered)
    }

    /// Whether something must know how a new width moves lines.
    fn follows_lines(&self) -> bool {
        self.interceptor.lock().tracks_images()
            || !self.tracker.prompts.lock().is_empty()
            || !self.tracker.links.lock().is_empty()
    }

    /// Note a prompt of the shell at the cursor.
    fn track_prompt(&self, start: bool) {
        let backend = self.read();
        if backend.is_alt_screen() || !self.keeps_history {
            return;
        }
        let cursor = backend.get_cursor();
        let line = self.sender.scrolled_lines() + i64::from(cursor.row);
        let mut prompts = self.tracker.prompts.lock();
        if start {
            prompts.start(line, cursor.col);
        } else {
            prompts.end(line, cursor.col);
        }
    }

    /// The layout of the main screen and its history in COLS columns, if it is
    /// shown and a new width can change it.
    fn layout(&self, cols: u16) -> Option<Layout> {
        let backend = self.read();
        if backend.is_alt_screen() || !backend.reflows() {
            return None;
        }
        let sender = &self.sender;
        let rows = backend.get_rows();
        let mut rows_layout = sender.wrapped_lines();
        rows_layout.extend((0..rows).map(|row| WrappedRow::from_screen(&*backend, row, cols)));
        Some(Layout {
            rows: rows_layout,
            last_line: sender.scrolled_lines() + rows as i64 - 1,
            cols: cols.into(),
        })
    }

    /// Log how the lines moved from the layout OLD to the one in COLS columns.
    fn log_reflow(&self, old: &Layout, cols: u16) {
        if let Some(new) = self.layout(cols) {
            let moves = old.text_moves(&new, self.sender.least_scrolled_lines());
            self.tracker.prompts.lock().reflow(old, &new, &moves);
            self.tracker.links.lock().reflow(old, &new, &moves);
            if self.interceptor.lock().tracks_images() {
                let moves = old.row_moves(&new, &moves);
                if !moves.is_empty() {
                    self.tracker.images.lock().push(ImageOp::Reflow(moves));
                }
            }
        }
    }

    /// Follow what a resize does to the main screen while it is not shown.
    fn track_screen_switch(&self, mark: &ScreenMark) {
        if *mark == ScreenMark::ScreenSwitching {
            if let Some(layout) = self.layout(self.cols) {
                self.sender.note_scrolled_lines();
                self.tracker.images.lock().hidden = Some(layout);
            }
        } else if !self.read().is_alt_screen() {
            let hidden = self.tracker.images.lock().hidden.take();
            // The text can be wrapped differently even in the width it had before.
            if let Some(old) = hidden {
                self.log_reflow(&old, self.cols);
            }
        }
    }

    /// Log which rows moved in the sequence before `ScreenMark::RowsShifted`.
    fn log_row_shift(&self, backend: &dyn VtBackend) {
        let Some((shift, region, cursor_row, scrolled)) = self.tracker.images.lock().shifting.take() else {
            return;
        };
        let rows = backend.get_rows() as i64;
        let (top, bottom) = match region.margins {
            Some((top, bottom)) => (
                top as i64 - 1,
                if bottom == 0 { rows } else { rows.min(bottom.into()) },
            ),
            None => (0, rows),
        };
        let in_region = (top..bottom).contains(&cursor_row);
        let (first, by) = match shift {
            RowShift::Insert(n) if in_region => (cursor_row, i64::from(n)),
            RowShift::Delete(n) if in_region => (cursor_row, -i64::from(n)),
            RowShift::Up(n) => (top, -i64::from(n)),
            RowShift::Down(n) => (top, n.into()),
            RowShift::ReverseIndex if cursor_row == top => (top, 1),
            RowShift::Index if cursor_row == bottom - 1 => (top, -1),
            _ => return,
        };
        let alt = backend.is_alt_screen();
        // Rows that went to the scrollback keep their line numbers.
        let saved = self.sender.scrolled_lines() - scrolled;
        let (by, below, base) = if alt {
            (by, 0, 0)
        } else {
            // The rows below the region stay on the screen, one line later for
            // each saved row.
            (by + saved, saved, scrolled)
        };
        let follows_images = self.interceptor.lock().tracks_images();
        let mut images = self.tracker.images.lock();
        let mut prompts = self.tracker.prompts.lock();
        // An image that moves past the last row is gone, but not one below the region.
        for (first, last, by) in [(bottom, rows + below, below), (first, bottom, by)] {
            if by == 0 || first >= last {
                continue;
            }
            if !alt {
                prompts.move_rows(base + first, base + last, by);
            }
            if follows_images {
                images.push(ImageOp::Move {
                    first: base + first,
                    last: base + last,
                    by,
                    alt,
                });
            }
        }
    }

    /// Log where MARK, which was just reached in the stream, affects images and prompts.
    fn track_image_mark(&self, mark: &ScreenMark) {
        if let ScreenMark::MarginsChanged(region) = mark {
            self.tracker.images.lock().region = *region;
            return;
        }
        if matches!(mark, ScreenMark::ScreenSwitching | ScreenMark::ScreenSwitched) {
            self.track_screen_switch(mark);
            return;
        }
        if !matches!(
            mark,
            ScreenMark::ImagePlaced
                | ScreenMark::ImagesDeleted(_)
                | ScreenMark::ImagesErased { .. }
                | ScreenMark::RowsShifting { .. }
                | ScreenMark::RowsShifted
        ) {
            return;
        }
        let backend = self.read();
        if let ScreenMark::RowsShifting { shift, region } = mark {
            let scrolled = self.sender.scrolled_lines();
            let cursor_row = backend.get_cursor().row.into();
            self.tracker.images.lock().shifting = Some((*shift, *region, cursor_row, scrolled));
            return;
        }
        if *mark == ScreenMark::RowsShifted {
            self.log_row_shift(&*backend);
            return;
        }
        let alt = backend.is_alt_screen();
        let top = if alt {
            0
        } else {
            self.sender.scrolled_lines()
        };
        let cursor = backend.get_cursor();
        let line = top + cursor.row as i64;
        if let ScreenMark::ImagesErased { whole_screen } = mark {
            if !alt {
                let mut prompts = self.tracker.prompts.lock();
                if *whole_screen {
                    prompts.erase_from(top);
                } else {
                    prompts.erase_after(line, Some(cursor.col));
                }
            }
            if !self.interceptor.lock().tracks_images() {
                return;
            }
        }
        self.tracker.images.lock().push(match mark {
            ScreenMark::ImagesDeleted(which) if which.at_cursor => {
                ImageOp::Delete { line: Some(line), col: Some(cursor.col), z: None, alt }
            }
            ScreenMark::ImagesDeleted(which) => ImageOp::Delete {
                line: which.row.map(|row| top + i64::from(row)),
                col: which.column,
                z: which.z,
                alt,
            },
            ScreenMark::ImagePlaced => ImageOp::Place {
                line,
                col: cursor.col,
                alt,
            },
            ScreenMark::ImagesErased { whole_screen: true } => {
                ImageOp::EraseFrom { line: top, alt }
            }
            _ => ImageOp::EraseFrom {
                line: line + i64::from(cursor.col > 0),
                alt,
            },
        });
    }

    /// Let the backend link the text on the alternate screen, as MARK says.
    fn link_on_alt_screen(&self, mark: &ScreenMark) -> Result<()> {
        let link = {
            let backend = self.read();
            let alt = backend.is_alt_screen();
            let mut links = self.tracker.links.lock();
            match mark {
                ScreenMark::HyperlinkStart(link) if alt => {
                    links.link_on_alt_screen(Some(&link.uri), &*backend)
                }
                ScreenMark::HyperlinkEnd | ScreenMark::ScreenSwitching if links.alt_link() != 0 => {
                    links.link_on_alt_screen(None, &*backend)
                }
                ScreenMark::ScreenSwitched if !alt => {
                    links.left_alt_screen();
                    return Ok(());
                }
                ScreenMark::ScreenSwitched if links.were_on_alt_screen() => {
                    links.link_on_alt_screen(None, &*backend)
                }
                // Backends restore the link that was there when the cursor was saved.
                ScreenMark::CursorRestored if alt => links.alt_link(),
                _ => return Ok(()),
            }
        };
        self.write_lock().set_link(link)
    }

    /// Update the links for MARK, which was just reached in the stream.
    fn track_link_mark(&self, mark: ScreenMark) {
        let backend = self.read();
        let scrolled = self.sender.scrolled_lines();
        let mut links = self.tracker.links.lock();
        if backend.is_alt_screen() {
            // Main screen links wait. Full screen programs move rows in ways
            // that cannot be followed, so the backend keeps their links.
            links.cancel();
            return;
        }
        match mark {
            ScreenMark::HyperlinkStart(link) => {
                // Without scrollback or with margins, scrolling is not reported.
                let followed = self.keeps_history
                    && self.interceptor.lock().scroll_region().margins.is_none();
                if followed {
                    links.start(&*backend, scrolled, link.uri);
                } else {
                    // The text from now on does not belong to the one before.
                    links.cancel();
                }
            }
            ScreenMark::HyperlinkEnd => links.finish(&*backend, scrolled),
            // Margins set on the alternate screen stay in effect after it.
            ScreenMark::CursorMoved if self.interceptor.lock().scroll_region().margins.is_some() => {
                links.rows_moved(&*backend, scrolled)
            }
            ScreenMark::CursorMoved => links.cursor_moved(&*backend, scrolled),
            ScreenMark::RowTailChanged => links.row_tail_changed(&*backend, scrolled),
            ScreenMark::RowErased => links.row_erased(&*backend, scrolled),
            ScreenMark::ScreenTailErased => links.screen_tail_erased(&*backend, scrolled),
            ScreenMark::RowsMoved => links.rows_moved(&*backend, scrolled),
            ScreenMark::MoveScreenToScrollback { .. }
            | ScreenMark::PromptStart
            | ScreenMark::PromptEnd
            | ScreenMark::ImagePlaced
            | ScreenMark::ImagesDeleted(_)
            | ScreenMark::ImagesErased { .. }
            | ScreenMark::RowsShifting { .. }
            | ScreenMark::RowsShifted
            | ScreenMark::ScreenSwitching
            | ScreenMark::ScreenSwitched
            | ScreenMark::CursorRestored
            | ScreenMark::MarginsChanged(_)
            | ScreenMark::ClearScrollback => {}
        }
    }

    /// Feed output between two marks to the backend.
    fn feed_text(&self, bytes: &[u8]) -> Result<()> {
        let links_shown = self.links_on_screen();
        let follows_rows = {
            let follows_images = self.interceptor.lock().tracks_images();
            let alt = self.read().is_alt_screen();
            let images = self.tracker.images.lock();
            if alt {
                follows_images && images.alt_images()
            } else {
                images.region.margins.is_some()
                    && (follows_images
                        || (!links_shown && !self.tracker.prompts.lock().is_empty()))
            }
        };
        // Links are not followed on such screens.
        if follows_rows {
            self.feed_following_images(bytes)
        } else {
            self.feed_tracking_links(bytes)
        }
    }

    /// Feed output in pieces that scroll by one row at most, and log those that
    /// do. The scrollback, whose growth tells about scrolling otherwise, does not
    /// get rows from the alternate screen or from the middle of the main one.
    fn feed_following_images(&self, bytes: &[u8]) -> Result<()> {
        let mut rest = bytes;
        while !rest.is_empty() {
            let sender = &self.sender;
            let scrolled = sender.scrolled_lines();
            let (before, cols, rows) = {
                let backend = self.read();
                (backend.get_cursor(), backend.get_cols(), backend.get_rows())
            };
            let bottom = match self.tracker.images.lock().region.margins {
                Some((_, bottom)) if bottom > 0 => rows.min(bottom as u16),
                _ => rows,
            };
            let last_row = if before.row < bottom { bottom } else { rows } - 1;
            let still = still_piece_len(rest, last_row.saturating_sub(before.row).into(), cols.into());
            if still > 0 {
                let (piece, tail) = rest.split_at(still);
                rest = tail;
                self.feed_backend(piece)?;
                continue;
            }
            if let Some((len, count)) = repeat_sequence(rest) {
                let (piece, tail) = rest.split_at(len);
                rest = tail;
                let backend = self.read();
                let is_wide = before.col > 0
                    && backend.get_screen_cell(before.row, before.col - 1).width == 0;
                drop(backend);
                self.feed_backend(piece)?;
                let backend = self.read();
                let after = backend.get_cursor();
                let columns = count * if is_wide { 2 } else { 1 } + i64::from(before.col)
                    - i64::from(after.col);
                let wraps = (columns + i64::from(cols) / 2) / i64::from(cols);
                let rows = i64::from(before.row) + wraps - i64::from(after.row);
                if rows > 0 {
                    let mut images = self.tracker.images.lock();
                    let region = images.region;
                    let shift = RowShift::Up(rows as u32);
                    images.shifting = Some((shift, region, before.row.into(), scrolled));
                    drop(images);
                    self.log_row_shift(&*backend);
                }
                continue;
            }
            let len = scrolling_piece_len(rest, (cols as usize).saturating_sub(2).max(1));
            let (piece, tail) = rest.split_at(len);
            rest = tail;
            self.feed_backend(piece)?;

            let backend = self.read();
            let after = backend.get_cursor();
            let line_feed = matches!(piece[0], 0x0a..=0x0c);
            // Text that is shorter than the row ends further left only after a wrap.
            let wrapped = piece[0] >= 0x20 && after.row == before.row && after.col < before.col;
            if line_feed || wrapped {
                let mut images = self.tracker.images.lock();
                let region = images.region;
                images.shifting = Some((RowShift::Index, region, before.row.into(), scrolled));
                drop(images);
                self.log_row_shift(&*backend);
            }
        }
        Ok(())
    }

    /// Feed output to the backend. While a link is open or on the screen, text
    /// is fed piece by piece around control characters: the cells they skip are
    /// not part of an open link, and each piece starts at a known cursor.
    fn feed_tracking_links(&self, bytes: &[u8]) -> Result<()> {
        let mut rest = bytes;
        while !rest.is_empty() && self.links_on_screen() {
            let is_control = |b: &u8| matches!(b, 0x08..=0x0d);
            let start = rest.iter().position(is_control).unwrap_or(rest.len());
            let len = rest[start..].iter().take_while(|&b| is_control(b)).count();
            self.feed_near_links(&rest[..start])?;
            let control = &rest[start..start + len];
            rest = &rest[start + len..];
            if control.is_empty() {
                break;
            }
            let uri = self.with_links(|links, backend, scrolled| links.suspend(backend, scrolled));
            self.feed_backend(control)?;
            if let Some(uri) = uri {
                self.with_links(|links, backend, scrolled| links.start(backend, scrolled, uri));
            }
        }
        self.feed_backend(rest)
    }

    /// Feed TEXT, without cursor movement, and drop the links it overwrites.
    fn feed_near_links(&self, mut text: &[u8]) -> Result<()> {
        while let Some(first) =
            self.with_links(|links, backend, scrolled| links.before_write(backend, scrolled, text))
        {
            let (head, tail) = text.split_at(first.len);
            self.feed_backend(head)?;
            self.with_links(|links, backend, scrolled| {
                links.after_first_char(backend, scrolled, first)
            });
            text = tail;
        }
        self.feed_backend(text)
    }

    fn links_on_screen(&self) -> bool {
        self.with_links(|links, backend, scrolled| {
            links.has_open_link() || (!links.idle(scrolled) && !backend.is_alt_screen())
        })
    }

    fn with_links<T>(&self, f: impl FnOnce(&mut Links, &dyn VtBackend, i64) -> T) -> T {
        let backend = self.read();
        let scrolled = self.sender.scrolled_lines();
        f(&mut self.tracker.links.lock(), &*backend, scrolled)
    }

    /// Feed intercepted output to the backend, NFC-normalizing its text.
    fn feed_backend(&self, filtered: &[u8]) -> Result<()> {
        if filtered.is_empty() {
            return Ok(());
        }
        // Fast-path: pure ASCII / escape sequences need no NFC normalization or allocation.
        if filtered.is_ascii() {
            return self.write_lock().process_input(filtered);
        }

        // Normalize contiguous printable/UTF-8 text spans (including ASCII base characters
        // before UTF-8 combining marks such as `e` + U+0301 -> `é`) while preserving
        // control bytes (< 0x20, 0x7f) and invalid UTF-8 bytes verbatim.
        let mut normalized = Vec::with_capacity(filtered.len());
        let mut i = 0;
        while i < filtered.len() {
            let b = filtered[i];
            if b == 0x1b {
                // Copy ESC / CSI escape sequence verbatim so `.nfc()` never composes
                // a CSI final byte (e.g., `m`, `A`, `K`) with a following combining mark.
                normalized.push(b);
                i += 1;
                if i < filtered.len() {
                    let next = filtered[i];
                    if next == b'[' {
                        // CSI: parameter/intermediate bytes 0x20..=0x3F + final byte 0x40..=0x7E
                        normalized.push(next);
                        i += 1;
                        while i < filtered.len() && (0x20..=0x3f).contains(&filtered[i]) {
                            normalized.push(filtered[i]);
                            i += 1;
                        }
                        if i < filtered.len() && (0x40..=0x7e).contains(&filtered[i]) {
                            normalized.push(filtered[i]);
                            i += 1;
                        }
                    } else if (0x20..=0x2f).contains(&next) {
                        // nF ESC sequence: intermediates 0x20..=0x2F + final 0x30..=0x7E
                        while i < filtered.len() && (0x20..=0x2f).contains(&filtered[i]) {
                            normalized.push(filtered[i]);
                            i += 1;
                        }
                        if i < filtered.len() && (0x30..=0x7e).contains(&filtered[i]) {
                            normalized.push(filtered[i]);
                            i += 1;
                        }
                    } else if (0x30..=0x7e).contains(&next) {
                        // 2-byte ESC sequence (Fp/Fe/Fs)
                        normalized.push(next);
                        i += 1;
                    }
                }
                continue;
            }
            if b < 0x20 || b == 0x7f {
                normalized.push(b);
                i += 1;
                continue;
            }
            let start = i;
            let mut has_non_ascii = false;
            while i < filtered.len() && filtered[i] >= 0x20 && filtered[i] != 0x7f {
                if filtered[i] >= 0x80 {
                    has_non_ascii = true;
                }
                i += 1;
            }
            let span = &filtered[start..i];
            if !has_non_ascii {
                normalized.extend_from_slice(span);
            } else {
                let mut rest_span = span;
                while !rest_span.is_empty() {
                    match std::str::from_utf8(rest_span) {
                        Ok(s) => {
                            let nfc: String = s.nfc().collect();
                            normalized.extend_from_slice(nfc.as_bytes());
                            break;
                        }
                        Err(e) => {
                            let valid_len = e.valid_up_to();
                            if valid_len > 0 {
                                if let Ok(valid) = std::str::from_utf8(&rest_span[..valid_len]) {
                                    let nfc: String = valid.nfc().collect();
                                    normalized.extend_from_slice(nfc.as_bytes());
                                }
                            }
                            let invalid_len = e.error_len().unwrap_or(rest_span.len() - valid_len);
                            normalized.extend_from_slice(&rest_span[valid_len..valid_len + invalid_len]);
                            rest_span = &rest_span[valid_len + invalid_len..];
                        }
                    }
                }
            }
        }

        self.write_lock().process_input(&normalized)
    }
}

/// The length of the longest piece at the start of BYTES that cannot scroll with
/// ROOM rows of COLS columns below the cursor. Only what is after a sequence that
/// can move the cursor is left out for that alone.
fn still_piece_len(bytes: &[u8], room: usize, cols: usize) -> usize {
    // The text can start in the last column already.
    let Some(room) = room.checked_sub(1) else {
        return 0;
    };
    let mut line_feeds = 0;
    // A character takes at most as many columns as bytes.
    let mut columns = 0;
    let mut i = 0;
    while i < bytes.len() {
        let len = match bytes[i] {
            0x1b => {
                let len = scrolling_piece_len(&bytes[i..], 1);
                let sequence = &bytes[i..i + len];
                if repeat_sequence(sequence).is_some() {
                    break;
                }
                if !(sequence.starts_with(b"\x1b[") && sequence.ends_with(b"m")) {
                    return i + len;
                }
                len
            }
            b'\t' => {
                columns += 8;
                1
            }
            0x0a..=0x0c => {
                line_feeds += 1;
                1
            }
            b => {
                columns += usize::from(b >= 0x20);
                1
            }
        };
        if line_feeds + columns / cols.saturating_sub(1).max(1) > room {
            break;
        }
        i += len;
    }
    // Keep characters whole.
    while i < bytes.len() && i > 0 && bytes[i] & 0xc0 == 0x80 {
        i -= 1;
    }
    i
}

/// The length of the first piece of BYTES: an escape sequence, a control
/// character, or text of at most LIMIT bytes, and so columns, but at least one
/// character.
fn scrolling_piece_len(bytes: &[u8], limit: usize) -> usize {
    match bytes[0] {
        0x1b => {
            let is_csi = bytes.get(1) == Some(&b'[');
            let body = if is_csi { 2 } else { 1 };
            let is_final: fn(&u8) -> bool = if is_csi {
                |b| (0x40..=0x7e).contains(b)
            } else {
                |b| !(0x20..=0x2f).contains(b)
            };
            let rest = bytes.get(body..).unwrap_or_default();
            rest.iter()
                .position(is_final)
                .map_or(bytes.len(), |i| body + i + 1)
        }
        b if b < 0x20 => 1,
        _ => {
            let run = bytes.iter().position(|&b| b < 0x20).unwrap_or(bytes.len());
            let text = String::from_utf8_lossy(&bytes[..run]);
            if matches!(text, std::borrow::Cow::Owned(_)) {
                // Not UTF-8, or cut in the middle of a character.
                return run.min(limit);
            }
            let ends = text
                .char_indices()
                .skip(1)
                .filter(|&(_, c)| !crate::links::combines(c))
                .map(|(i, _)| i)
                .chain([run]);
            let mut len = 0;
            for end in ends {
                if len > 0 && end > limit {
                    break;
                }
                len = end;
            }
            len
        }
    }
}

/// The length and count of the REP sequence (CSI n b) at the start of BYTES.
fn repeat_sequence(bytes: &[u8]) -> Option<(usize, i64)> {
    let count = bytes.strip_prefix(b"\x1b[")?;
    let digits = count.iter().take_while(|b| b.is_ascii_digit()).count();
    if count.get(digits) != Some(&b'b') {
        return None;
    }
    let count = std::str::from_utf8(&count[..digits]).ok()?.parse::<u16>().unwrap_or(1);
    Some((digits + 3, count.max(1).into()))
}

/// The number of bytes at the end of BYTES that start a UTF-8 character without
/// finishing it.
fn partial_character_len(bytes: &[u8]) -> usize {
    let tail = bytes.iter().rev().take(3);
    let continuations = tail.take_while(|&&b| b & 0xc0 == 0x80).count();
    let needed = match bytes.iter().rev().nth(continuations) {
        Some(0xc2..=0xdf) => 2,
        Some(0xe0..=0xef) => 3,
        Some(0xf0..=0xf4) => 4,
        _ => return 0,
    };
    if continuations + 1 < needed {
        continuations + 1
    } else {
        0
    }
}
