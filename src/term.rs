#![allow(dead_code)]

use anyhow::Result;
use parking_lot::{Mutex, RwLock};
use std::sync::Arc;
use unicode_normalization::UnicodeNormalization;

use crate::backend::VtBackend;
use crate::event::{create_event_channel, SharedEventChannel, TermEvent};
use crate::images::{ImageLog, ImageOp, Layout};
use crate::osc_interceptor::RowShift;
use crate::links::{LinkSpan, Links};
use crate::osc_interceptor::{OscInterceptor, ScreenMark};
use crate::renderer::BatchRenderer;
use crate::scrollback::{RingScrollback, ScrollbackLine};

pub trait BackendExt: VtBackend {
    fn set_event_sender(&mut self, tx: crate::event::EventSender);
    fn is_invalidated(&self) -> bool;
    fn clear_invalidated(&mut self);
}

pub struct Term<B: BackendExt + Send + Sync + 'static> {
    pub backend: Arc<RwLock<B>>,
    pub scrollback: Arc<RwLock<RingScrollback>>,
    pub event_channel: SharedEventChannel,
    pending_render_events: Mutex<Vec<TermEvent>>,
    pending_protocol_events: Mutex<Vec<TermEvent>>,
    pub renderer: Mutex<BatchRenderer>,
    pub interceptor: Mutex<OscInterceptor>,
    links: Mutex<Links>,
    images: Mutex<ImageLog>,
    pub width: u16,
    pub height: u16,
}

