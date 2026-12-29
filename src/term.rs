#![allow(dead_code)]

use anyhow::Result;
use parking_lot::{Mutex, RwLock};
use std::sync::Arc;
use unicode_normalization::UnicodeNormalization;

use crate::backend::VtBackend;
use crate::event::{create_event_channel, SharedEventChannel, TermEvent};
use crate::images::ImageOp;
use crate::links::LinkSpan;
use crate::osc_interceptor::OscInterceptor;
use crate::renderer::BatchRenderer;
use crate::scrollback::{RingScrollback, ScrollbackLine};
use crate::tracker::{Feeder, Tracker};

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
    tracker: Tracker,
    shown_prompts: Mutex<Vec<(i64, u16)>>,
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
        event_channel.set_scrollback_limit(max_scrollback);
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
            tracker: Tracker::default(),
            shown_prompts: Mutex::default(),
            width: cols,
            height: rows,
        })
    }

    fn feeder(&self) -> Feeder<'_, B> {
        Feeder {
            tracker: &self.tracker,
            backend: &self.backend,
            interceptor: &self.interceptor,
            sender: self.event_channel.sender(),
            keeps_history: self.scrollback.read().capacity() > 0,
            cols: self.width,
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
        self.feeder().resize(rows, cols)?;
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
                    self.feeder().write(&data[..end])?;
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
                        self.feeder().write(&data[..end])?;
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
                        self.feeder().write(&data[..end])?;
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
                        self.feeder().write(&data[..end])?;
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
                        self.feeder().write(&rest[..after_prefix])?;
                        rest = &rest[after_prefix..];
                        continue;
                    }
                };
                found_split = true;
                let before = &rest[..pos];
                if !before.is_empty() {
                    self.feeder().write(before)?;
                }
                // Only clear scrollback when the interceptor is in Ground state;
                // if `\x1b[3J` or `\x1b]1337;ClearScrollback` appeared inside an
                // OSC/APC/DCS payload (e.g., window title), feed it as payload bytes
                // without wiping scrollback.
                if !self.interceptor.lock().is_in_ground() {
                    self.feeder().write(&rest[pos..clear_end])?;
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
                self.feeder().write(&rest[pos..clear_end])?;
                self.backend.write().clear_scrollback();
                self.event_channel
                    .sender()
                    .send(crate::event::TermEvent::ScrollbackClear);
                rest = &rest[clear_end..];
            }
            if found_split {
                if !rest.is_empty() {
                    self.feeder().write(rest)?;
                }
                return Ok(());
            }
        }
        self.feeder().write(data)?;
        Ok(())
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
        let ops = self.tracker.images.lock().take();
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

    /// The buffer line (1-based) of line 0, right after a redraw of the main screen.
    pub fn line_origin(&self) -> Option<i64> {
        if self.backend.read().is_alt_screen() {
            return None;
        }
        let start = self.renderer.lock().screen_start_line();
        *self.shown_prompts.lock() = self.tracker.prompts.lock().between(0..i64::MAX).to_vec();
        Some(start - self.event_channel.sender().scrolled_lines())
    }

    /// Where the prompts of the shell ended at the last `line_origin`, as (line, column).
    /// The buffer still shows that text when newer output waits.
    pub fn prompts(&self) -> Vec<(i64, u16)> {
        self.shown_prompts.lock().clone()
    }

    /// The buffer line (1-based) of the first screen row and the links to show
    /// after a redraw as (buffer line, span, shown in the scrollback before). `None` when nothing changes.
    pub fn visible_links(&self, all: bool) -> Option<(i64, Vec<(i64, LinkSpan, bool)>)> {
        let screen_start = self.renderer.lock().screen_start_line();
        {
            let backend = self.backend.read();
            if backend.is_alt_screen() {
                let spans = self.tracker.links.lock().collect_on_alt_screen(&*backend)?;
                let spans = spans.into_iter().map(|s| (screen_start + s.line, s, false)).collect();
                return Some((screen_start, spans));
            }
        }
        let scrolled = self.event_channel.sender().scrolled_lines();
        let origin = screen_start - scrolled;
        let spans = self.tracker.links.lock().collect(scrolled, 1 - origin, all)?;
        let spans = spans.into_iter().map(|(s, settled)| (origin + s.line, s, settled)).collect();
        Some((screen_start, spans))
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
        let max_scrollback_lines = self.event_channel.scrollback_limit();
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
                if batch.len() > max_scrollback_lines {
                    let drop_n = batch.len() - max_scrollback_lines;
                    batch.drain(..drop_n);
                }
                // Evict oldest queued scrollback lines first so newest output is never dropped (H4).
                let mut overflow = (*sb_lines)
                    .saturating_add(batch.len())
                    .saturating_sub(max_scrollback_lines);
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
                    if pending_batch.len() >= max_scrollback_lines {
                        pending_batch.remove(0);
                    }
                    pending_batch.push(line);
                }
                TermEvent::ScrollbackPushBatch(mut lines) => {
                    pending_batch.append(&mut lines);
                    if pending_batch.len() > max_scrollback_lines {
                        let drop_n = pending_batch.len() - max_scrollback_lines;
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
        let sender = self.event_channel.sender();
        sender.clear_wrapped_lines();
        self.tracker.forget_before(sender.scrolled_lines());
    }

    pub fn pop_scrollback(&self) -> Option<ScrollbackLine> {
        self.scrollback.write().pop()
    }

    pub fn mouse_mode(&self) -> crate::osc_interceptor::MouseMode {
        self.interceptor.lock().mouse_mode().clone()
    }

    pub fn color_scheme_reports(&self) -> bool {
        self.interceptor.lock().color_scheme_reports()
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

    #[cfg(feature = "backend-wezterm")]
    fn sync_scrollback_from_events<B: BackendExt + Send + Sync + 'static>(term: &Term<B>) -> String {
        for ev in term.drain_events() {
            match ev {
                crate::event::TermEvent::ScrollbackPush(line) => {
                    term.push_scrollback(line);
                }
                crate::event::TermEvent::ScrollbackPushBatch(lines) => {
                    for line in lines {
                        term.push_scrollback(line);
                    }
                }
                crate::event::TermEvent::ScrollbackClear => {
                    term.scrollback.write().clear();
                }
                _ => {}
            }
        }
        term.renderer
            .lock()
            .sync_scrollback_window(term.scrollback_len() as i64, 0, 0, 4);
        term.get_scrollback_lines_batch(0, term.scrollback_len())
            .into_iter()
            .map(|line| line.cells.into_iter().map(|c| c.chars[0]).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[cfg(feature = "backend-wezterm")]
    #[test]
    fn test_split_osc_1337_clear_scrollback_preserves_new_lines_and_links() {
        use crate::backend::wezterm::WeztermBackend;
        let backend = WeztermBackend::new(4, 40).expect("backend");
        let term = Term::with_scrollback(backend, 4, 40, 100).expect("term");
        term.write_input(
            b"\x1b]8;;https://old.example\x07oldlink\x1b]8;;\x07\r\nold2\r\nold3\r\nold4\r\nold5\r\n\x1b]1337;ClearScrollback",
        )
        .expect("write first chunk");
        let _ = sync_scrollback_from_events(&term);
        term.write_input(
            b"\x07new1\r\n\x1b]8;;https://new.example\x07newlink\x1b]8;;\x07\r\nnew2\r\nnew3\r\nnew4\r\nnew5\r\n",
        )
        .expect("write second chunk");

        let sb_text = sync_scrollback_from_events(&term);
        assert!(!sb_text.contains("old2"), "old scrollback must be cleared: {sb_text:?}");
        assert!(sb_text.contains("new1"), "post-clear scrollback must be preserved: {sb_text:?}");

        let (_, links) = term.visible_links(true).unwrap_or((0, Vec::new()));
        let uris: Vec<&str> = links.iter().map(|(_, l, _)| l.uri.as_str()).collect();
        assert!(!uris.contains(&"https://old.example"), "old link must be forgotten: {uris:?}");
        assert!(uris.contains(&"https://new.example"), "new link must be preserved: {uris:?}");
    }

    #[cfg(feature = "backend-wezterm")]
    #[test]
    fn test_split_csi_3j_forgets_old_links_and_preserves_new_links() {
        use crate::backend::wezterm::WeztermBackend;
        let backend = WeztermBackend::new(4, 40).expect("backend");
        let term = Term::with_scrollback(backend, 4, 40, 100).expect("term");
        term.write_input(
            b"\x1b]8;;https://old.example\x07oldlink\x1b]8;;\x07\r\nold2\r\nold3\r\nold4\r\nold5\r\n\x1b[",
        )
        .expect("write first chunk");
        let _ = sync_scrollback_from_events(&term);
        term.write_input(
            b"3Jnew1\r\n\x1b]8;;https://new.example\x07newlink\x1b]8;;\x07\r\nnew2\r\nnew3\r\nnew4\r\nnew5\r\n",
        )
        .expect("write second chunk");

        let sb_text = sync_scrollback_from_events(&term);
        assert!(!sb_text.contains("old2"), "old scrollback must be cleared: {sb_text:?}");
        assert!(sb_text.contains("new1"), "post-clear scrollback must be preserved: {sb_text:?}");

        let (_, links) = term.visible_links(true).unwrap_or((0, Vec::new()));
        let uris: Vec<&str> = links.iter().map(|(_, l, _)| l.uri.as_str()).collect();
        assert!(!uris.contains(&"https://old.example"), "old link must be forgotten: {uris:?}");
        assert!(uris.contains(&"https://new.example"), "new link must be preserved: {uris:?}");
    }
}