impl<B: BackendExt + Send + Sync + 'static> Term<B> {
    pub fn new(backend: B, rows: u16, cols: u16) -> Result<Self> {
        Self::with_scrollback(backend, rows, cols, 10000)
    }

    pub fn with_scrollback(
        mut backend: B,
        rows: u16,
        cols: u16,
        max_scrollback: usize,
    ) -> Result<Self> {
        let event_channel = create_event_channel();
        backend.set_event_sender(event_channel.sender());

        let mut backend = backend;
        backend.set_max_scrollback(max_scrollback);

        let mut interceptor = OscInterceptor::new();
        interceptor.set_event_sender(event_channel.sender());
        interceptor.set_screen_size(rows, cols);

        let backend = Arc::new(RwLock::new(backend));
        let scrollback = Arc::new(RwLock::new(RingScrollback::new(max_scrollback)));

        Ok(Self {
            backend,
            scrollback,
            event_channel,
            pending_render_events: Mutex::new(Vec::new()),
            pending_protocol_events: Mutex::new(Vec::new()),
            renderer: Mutex::new(BatchRenderer::new()),
            interceptor: Mutex::new(interceptor),
            links: Mutex::new(Links::default()),
            images: Mutex::new(ImageLog::default()),
            width: cols,
            height: rows,
        })
    }

    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
        let layout = (cols != self.width && self.interceptor.lock().tracks_images())
            .then(|| self.layout(self.width))
            .flatten();
        self.backend.write().resize(rows, cols)?;
        if let Some(old) = layout {
            self.log_reflow(&old, cols);
        }
        let mut interceptor = self.interceptor.lock();
        interceptor.set_screen_size(rows, cols);
        if interceptor.scroll_region().margins.is_some() {
            crate::backend::reset_margins(&mut *self.backend.write())?;
            interceptor.forget_margins();
        }
        drop(interceptor);
        self.links.lock().clear();
        self.width = cols;
        self.height = rows;
        Ok(())
    }

    pub fn write_input(&self, mut data: &[u8]) -> Result<()> {
        // If an OSC sequence (such as a split OSC 1337 ClearScrollback) is already
        // in progress from the previous chunk, flush up to and including its BEL/ST
        // terminator first so clear_scrollback() executes BEFORE any subsequent text.
        if !data.is_empty() {
            let (in_osc, in_osc_esc, in_csi, in_escape) = {
                let guard = self.interceptor.lock();
                (
                    guard.is_in_osc(),
                    guard.is_in_osc_escape(),
                    guard.is_in_csi(),
                    guard.is_in_escape(),
                )
            };
            if in_osc {
                let term_end = if in_osc_esc
                    && matches!(data.first(), Some(&b'\\' | &0x07 | &0x9c))
                {
                    Some(1)
                } else {
                    let bel_pos = memchr::memchr(0x07, data).map(|i| i + 1);
                    let c1_st_pos = memchr::memchr(0x9c, data).map(|i| i + 1);
                    let st_pos = memchr::memmem::find(data, b"\x1b\\").map(|i| i + 2);
                    [bel_pos, c1_st_pos, st_pos].into_iter().flatten().min()
                };
                if let Some(end) = term_end {
                    self.write_input_chunk(&data[..end])?;
                    data = &data[end..];
                    if data.is_empty() {
                        return Ok(());
                    }
                }
            } else if in_csi {
                // Flush an in-progress split CSI (e.g., `\x1b[3` + `J...`) at its final
                // byte so any triggered clear_scrollback() runs BEFORE trailing text.
                if let Some(idx) = data
                    .iter()
                    .position(|&b| (0x40..=0x7E).contains(&b) || b == 0x1B || b == 0x18 || b == 0x1A)
                {
                    let end = if data[idx] == 0x1B { idx } else { idx + 1 };
                    if end > 0 {
                        self.write_input_chunk(&data[..end])?;
                        data = &data[end..];
                        if data.is_empty() {
                            return Ok(());
                        }
                    }
                }
            } else if in_escape {
                // Flush a split ESC + `]...(BEL/ST)` or ESC + `[...<final>` at its
                // terminator so split `CSI 3 J` / `OSC 1337;ClearScrollback` clears
                // BEFORE any trailing lines in this chunk.
                if data.starts_with(b"]") {
                    let tail = &data[1..];
                    let bel_pos = memchr::memchr(0x07, tail).map(|i| 1 + i + 1);
                    let c1_st_pos = memchr::memchr(0x9c, tail).map(|i| 1 + i + 1);
                    let st_pos = memchr::memmem::find(tail, b"\x1b\\").map(|i| 1 + i + 2);
                    if let Some(end) = [bel_pos, c1_st_pos, st_pos].into_iter().flatten().min() {
                        self.write_input_chunk(&data[..end])?;
                        data = &data[end..];
                        if data.is_empty() {
                            return Ok(());
                        }
                    }
                } else if data.starts_with(b"[") {
                    let tail = &data[1..];
                    if let Some(idx) = tail
                        .iter()
                        .position(|&b| (0x40..=0x7E).contains(&b) || b == 0x1B || b == 0x18 || b == 0x1A)
                    {
                        let end = if tail[idx] == 0x1B { 1 + idx } else { 1 + idx + 1 };
                        self.write_input_chunk(&data[..end])?;
                        data = &data[end..];
                        if data.is_empty() {
                            return Ok(());
                        }
                    }
                }
            }
        }
        // Split around CSI 3 J (`\x1b[3J`, `\x1b[03J`, ...) and OSC 1337 ClearScrollback
        // (`\x1b]1337;ClearScrollback\x07` / `\x1b\\`) so lines emitted BEFORE
        // the clear are processed first, backend + shared scrollback are cleared
        // at the exact stream boundary, and lines emitted AFTER are preserved.
        const OSC_1337_CLEAR: &[u8] = b"\x1b]1337;ClearScrollback";
        if data.len() >= 4 {
            let mut rest = data;
            let mut found_split = false;
            loop {
                let p_csi = crate::osc_interceptor::find_csi_3j(rest);
                let p_osc = memchr::memmem::find(rest, OSC_1337_CLEAR);
                let next_hit = match (p_csi, p_osc) {
                    (Some((a, a_end)), Some(b)) => {
                        if a <= b {
                            Some((a, Some(a_end)))
                        } else {
                            Some((b, None))
                        }
                    }
                    (Some((a, a_end)), None) => Some((a, Some(a_end))),
                    (None, Some(b)) => Some((b, None)),
                    (None, None) => None,
                };
                let Some((pos, csi_end)) = next_hit else {
                    break;
                };
                let mut clear_end = if let Some(end) = csi_end {
                    end
                } else {
                    let after_prefix = pos + OSC_1337_CLEAR.len();
                    let tail = &rest[after_prefix..];
                    if tail.starts_with(b"\x07") || tail.starts_with(b"\x9c") {
                        after_prefix + 1
                    } else if tail.starts_with(b"\x1b\\") {
                        after_prefix + 2
                    } else if tail.is_empty() || tail == b"\x1b" {
                        // Incomplete OSC 1337 prefix at chunk end: let stateful
                        // OscInterceptor buffer it until the terminator arrives.
                        // Break BEFORE writing `before` so `before` is not duplicated.
                        break;
                    } else {
                        // Non-terminated prefix (e.g. `ClearScrollback=1` or literal text):
                        // flush through the prefix and keep scanning for later CSI 3 J / OSC clears.
                        found_split = true;
                        self.write_input_chunk(&rest[..after_prefix])?;
                        rest = &rest[after_prefix..];
                        continue;
                    }
                };
                found_split = true;
                let before = &rest[..pos];
                if !before.is_empty() {
                    self.write_input_chunk(before)?;
                }
                // Only clear scrollback when the interceptor is in Ground state;
                // if `\x1b[3J` or `\x1b]1337;ClearScrollback` appeared inside an
                // OSC/APC/DCS payload (e.g., window title), feed it as payload bytes
                // without wiping scrollback.
                if !self.interceptor.lock().is_in_ground() {
                    self.write_input_chunk(&rest[pos..clear_end])?;
                    rest = &rest[clear_end..];
                    continue;
                }
                // Include any immediately following ED 2 (`\x1b[2J`) / CUP home (`\x1b[H`)
                // in the clear sequence before clearing backend scrollback so terminals
                // that scroll the old visible screen on ED 2 do not re-populate history.
                loop {
                    let tail = &rest[clear_end..];
                    if tail.starts_with(b"\x1b[2J") {
                        clear_end += 4;
                    } else if tail.starts_with(b"\x1b[H") {
                        clear_end += 3;
                    } else if tail.starts_with(b"\x1b[1;1H") {
                        clear_end += 6;
                    } else {
                        break;
                    }
                }
                self.write_input_chunk(&rest[pos..clear_end])?;
                self.backend.write().clear_scrollback();
                self.event_channel
                    .sender()
                    .send(crate::event::TermEvent::ScrollbackClear);
                rest = &rest[clear_end..];
            }
            if found_split {
                if !rest.is_empty() {
                    self.write_input_chunk(rest)?;
                }
                return Ok(());
            }
        }
        self.write_input_chunk(data)
    }

    fn write_input_chunk(&self, data: &[u8]) -> Result<()> {
        let (filtered, marks, osc_cleared) = {
            let mut interceptor = self.interceptor.lock();
            let region = interceptor.scroll_region();
            let filtered = interceptor.process(data);
            let marks = interceptor.take_screen_marks();
            let cleared = interceptor.take_clear_scrollback_seen();
            let insert_mode = interceptor.take_insert_mode_used();
            drop(interceptor);
            self.links.lock().set_insert_mode(insert_mode);
            self.images.lock().region = region;
            (filtered, marks, cleared)
        };
        let mut start = 0;
        for (offset, mark) in marks {
            self.feed_text(&filtered[start..offset])?;
            start = offset;
            crate::backend::apply_screen_mark(&mut *self.backend.write(), &mark)?;
            self.track_image_mark(&mark);
            self.track_link_mark(mark);
        }
        self.feed_text(&filtered[start..])?;
        // Only now: marks later in this write may belong to a new link.
        let scrolled = self.event_channel.sender().scrolled_lines();
        if self.links.lock().idle(scrolled) {
            self.interceptor.lock().stop_tracking_links();
        }
        if osc_cleared {
            self.backend.write().clear_scrollback();
        }
        Ok(())
    }

    /// The layout of the main screen and its history in COLS columns, if it is
    /// shown and a new width can change it.
    fn layout(&self, cols: u16) -> Option<Layout> {
        let backend = self.backend.read();
        if backend.is_alt_screen() || !backend.reflows() {
            return None;
        }
        let sender = self.event_channel.sender();
        let rows = backend.get_rows();
        let mut wrapped = sender.wrapped_lines();
        wrapped.extend((0..rows).map(|row| backend.is_row_wrapped(row)));
        Some(Layout {
            wrapped,
            last_line: sender.scrolled_lines() + rows as i64 - 1,
            cols: cols.into(),
        })
    }

    /// Log how the lines moved from the layout OLD to the one in COLS columns.
    fn log_reflow(&self, old: &Layout, cols: u16) {
        if let Some(new) = self.layout(cols) {
            let moves = old.moves_to(&new);
            if !moves.is_empty() {
                self.images.lock().push(ImageOp::Reflow(moves));
            }
        }
    }

    /// Follow what a resize does to the main screen while it is not shown.
    fn track_screen_switch(&self, mark: &ScreenMark) {
        if *mark == ScreenMark::ScreenSwitching {
            if let Some(layout) = self.layout(self.width) {
                self.images.lock().hidden = Some(layout);
            }
        } else if !self.backend.read().is_alt_screen() {
            let hidden = self.images.lock().hidden.take();
            // The text can be wrapped differently even in the width it had before.
            if let Some(old) = hidden {
                self.log_reflow(&old, self.width);
            }
        }
    }

    /// Log which rows moved in the sequence before `ScreenMark::RowsShifted`.
    fn log_row_shift(&self, backend: &dyn VtBackend) {
        let Some((shift, region, cursor_row, scrolled)) = self.images.lock().shifting.take() else {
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
        let saved = self.event_channel.sender().scrolled_lines() - scrolled;
        let (by, below, base) = if alt {
            (by, 0, 0)
        } else {
            // The rows below the region stay on the screen, one line later for
            // each saved row.
            (by + saved, saved, scrolled)
        };
        let mut images = self.images.lock();
        // An image that moves past the last row is gone, but not one below the region.
        for (first, last, by) in [(bottom, rows + below, below), (first, bottom, by)] {
            if by != 0 && first < last {
                images.push(ImageOp::Move {
                    first: base + first,
                    last: base + last,
                    by,
                    alt,
                });
            }
        }
    }

    /// Log where MARK, which was just reached in the stream, affects images.
    fn track_image_mark(&self, mark: &ScreenMark) {
        if let ScreenMark::MarginsChanged(region) = mark {
            self.images.lock().region = *region;
            return;
        }
        if matches!(mark, ScreenMark::ScreenSwitching | ScreenMark::ScreenSwitched) {
            self.track_screen_switch(mark);
            return;
        }
        if !matches!(
            mark,
            ScreenMark::ImagePlaced
                | ScreenMark::ImagesErased { .. }
                | ScreenMark::RowsShifting { .. }
                | ScreenMark::RowsShifted
        ) {
            return;
        }
        let backend = self.backend.read();
        if let ScreenMark::RowsShifting { shift, region } = mark {
            let scrolled = self.event_channel.sender().scrolled_lines();
            let cursor_row = backend.get_cursor().row.into();
            self.images.lock().shifting = Some((*shift, *region, cursor_row, scrolled));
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
            self.event_channel.sender().scrolled_lines()
        };
        let cursor = backend.get_cursor();
        let line = top + cursor.row as i64;
        self.images.lock().push(match mark {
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

    /// The wrapped buffer lines in FIRST..=LAST, each with the number of spaces
    /// that its text ends with.
    pub fn wrapped_lines(&self, first: i64, last: i64) -> Vec<(i64, i64)> {
        let scrollback = self.scrollback.read();
        self.renderer.lock().wrapped_lines(&scrollback, first, last)
    }

    /// The buffer line of line 0, the last buffer line, that of the first screen
    /// row, whether the alternate screen is active, and the image operations since the last call. `None`
    /// if there are none, unless images are SHOWN.
    pub fn image_ops(&self, shown: bool) -> Option<(i64, i64, i64, bool, Vec<ImageOp>)> {
        let ops = self.images.lock().take();
        if ops.is_empty() && !shown {
            return None;
        }
        let screen_start = self.renderer.lock().screen_start_line();
        let backend = self.backend.read();
        Some((
            screen_start - self.event_channel.sender().scrolled_lines(),
            screen_start + backend.get_rows() as i64 - 1,
            screen_start,
            backend.is_alt_screen(),
            ops,
        ))
    }

    /// Update the links for MARK, which was just reached in the stream.
    fn track_link_mark(&self, mark: ScreenMark) {
        let backend = self.backend.read();
        let scrolled = self.event_channel.sender().scrolled_lines();
        let mut links = self.links.lock();
        if backend.is_alt_screen() {
            // Main screen links wait. Full screen programs move rows in ways
            // that cannot be followed, so their links are not shown.
            links.cancel();
            return;
        }
        match mark {
            ScreenMark::HyperlinkStart(link) => {
                // Without scrollback or with margins, scrolling is not reported.
                let followed = self.scrollback.read().capacity() > 0
                    && self.interceptor.lock().scroll_region().margins.is_none();
                if followed {
                    links.start(&*backend, scrolled, link.uri);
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
            | ScreenMark::ImagePlaced
            | ScreenMark::ImagesErased { .. }
            | ScreenMark::RowsShifting { .. }
            | ScreenMark::RowsShifted
            | ScreenMark::ScreenSwitching
            | ScreenMark::ScreenSwitched
            | ScreenMark::MarginsChanged(_) => {}
        }
    }

    /// Feed output between two marks to the backend.
    fn feed_text(&self, bytes: &[u8]) -> Result<()> {
        let scrolls_images = {
            let alt = self.backend.read().is_alt_screen();
            let images = self.images.lock();
            if alt {
                images.alt_images()
            } else {
                images.region.margins.is_some()
            }
        };
        // Links are not followed on such screens.
        if scrolls_images && self.interceptor.lock().tracks_images() {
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
            let sender = self.event_channel.sender();
            let scrolled = sender.scrolled_lines();
            let (before, cols, rows) = {
                let backend = self.backend.read();
                (backend.get_cursor(), backend.get_cols(), backend.get_rows())
            };
            let bottom = match self.images.lock().region.margins {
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
            let len = scrolling_piece_len(rest, (cols as usize).saturating_sub(2).max(1));
            let (piece, tail) = rest.split_at(len);
            rest = tail;
            self.feed_backend(piece)?;

            let backend = self.backend.read();
            let after = backend.get_cursor();
            let line_feed = matches!(piece[0], 0x0a..=0x0c);
            // Text that is shorter than the row ends further left only after a wrap.
            let wrapped = piece[0] >= 0x20 && after.row == before.row && after.col < before.col;
            if line_feed || wrapped {
                let mut images = self.images.lock();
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
        let backend = self.backend.read();
        let scrolled = self.event_channel.sender().scrolled_lines();
        f(&mut self.links.lock(), &*backend, scrolled)
    }

    /// The buffer line (1-based) of the first screen row and the links to show
    /// after a redraw as (buffer line, span, shown in the scrollback before). `None` when nothing changes.
    pub fn visible_links(&self, all: bool) -> Option<(i64, Vec<(i64, LinkSpan, bool)>)> {
        if self.backend.read().is_alt_screen() {
            return None;
        }
        let screen_start = self.renderer.lock().screen_start_line();
        let scrolled = self.event_channel.sender().scrolled_lines();
        let origin = screen_start - scrolled;
        let spans = self.links.lock().collect(scrolled, 1 - origin, all)?;
        let spans = spans.into_iter().map(|(s, settled)| (origin + s.line, s, settled)).collect();
        Some((screen_start, spans))
    }

    /// Feed intercepted output to the backend, NFC-normalizing its text.
    fn feed_backend(&self, filtered: &[u8]) -> Result<()> {
        if filtered.is_empty() {
            return Ok(());
        }
        // Fast-path: pure ASCII / escape sequences need no NFC normalization or allocation.
        if filtered.is_ascii() {
            return self.backend.write().process_input(filtered);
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

        self.backend.write().process_input(&normalized)
    }

    pub fn read_output(&self, buf: &mut [u8]) -> usize {
        self.backend.write().output_read(buf)
    }

    /// Partition newly arrived channel events into render vs protocol queues so
    /// `poll_events` and `redraw` never destroy each other's events.
    /// Coalesces redundant high-frequency events (Bell, WindowTitleChanged,
    /// DirectoryChanged, CursorShapeChanged, Damage) and enforces a hard cap on
    /// queued protocol events to prevent event-flood freezes or OOM.
    fn partition_channel_events(&self) {
        const MAX_PENDING_PROTOCOL_EVENTS: usize = 1024;
        const MAX_PENDING_RENDER_EVENTS: usize = 4096;

        let raw = self.event_channel.drain();
        if raw.is_empty() {
            return;
        }
        const MAX_PENDING_RENDER_SCROLLBACK_LINES: usize = 16_384;
        let mut render_q = self.pending_render_events.lock();
        let mut proto_q = self.pending_protocol_events.lock();
        let mut has_bell = proto_q.iter().any(|e| matches!(e, TermEvent::Bell));
        let mut pending_batch: Vec<crate::scrollback::ScrollbackLine> = Vec::new();
        let mut queued_sb_lines: usize = render_q
            .iter()
            .map(|e| match e {
                TermEvent::ScrollbackPushBatch(v) => v.len(),
                TermEvent::ScrollbackPush(_) => 1,
                _ => 0,
            })
            .sum();

        let flush_batch = |batch: &mut Vec<crate::scrollback::ScrollbackLine>,
                           q: &mut Vec<TermEvent>,
                           sb_lines: &mut usize| {
            if !batch.is_empty() {
                if batch.len() > MAX_PENDING_RENDER_SCROLLBACK_LINES {
                    let drop_n = batch.len() - MAX_PENDING_RENDER_SCROLLBACK_LINES;
                    batch.drain(..drop_n);
                }
                // Evict oldest queued scrollback lines first so newest output is never dropped (H4).
                let mut overflow = (*sb_lines)
                    .saturating_add(batch.len())
                    .saturating_sub(MAX_PENDING_RENDER_SCROLLBACK_LINES);
                if overflow > 0 {
                    for ev in q.iter_mut() {
                        if overflow == 0 {
                            break;
                        }
                        if let TermEvent::ScrollbackPushBatch(existing) = ev {
                            let take = overflow.min(existing.len());
                            existing.drain(..take);
                            *sb_lines = sb_lines.saturating_sub(take);
                            overflow -= take;
                        }
                    }
                    q.retain(|ev| !matches!(ev, TermEvent::ScrollbackPushBatch(v) if v.is_empty()));
                }
                // Merge into trailing ScrollbackPushBatch if present so q.len() stays bounded too.
                if let Some(TermEvent::ScrollbackPushBatch(last_batch)) = q.last_mut() {
                    *sb_lines = sb_lines.saturating_add(batch.len());
                    last_batch.append(batch);
                } else if q.len() < MAX_PENDING_RENDER_EVENTS {
                    *sb_lines = sb_lines.saturating_add(batch.len());
                    q.push(TermEvent::ScrollbackPushBatch(std::mem::take(batch)));
                } else {
                    batch.clear();
                }
            }
        };

        for ev in raw {
            match ev {
                TermEvent::Damage { .. } => {
                    // Coalesce consecutive Damage events so flood bursts don't bloat render_q
                    if !matches!(render_q.last(), Some(TermEvent::Damage { .. }))
                        && render_q.len() < MAX_PENDING_RENDER_EVENTS
                    {
                        render_q.push(ev);
                    }
                }
                TermEvent::ScrollbackPush(line) => {
                    if pending_batch.len() >= MAX_PENDING_RENDER_SCROLLBACK_LINES {
                        pending_batch.remove(0);
                    }
                    pending_batch.push(line);
                }
                TermEvent::ScrollbackPushBatch(mut lines) => {
                    pending_batch.append(&mut lines);
                    if pending_batch.len() > MAX_PENDING_RENDER_SCROLLBACK_LINES {
                        let drop_n = pending_batch.len() - MAX_PENDING_RENDER_SCROLLBACK_LINES;
                        pending_batch.drain(..drop_n);
                    }
                }
                // Control events coalesce cleanly so render_q stays bounded even under
                // repeated sync-output or control bursts (R23-H01).
                TermEvent::ScrollbackClear => {
                    pending_batch.clear();
                    render_q.retain(|e| {
                        !matches!(
                            e,
                            TermEvent::ScrollbackPush(_)
                                | TermEvent::ScrollbackPushBatch(_)
                                | TermEvent::ScrollbackPop(_)
                                | TermEvent::ScrollbackClear
                        )
                    });
                    queued_sb_lines = 0;
                    render_q.push(TermEvent::ScrollbackClear);
                }
                TermEvent::ScrollbackPop(mut count) => {
                    while count > 0 && pending_batch.pop().is_some() {
                        count -= 1;
                    }
                    if let Some(TermEvent::ScrollbackPushBatch(v)) = render_q.last_mut() {
                        while count > 0 && v.pop().is_some() {
                            queued_sb_lines = queued_sb_lines.saturating_sub(1);
                            count -= 1;
                        }
                        if v.is_empty() {
                            render_q.pop();
                        }
                    }
                    if count == 0 {
                        continue;
                    }
                    if let Some(TermEvent::ScrollbackPop(queued)) = render_q.last_mut() {
                        *queued += count;
                    } else if render_q.len() < MAX_PENDING_RENDER_EVENTS {
                        render_q.push(TermEvent::ScrollbackPop(count));
                    }
                }
                TermEvent::AltScreenChanged(is_alt) => {
                    flush_batch(&mut pending_batch, &mut render_q, &mut queued_sb_lines);
                    if matches!(render_q.last(), Some(TermEvent::AltScreenChanged(_))) {
                        *render_q.last_mut().unwrap() = TermEvent::AltScreenChanged(is_alt);
                    } else if render_q.len() < MAX_PENDING_RENDER_EVENTS {
                        render_q.push(TermEvent::AltScreenChanged(is_alt));
                    }
                }
                TermEvent::Bell => {
                    if !has_bell && proto_q.len() < MAX_PENDING_PROTOCOL_EVENTS {
                        has_bell = true;
                        proto_q.push(ev);
                    }
                }
                TermEvent::WindowTitleChanged(_) => {
                    if matches!(proto_q.last(), Some(TermEvent::WindowTitleChanged(_))) {
                        *proto_q.last_mut().unwrap() = ev;
                    } else if proto_q.len() < MAX_PENDING_PROTOCOL_EVENTS {
                        proto_q.push(ev);
                    }
                }
                TermEvent::DirectoryChanged(_) => {
                    if matches!(proto_q.last(), Some(TermEvent::DirectoryChanged(_))) {
                        *proto_q.last_mut().unwrap() = ev;
                    } else if proto_q.len() < MAX_PENDING_PROTOCOL_EVENTS {
                        proto_q.push(ev);
                    }
                }
                TermEvent::CursorShapeChanged(_) => {
                    if matches!(proto_q.last(), Some(TermEvent::CursorShapeChanged(_))) {
                        *proto_q.last_mut().unwrap() = ev;
                    } else if proto_q.len() < MAX_PENDING_PROTOCOL_EVENTS {
                        proto_q.push(ev);
                    }
                }
                other => {
                    if proto_q.len() < MAX_PENDING_PROTOCOL_EVENTS {
                        proto_q.push(other);
                    } else {
                        other.cleanup_owned_temp_file();
                    }
                }
            }
        }
        flush_batch(&mut pending_batch, &mut render_q, &mut queued_sb_lines);
    }

    pub fn drain_render_events(&self) -> Vec<TermEvent> {
        self.partition_channel_events();
        std::mem::take(&mut *self.pending_render_events.lock())
    }

    pub fn drain_protocol_events(&self) -> Vec<TermEvent> {
        self.partition_channel_events();
        std::mem::take(&mut *self.pending_protocol_events.lock())
    }

    pub fn drain_events(&self) -> Vec<TermEvent> {
        self.partition_channel_events();
        let mut all = std::mem::take(&mut *self.pending_render_events.lock());
        all.extend(std::mem::take(&mut *self.pending_protocol_events.lock()));
        all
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

impl<B: BackendExt + Send + Sync + 'static> Drop for Term<B> {
    fn drop(&mut self) {
        for ev in self.pending_protocol_events.lock().drain(..) {
            ev.cleanup_owned_temp_file();
        }
    }
}

impl<B: BackendExt + Send + Sync + 'static> Term<B> {

    pub fn has_pending_events(&self) -> bool {
        self.event_channel.has_pending()
            || !self.pending_render_events.lock().is_empty()
            || !self.pending_protocol_events.lock().is_empty()
    }

    pub fn push_scrollback(&self, line: ScrollbackLine) {
        self.scrollback.write().push(line);
    }

    pub fn scrollback_len(&self) -> usize {
        self.scrollback.read().len()
    }

    pub fn get_scrollback_line(&self, index: usize) -> Option<ScrollbackLine> {
        self.scrollback.read().get_line(index)
    }

    pub fn get_scrollback_lines_batch(&self, start: usize, end: usize) -> Vec<ScrollbackLine> {
        let guard = self.scrollback.read();
        (start..end).filter_map(|i| guard.get_line(i)).collect()
    }

    pub fn clear_scrollback(&self) {
        self.backend.write().clear_scrollback();
        self.scrollback.write().clear();
    }

    pub fn pop_scrollback(&self) -> Option<ScrollbackLine> {
        self.scrollback.write().pop()
    }

    pub fn mouse_mode(&self) -> crate::osc_interceptor::MouseMode {
        self.interceptor.lock().mouse_mode().clone()
    }

    pub fn kitty_keyboard_flags(&self) -> crate::osc_interceptor::KittyKeyboardFlags {
        self.interceptor.lock().kitty_keyboard_flags().clone()
    }

    pub fn encode_mouse_event(&self, event: &crate::osc_interceptor::MouseEvent) -> Vec<u8> {
        self.interceptor.lock().encode_mouse_event(event)
    }

    pub fn encode_mouse_event_px(
        &self,
        event: &crate::osc_interceptor::MouseEvent,
        pixel_xy: Option<(u32, u32)>,
    ) -> Vec<u8> {
        self.interceptor.lock().encode_mouse_event_px(event, pixel_xy)
    }

    pub fn set_mouse_mode(&self, mode: u16, enabled: bool) {
        self.interceptor.lock().set_mouse_mode(mode, enabled);
    }

    pub fn is_sync_output_active(&self) -> bool {
        self.interceptor.lock().is_sync_output_active()
    }
}

use crate::backend::libvterm::LibvtermBackend;

impl BackendExt for LibvtermBackend {
    fn set_event_sender(&mut self, tx: crate::event::EventSender) {
        LibvtermBackend::set_event_sender(self, tx);
    }

    fn is_invalidated(&self) -> bool {
        LibvtermBackend::is_invalidated(self)
    }

    fn clear_invalidated(&mut self) {
        LibvtermBackend::clear_invalidated(self);
    }
}

#[cfg(feature = "backend-ghostty")]
use crate::backend::ghostty::GhosttyBackend;

#[cfg(feature = "backend-ghostty")]
impl BackendExt for GhosttyBackend {
    fn set_event_sender(&mut self, tx: crate::event::EventSender) {
        GhosttyBackend::set_event_sender(self, tx);
    }

    fn is_invalidated(&self) -> bool {
        GhosttyBackend::is_invalidated(self)
    }

    fn clear_invalidated(&mut self) {
        GhosttyBackend::clear_invalidated(self);
    }
}

#[cfg(feature = "backend-wezterm")]
use crate::backend::wezterm::WeztermBackend;

#[cfg(feature = "backend-wezterm")]
impl BackendExt for WeztermBackend {
    fn set_event_sender(&mut self, tx: crate::event::EventSender) {
        WeztermBackend::set_event_sender(self, tx);
    }

    fn is_invalidated(&self) -> bool {
        WeztermBackend::is_invalidated(self)
    }

    fn clear_invalidated(&mut self) {
        WeztermBackend::clear_invalidated(self);
    }
}

#[cfg(feature = "backend-libvtermrs")]
use crate::backend::libvtermrs::LibvtermrsBackend;

#[cfg(feature = "backend-libvtermrs")]
impl BackendExt for LibvtermrsBackend {
    fn set_event_sender(&mut self, tx: crate::event::EventSender) {
        LibvtermrsBackend::set_event_sender(self, tx);
    }

    fn is_invalidated(&self) -> bool {
        LibvtermrsBackend::is_invalidated(self)
    }

    fn clear_invalidated(&mut self) {
        LibvtermrsBackend::clear_invalidated(self);
    }
}

#[cfg(feature = "backend-alacritty")]
use crate::backend::alacritty::AlacrittyBackend;

#[cfg(feature = "backend-alacritty")]
impl BackendExt for AlacrittyBackend {
    fn set_event_sender(&mut self, tx: crate::event::EventSender) {
        AlacrittyBackend::set_event_sender(self, tx);
    }

    fn is_invalidated(&self) -> bool {
        AlacrittyBackend::is_invalidated(self)
    }

    fn clear_invalidated(&mut self) {
        AlacrittyBackend::clear_invalidated(self);
    }
}

fn normalize_input_to_nfc(data: &[u8]) -> Vec<u8> {
    let Ok(text) = std::str::from_utf8(data) else {
        return data.to_vec();
    };

    let mut result = Vec::with_capacity(data.len());
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // Escape sequence starts
            result.push(b'\x1b');
            // We need to collect the rest of the escape sequence without normalization
            while let Some(&next_c) = chars.peek() {
                if next_c.is_ascii_alphabetic() || next_c == '\\' || next_c == '\x07' {
                    result.extend(chars.next().unwrap().to_string().as_bytes());
                    break;
                }
                result.extend(chars.next().unwrap().to_string().as_bytes());
            }
        } else {
            // Normal text - collect until next escape and normalize
            let mut chunk = String::new();
            chunk.push(c);
            while let Some(&next_c) = chars.peek() {
                if next_c == '\x1b' {
                    break;
                }
                chunk.push(chars.next().unwrap());
            }
            let normalized: String = chunk.nfc().collect();
            result.extend_from_slice(normalized.as_bytes());
        }
    }

    result
}

fn find_escape_sequence_end(bytes: &[u8], start: usize) -> usize {
    if start >= bytes.len() || bytes[start] != 0x1b {
        return start;
    }

    let mut i = start + 1;
    if i >= bytes.len() {
        return i;
    }

    match bytes[i] {
        b'[' => {
            i += 1;
            while i < bytes.len() {
                let b = bytes[i];
                i += 1;
                if (0x40..=0x7e).contains(&b) {
                    break;
                }
            }
        }
        b']' => {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == 0x07 {
                    i += 1;
                    break;
                }
                if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                    i += 2;
                    break;
                }
                i += 1;
            }
        }
        b'P' | b'X' | b'^' | b'_' => {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                    i += 2;
                    break;
                }
                i += 1;
            }
        }
        0x20..=0x2f => {
            i += 1;
            while i < bytes.len() && (0x20..=0x2f).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() && (0x30..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
        }
        _ => {
            i += 1;
        }
    }

    i
}

fn find_next_escape_or_end(bytes: &[u8], start: usize) -> usize {
    for i in start..bytes.len() {
        if bytes[i] == 0x1b {
            return i;
        }
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_normalization::UnicodeNormalization;

    #[test]
    fn test_nfc_normalization_plain_text() {
        // NFD Korean "가" = U+1100 (ᄀ) + U+1161 (ᅡ) -> NFC "가" = U+AC00
        // Create NFD manually: 3 bytes for ᄀ + 3 bytes for ᅡ = 6 bytes
        let nfd: String = "가".nfd().collect();
        let nfd_bytes = nfd.as_bytes();

        assert_eq!(nfd_bytes.len(), 6, "NFD input should be 6 bytes");
        assert_eq!(nfd.chars().count(), 2, "NFD should have 2 codepoints");

        let result = normalize_input_to_nfc(nfd_bytes);
        let result_str = std::str::from_utf8(&result).unwrap();

        assert_eq!(result.len(), 3, "NFC output should be 3 bytes");
        assert_eq!(result_str.chars().count(), 1, "NFC should be single char");
    }

    #[test]
    fn test_nfc_normalization_with_escape_sequences() {
        // ESC[32m + NFD "가" + ESC[0m
        let nfd_korean: String = "가".nfd().collect();
        let mut input = Vec::new();
        input.extend_from_slice(b"\x1b[32m");
        input.extend_from_slice(nfd_korean.as_bytes());
        input.extend_from_slice(b"\x1b[0m");

        let result = normalize_input_to_nfc(&input);

        assert!(result.starts_with(b"\x1b[32m"));
        assert!(result.ends_with(b"\x1b[0m"));

        let text_start = 5;
        let text_end = result.len() - 4;
        let text = std::str::from_utf8(&result[text_start..text_end]).unwrap();
        assert_eq!(text.chars().count(), 1, "Korean should be single NFC char");
    }

    #[test]
    fn test_nfc_normalization_preserves_ascii() {
        let input = b"Hello, World!";
        let result = normalize_input_to_nfc(input);
        assert_eq!(result, input.to_vec());
    }

    #[test]
    fn test_nfc_normalization_preserves_osc_sequences() {
        let input = b"\x1b]7;file:///path/to/dir\x07";
        let result = normalize_input_to_nfc(input);
        assert_eq!(result, input.to_vec());
    }

    #[test]
    fn test_nfc_normalization_complex_filename() {
        let nfd_filename: String = "한글파일.txt".nfd().collect();
        let mut input = Vec::new();
        input.extend_from_slice(b"-rw-r--r--  1 user  staff  1234 Jan 18 ");
        input.extend_from_slice(nfd_filename.as_bytes());
        input.extend_from_slice(b"\n");

        let result = normalize_input_to_nfc(&input);
        let result_str = std::str::from_utf8(&result).unwrap();

        assert!(result.len() < input.len(), "NFC should be shorter than NFD");
        assert!(result_str.contains("한글파일.txt"));
    }

    #[cfg(feature = "backend-wezterm")]
    #[test]
    fn test_v0158_csi_03j_splits_stream_boundary_and_preserves_new_lines() {
        use crate::backend::wezterm::WeztermBackend;
        let backend = WeztermBackend::new(4, 40).expect("backend");
        let term = Term::with_scrollback(backend, 4, 40, 100).expect("term");
        let payload = b"old1\r\nold2\r\nold3\r\nold4\r\nold5\r\n\x1b[03Jnew1\r\nnew2\r\nnew3\r\nnew4\r\nnew5\r\n";
        term.write_input(payload).expect("write_input");
        let events = term.drain_events();
        let clear_idx = events
            .iter()
            .rposition(|e| matches!(e, crate::event::TermEvent::ScrollbackClear))
            .expect("expected ScrollbackClear event");
        let mut after_clear_text = String::new();
        for ev in &events[clear_idx + 1..] {
            match ev {
                crate::event::TermEvent::ScrollbackPush(line) => {
                    for c in &line.cells {
                        after_clear_text.push(c.chars[0]);
                    }
                    after_clear_text.push('\n');
                }
                crate::event::TermEvent::ScrollbackPushBatch(lines) => {
                    for line in lines {
                        for c in &line.cells {
                            after_clear_text.push(c.chars[0]);
                        }
                        after_clear_text.push('\n');
                    }
                }
                _ => {}
            }
        }
        assert!(
            !after_clear_text.contains("old1"),
            "old lines before CSI 03 J must not appear after ScrollbackClear: {:?}",
            after_clear_text
        );
        assert!(
            after_clear_text.contains("new1"),
            "new lines after CSI 03 J must be preserved after ScrollbackClear: {:?}",
            after_clear_text
        );
    }
}
