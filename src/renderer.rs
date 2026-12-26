#![allow(dead_code)]

use crate::backend::{Cell, CellAttrs, Color, CursorPos, DamageRegion, UnderlineStyle, VtBackend};
use crate::scrollback::RingScrollback;
use anyhow::Result;
use emacs::{Env, IntoLisp, Value};
use parking_lot::RwLock;
use rayon::prelude::*;
use similar::{ChangeTag, TextDiff};
use std::sync::LazyLock;

use unicode_normalization::UnicodeNormalization;

static ANSI_PALETTE: LazyLock<RwLock<[String; 16]>> = LazyLock::new(|| {
    RwLock::new([
        "#2B2B2B".to_string(),
        "#CC6666".to_string(),
        "#B5BD68".to_string(),
        "#F0C674".to_string(),
        "#81A2BE".to_string(),
        "#B294BB".to_string(),
        "#8ABEB7".to_string(),
        "#C5C8C6".to_string(),
        "#666666".to_string(),
        "#D54E53".to_string(),
        "#B9CA4A".to_string(),
        "#E7C547".to_string(),
        "#7AA6DA".to_string(),
        "#C397D8".to_string(),
        "#70C0B1".to_string(),
        "#EAEAEA".to_string(),
    ])
});

#[inline]
fn rgb_to_hex_buf(r: u8, g: u8, b: u8) -> [u8; 7] {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    [
        b'#',
        HEX[(r >> 4) as usize],
        HEX[(r & 0x0F) as usize],
        HEX[(g >> 4) as usize],
        HEX[(g & 0x0F) as usize],
        HEX[(b >> 4) as usize],
        HEX[(b & 0x0F) as usize],
    ]
}

pub fn indexed_color_hex(idx: u8) -> String {
    let i = idx as i32;
    if i < 16 {
        let palette = ANSI_PALETTE.read();
        palette[i as usize].clone()
    } else if i < 232 {
        let idx = i - 16;
        let r = idx / 36;
        let g = (idx % 36) / 6;
        let b = idx % 6;
        let buf = rgb_to_hex_buf(
            if r == 0 { 0 } else { (55 + r * 40) as u8 },
            if g == 0 { 0 } else { (55 + g * 40) as u8 },
            if b == 0 { 0 } else { (55 + b * 40) as u8 },
        );
        unsafe { std::str::from_utf8_unchecked(&buf) }.to_string()
    } else {
        let gray = (8 + (i - 232) * 10) as u8;
        let buf = rgb_to_hex_buf(gray, gray, gray);
        unsafe { std::str::from_utf8_unchecked(&buf) }.to_string()
    }
}

pub fn set_ansi_palette(colors: [String; 16]) {
    *ANSI_PALETTE.write() = colors;
}

/// Pre-rendered frame data for efficient Elisp application
#[derive(Debug, Clone)]
pub struct PrerenderedFrame {
    /// Full text content of the frame
    pub text: String,
    /// Face spans: (start_char, end_char, face_spec)
    /// face_spec is a string like ":foreground \"#FF0000\" :weight bold"
    pub spans: Vec<(usize, usize, String)>,
    /// Cursor position (row, col)
    pub cursor: (u16, u16),
    /// Number of rows
    pub rows: u16,
    /// Number of columns
    pub cols: u16,
}

/// Row hash for diff-based rendering
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RowHash {
    pub hash: u64,
    pub content: String,
    pub spans: Vec<(usize, usize, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RowDiff {
    /// Row content changed - need full row replacement
    ContentChanged(RowHash),
    /// Only spans changed - can update overlays only
    SpansChanged {
        removed: Vec<(usize, usize)>,
        added: Vec<(usize, usize, String)>,
    },
    /// No change
    Unchanged,
}

/// Text operation for character-level diff
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextOp {
    /// Delete text at [start, end) byte positions
    Delete { start: usize, end: usize },
    /// Insert text at byte offset
    Insert { offset: usize, text: String },
}

/// Overlay operation for character-level diff
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayOp {
    /// Remove overlay at [start, end) byte positions
    Remove { start: usize, end: usize },
    /// Add overlay at [start, end) with face spec
    Add {
        start: usize,
        end: usize,
        face: String,
    },
}

/// Character-level diff result for a single row
#[derive(Debug, Clone)]
pub struct CharDiff {
    /// Text operations to apply (delete first, then insert)
    pub text_ops: Vec<TextOp>,
    /// Overlay operations to apply (remove first, then add)
    pub overlay_ops: Vec<OverlayOp>,
}

pub struct BatchRenderer {
    last_cursor: CursorPos,
    linenum: i64,
    sb_current: i64,
    sb_pending: i64,
    initialized: bool,
    alt_screen: bool,
    saved_sb_current: i64,
    prev_rows: Vec<Option<RowHash>>,
    /// Lines of the main screen's buffer while they are known for certain, so
    /// that screen rows can be found from the end instead of scanning the
    /// whole scrollback.
    buffer_lines: std::cell::Cell<Option<i64>>,
    /// `buffer-chars-modified-tick` when `buffer_lines` was last right.
    buffer_tick: Option<i64>,
    /// For each screen row that was wrapped when it was last drawn, the number
    /// of spaces that its text ends with.
    wrapped_rows: Vec<Option<i64>>,
    /// The first cell of the screen was wide then.
    wide_first_cell: bool,
    sb_window_start: usize,
    sb_window_limit: usize,
    sb_window_trimmed: bool,
    needs_full_rebuild: bool,
    last_cursor_hidden: bool,
    alt_screen_just_entered: bool,
    alt_screen_just_exited: bool,
    /// Characters dropped from the top of the buffer during the current render
    /// because the scrollback ring evicted their lines.
    evicted_chars: i64,
    last_padded_row: Option<usize>,
}

/// Map a 0-based pre-NFC character range `(start, end)` in `orig` to its exact
/// post-NFC character range in `normalized` (`orig.nfc().collect()`).
fn remap_char_range_for_nfc(
    orig: &str,
    orig_char_to_byte: &[usize],
    norm_chars: usize,
    start: usize,
    end: usize,
) -> (usize, usize) {
    let orig_chars = orig_char_to_byte.len().saturating_sub(1);
    let sb = orig_char_to_byte[start.min(orig_chars)];
    let eb = orig_char_to_byte[end.min(orig_chars)];
    let cs = orig[..sb].nfc().count().min(norm_chars);
    let ce = orig[..eb].nfc().count().min(norm_chars);
    (cs, ce)
}

/// Normalize text to NFC form and remap 0-based character-offset spans accordingly.
/// This is needed for macOS which uses NFD for Korean filenames.
fn normalize_text_with_spans(
    text: &str,
    spans: Vec<(usize, usize, Color, Color, CellAttrs)>,
) -> (String, Vec<(usize, usize, Color, Color, CellAttrs)>) {
    if text.is_ascii() {
        return (text.to_string(), spans);
    }
    let normalized: String = text.nfc().collect();
    if text == normalized {
        return (normalized, spans);
    }
    let orig_char_to_byte: Vec<usize> = text
        .char_indices()
        .map(|(b, _)| b)
        .chain(std::iter::once(text.len()))
        .collect();
    let norm_chars = normalized.chars().count();

    let mut adjusted_spans = Vec::with_capacity(spans.len());
    for (start, end, fg, bg, attrs) in spans {
        let (cs, ce) = remap_char_range_for_nfc(text, &orig_char_to_byte, norm_chars, start, end);
        if ce > cs {
            adjusted_spans.push((cs, ce, fg, bg, attrs));
        }
    }

    (normalized, adjusted_spans)
}

fn is_hangul_jamo(c: char) -> bool {
    // Hangul Jamo: U+1100 - U+11FF
    // Hangul Compatibility Jamo: U+3130 - U+318F
    // Hangul Jamo Extended-A: U+A960 - U+A97F
    // Hangul Jamo Extended-B: U+D7B0 - U+D7FF
    matches!(c, '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}' | '\u{A960}'..='\u{A97F}' | '\u{D7B0}'..='\u{D7FF}')
}

impl BatchRenderer {
    pub fn new() -> Self {
        Self {
            last_cursor: CursorPos { row: 0, col: 0 },
            linenum: 0,
            sb_current: 0,
            sb_pending: 0,
            initialized: false,
            alt_screen: false,
            saved_sb_current: 0,
            prev_rows: Vec::new(),
            buffer_lines: std::cell::Cell::new(None),
            buffer_tick: None,
            wrapped_rows: Vec::new(),
            wide_first_cell: false,
            sb_window_start: 0,
            sb_window_limit: 0,
            sb_window_trimmed: false,
            needs_full_rebuild: false,
            last_cursor_hidden: false,
            alt_screen_just_entered: false,
            alt_screen_just_exited: false,
            evicted_chars: 0,
            last_padded_row: None,
        }
    }

    pub fn add_scrollback_pending(&mut self, count: i64) {
        self.sb_pending += count;
    }

    pub fn handle_resize(&mut self, new_height: i64) {
        self.prev_rows.clear();
        if self.initialized {
            self.linenum = self.sb_current + new_height;
            self.needs_full_rebuild = true;
        }
    }

    pub fn set_alt_screen(&mut self, active: bool, height: i64) -> bool {
        let changed = active != self.alt_screen;
        if changed {
            self.prev_rows.clear();
            self.buffer_lines.set(None);
        }
        if active && !self.alt_screen {
            self.saved_sb_current = self.sb_current;
            self.sb_current = 0;
            self.sb_pending = 0;
            self.linenum = height;
            self.needs_full_rebuild = true;
            self.alt_screen_just_entered = true;
            self.alt_screen_just_exited = false;
            self.last_padded_row = None;
        } else if !active && self.alt_screen {
            self.sb_current = self.saved_sb_current;
            self.linenum = self.sb_current + height;
            self.needs_full_rebuild = true;
            self.alt_screen_just_entered = false;
            self.alt_screen_just_exited = true;
            self.last_padded_row = None;
        }
        self.alt_screen = active;
        changed
    }

    pub fn is_alt_screen(&self) -> bool {
        self.alt_screen
    }

    pub fn clear_scrollback(&mut self) {
        self.sb_current = 0;
        self.sb_pending = 0;
        self.saved_sb_current = 0;
        self.sb_window_start = 0;
        self.sb_window_limit = 0;
        self.sb_window_trimmed = false;
        self.needs_full_rebuild = true;
    }

    pub fn mark_scrollback_popped(&mut self) {
        if self.sb_current > 0 {
            self.sb_current -= 1;
        }
        self.needs_full_rebuild = true;
    }

    /// Synchronize renderer scrollback window tracking after Elisp virtual
    /// scrollback loads or trims lines at `(point-min)`, preventing spurious
    /// `is_buffer_scrollback_desynced()` full rebuilds on the next frame.
    pub fn sync_scrollback_window(
        &mut self,
        sb_current: i64,
        window_start: usize,
        window_limit: usize,
        height: i64,
    ) {
        self.sb_current = sb_current.max(0);
        self.sb_window_start = window_start;
        self.sb_window_limit = window_limit;
        self.sb_window_trimmed = window_start > 0 || window_limit > 0;
        self.linenum = self.sb_current + height.max(0);
    }

    /// Compute the active virtual scrollback window `(start, count)` inside `scrollback`.
    /// When `sb_window_limit > 0`, Elisp virtual scrollback trimming is active and
    /// only `[start..start+count]` should be compared against `sb_current` / rebuilt.
    fn effective_sb_window(&self, sb_len: usize) -> (usize, usize) {
        if self.sb_window_trimmed {
            let start = self.sb_window_start.min(sb_len);
            let avail = sb_len - start;
            let count = if self.sb_window_limit > 0 {
                avail.min(self.sb_window_limit)
            } else {
                avail
            };
            (start, count)
        } else {
            (0, sb_len)
        }
    }

    fn row_to_linenr(&self, row: i32) -> i64 {
        row as i64 + self.sb_current + 1
    }

    fn is_cursor_hidden(env: &Env) -> bool {
        let sym = match env.intern("vtermrs--cursor-visible") {
            Ok(s) => s,
            Err(_) => return false,
        };
        let bound = env
            .call("boundp", [sym])
            .map(|v| v.is_not_nil())
            .unwrap_or(false);
        if !bound {
            return false;
        }
        env.call("symbol-value", [sym])
            .map(|v| !v.is_not_nil())
            .unwrap_or(false)
    }

    fn is_buffer_scrollback_desynced(&self, env: &Env, height: i64) -> Result<bool> {
        if !self.initialized || self.alt_screen {
            return Ok(false);
        }
        let total_expected = self.sb_current.max(0) + height.max(1);
        if self.buffer_lines.get() == Some(total_expected) {
            return Ok(false);
        }
        let saved: i64 = env.call("point", [])?.into_rust()?;
        let pmin = env.call("point-min", [])?;
        let pmax: i64 = env.call("point-max", [])?.into_rust()?;
        env.call("goto-char", [pmin])?;
        let rem: i64 = env
            .call("forward-line", [(total_expected - 1).into_lisp(env)?])?
            .into_rust()?;
        let at_bol = env.call("bolp", [])?.is_not_nil();
        let desynced = if rem != 0 || !at_bol {
            true
        } else {
            let line_end: i64 = env.call("line-end-position", [])?.into_rust()?;
            line_end < pmax
        };
        env.call("goto-char", [saved.into_lisp(env)?])?;
        self.buffer_lines.set((!desynced).then_some(total_expected));
        Ok(desynced)
    }

    /// Forget the known line count if anything else changed the buffer.
    fn begin_frame(&mut self, env: &Env) -> Result<()> {
        if self.buffer_lines.get().is_some() {
            // Narrowing does not count as a change, but hides lines.
            if env.call("buffer-narrowed-p", [])?.is_not_nil() {
                self.buffer_lines.set(None);
                return Ok(());
            }
            let tick: i64 = env.call("buffer-chars-modified-tick", [])?.into_rust()?;
            if self.buffer_tick != Some(tick) {
                self.buffer_lines.set(None);
            }
        }
        Ok(())
    }

    fn end_frame(&mut self, env: &Env, backend: &dyn VtBackend) -> Result<()> {
        self.wrapped_rows.clear();
        let is_wide = |row| backend.get_screen_cell(row, 0).width > 1;
        self.wide_first_cell = is_wide(0);
        self.wrapped_rows.extend((0..backend.get_rows()).map(|row| {
            if !backend.is_row_wrapped(row) {
                return None;
            }
            let (written, spaces) = crate::scrollback::wrapped_end(&backend.get_screen_line(row), is_wide(row + 1));
            // Otherwise the flag is left over from earlier text.
            written.then_some(spaces)
        }));
        if self.buffer_lines.get().is_some() {
            self.buffer_tick = Some(env.call("buffer-chars-modified-tick", [])?.into_rust()?);
        }
        Ok(())
    }

    fn buffer_lines_changed(&self, by: i64) {
        self.buffer_lines.set(self.buffer_lines.get().map(|n| n + by));
    }

    pub fn reset_for_method_switch(&mut self) {
        self.prev_rows.clear();
        self.needs_full_rebuild = true;
        self.last_padded_row = None;
    }

    pub fn needs_full_rebuild(&self) -> bool {
        self.needs_full_rebuild
    }

    fn preferred_buffer_window<'a>(env: &'a Env) -> Result<Value<'a>> {
        let buf = env.call("current-buffer", [])?;
        let sel = env.call("selected-window", [])?;
        if sel.is_not_nil()
            && env.call("window-live-p", [sel])?.is_not_nil()
            && env
                .call("eq", [env.call("window-buffer", [sel])?, buf])?
                .is_not_nil()
        {
            return Ok(sel);
        }
        env.call("get-buffer-window", [buf])
    }

    pub fn needs_cursor_sync(&self, env: &Env, backend: &dyn VtBackend) -> bool {
        if !self.initialized {
            return false;
        }
        let hidden = Self::is_cursor_hidden(env);
        if hidden {
            // Run once on visible -> hidden transition so last_cursor_hidden is recorded.
            return !self.last_cursor_hidden;
        }
        self.last_cursor_hidden || backend.get_cursor() != self.last_cursor
    }

    /// The buffer lines (1-based) in FIRST..=LAST that were wrapped, so that
    /// the newline after them is not part of the text, each with the number of
    /// spaces that its text ends with.
    pub fn wrapped_lines(
        &self,
        scrollback: &RingScrollback,
        first: i64,
        last: i64,
    ) -> Vec<(i64, i64)> {
        let first = first.max(1);
        let last_scrollback = last.min(self.sb_current);
        let mut lines = Vec::new();
        if first <= last_scrollback {
            let (start, _) = self.effective_sb_window(scrollback.len());
            // One more, to know what the last one goes on with.
            let count = (last_scrollback - first + 2) as usize;
            let range = scrollback.get_oldest_range(start + first as usize - 1, count);
            for (n, line) in (first..=last_scrollback).zip(&range) {
                if line.wrapped {
                    let next = range.get((n - first) as usize + 1);
                    let wide = next.map_or(self.wide_first_cell, |next| {
                        next.cells.first().is_some_and(|cell| cell.width > 1)
                    });
                    lines.push((n, crate::scrollback::wrapped_end(&line.cells, wide).1));
                }
            }
        }
        lines.extend(
            (self.sb_current + 1..=last)
                .zip(&self.wrapped_rows)
                .filter(|(n, _)| *n >= first)
                .filter_map(|(n, spaces)| Some((n, (*spaces)?))),
        );
        lines
    }

    /// Buffer line (1-based) of the first screen row.
    pub fn screen_start_line(&self) -> i64 {
        self.sb_current + 1
    }

    pub fn sync_cursor_only(&mut self, env: &Env, backend: &dyn VtBackend) -> Result<()> {
        let cursor = backend.get_cursor();
        let win = Self::preferred_buffer_window(env)?;
        let saved_point: i64 = env.call("point", [])?.into_rust()?;
        self.begin_frame(env)?;
        let user_scrolled_up = self.is_user_scrolled_up(env, win)?;
        self.park_cursor_or_adjust(env, backend, cursor, user_scrolled_up, saved_point)?;
        self.end_frame(env, backend)
    }

    /// Move point to the cursor of BACKEND, whatever the windows show.
    pub fn reset_point(&mut self, env: &Env, backend: &dyn VtBackend) -> Result<()> {
        self.adjust_cursor(env, backend, backend.get_cursor())
    }

    fn park_cursor_or_adjust(
        &mut self,
        env: &Env,
        backend: &dyn VtBackend,
        cursor: CursorPos,
        user_scrolled_up: bool,
        saved_point: i64,
    ) -> Result<()> {
        let evicted_chars = std::mem::take(&mut self.evicted_chars);
        if user_scrolled_up {
            let pmax: i64 = env.call("point-max", [])?.into_rust()?;
            env.call("goto-char", [(saved_point - evicted_chars).clamp(1, pmax).into_lisp(env)?])?;
        } else if Self::is_cursor_hidden(env) {
            self.last_cursor_hidden = true;
            if self.alt_screen && self.alt_screen_just_entered {
                // Entering alt-screen with hidden cursor (e.g. htop startup):
                // pin to (0, 0) / point-min (1) once instead of stale shell position.
                self.last_cursor = CursorPos { row: 0, col: 0 };
                env.call("goto-char", [1_i64.into_lisp(env)?])?;
            } else if self.alt_screen {
                // Already in alt-screen (e.g. vim mid-redraw ?25l or subsequent htop ticks):
                // keep Emacs point at the exact last visible (row, col) so row-length
                // changes never clamp point to point-max and vim never teleports to (1,1).
                let pinned = self.last_cursor;
                self.adjust_cursor(env, backend, pinned)?;
            } else if self.alt_screen_just_exited {
                // Exited alt-screen with cursor still hidden: position on active screen
                // instead of raw pre-exit alt-screen offset (which lands at scrollback top).
                self.adjust_cursor(env, backend, cursor)?;
            } else {
                let pmax: i64 = env.call("point-max", [])?.into_rust()?;
                env.call("goto-char", [saved_point.clamp(1, pmax).into_lisp(env)?])?;
            }
        } else {
            self.last_cursor_hidden = false;
            self.adjust_cursor(env, backend, cursor)?;
            self.last_cursor = cursor;
        }
        self.alt_screen_just_entered = false;
        self.alt_screen_just_exited = false;
        Ok(())
    }

    fn is_user_scrolled_up(&self, env: &Env, win: Value<'_>) -> Result<bool> {
        if !self.initialized
            || self.alt_screen
            || self.alt_screen_just_exited
            || self.sb_current <= 0
            || !win.is_not_nil()
        {
            return Ok(false);
        }
        let scroll_pending = env
            .call(
                "bound-and-true-p",
                [env.intern("vtermrs--scroll-to-bottom-pending")?],
            )
            .map(|v| v.is_not_nil())
            .unwrap_or(false);
        if scroll_pending {
            return Ok(false);
        }
        let saved: i64 = env.call("point", [])?.into_rust()?;
        let win_start: i64 = env.call("window-start", [win])?.into_rust()?;
        let win_pt: i64 = env.call("window-point", [win])?.into_rust()?;
        self.goto_line(env, self.sb_current + 1)?;
        let screen_start_before: i64 = env.call("point", [])?.into_rust()?;
        env.call("goto-char", [saved.into_lisp(env)?])?;
        Ok(win_start < screen_start_before && win_pt < screen_start_before)
    }

    pub fn render_and_flush_with_scrollback(
        &mut self,
        env: &Env,
        backend: &dyn VtBackend,
        scrollback: &RingScrollback,
        damage: &DamageRegion,
    ) -> Result<()> {
        let height = backend.get_rows() as i64;
        let cols = backend.get_cols();
        let cursor = backend.get_cursor();

        self.begin_frame(env)?;
        self.check_buffer_empty_desync(env, height)?;

        // Detect if the user is scrolled up reading scrollback so we preserve point
        // and don't yank their viewport back to the bottom on streaming output.
        let win = Self::preferred_buffer_window(env)?;
        let saved_point: i64 = env.call("point", [])?.into_rust()?;
        let user_scrolled_up = self.is_user_scrolled_up(env, win)?;

        let just_initialized = if !self.initialized {
            self.initialized = true;
            if !self.alt_screen && !scrollback.is_empty() {
                let full_damage = DamageRegion {
                    start_row: 0,
                    end_row: height as u16,
                    is_full_redraw: true,
                };
                self.refresh_screen_with_scrollback(
                    env,
                    backend,
                    scrollback,
                    &full_damage,
                    height,
                    cols,
                    win,
                    user_scrolled_up,
                )?;
            } else {
                self.linenum = height;
                self.sb_current = 0;
                self.sb_pending = 0;
                env.call("erase-buffer", [])?;
                let nil = env.intern("nil")?;
                let t_sym = env.intern("t")?;
                let vtermrs_sym = env.intern("vtermrs")?;
                let img_sym = env.intern("vtermrs-image")?;
                env.call("remove-overlays", [nil, nil, vtermrs_sym, t_sym])?;
                env.call("remove-overlays", [nil, nil, img_sym, t_sym])?;
                self.buffer_lines.set(None);
                self.needs_full_rebuild = false;
                self.refresh_lines(env, backend, 0, height as i32, cols)?;
                self.sb_window_start = 0;
                self.sb_window_limit = 0;
            }
            true
        } else {
            false
        };

        // Skip the second render if we just did the initial render
        if !just_initialized {
            if !self.alt_screen && self.sb_pending > 0 {
                self.refresh_scrollback_from_ring(
                    env,
                    backend,
                    scrollback,
                    damage,
                    height,
                    cols,
                    win,
                    user_scrolled_up,
                    true,
                )?;
            } else {
                self.refresh_screen_with_scrollback(
                    env,
                    backend,
                    scrollback,
                    damage,
                    height,
                    cols,
                    win,
                    user_scrolled_up,
                )?;
            }
        }
        self.park_cursor_or_adjust(env, backend, cursor, user_scrolled_up, saved_point)?;

        self.end_frame(env, backend)
    }

    #[allow(clippy::too_many_arguments)]
    fn refresh_scrollback_from_ring(
        &mut self,
        env: &Env,
        backend: &dyn VtBackend,
        scrollback: &RingScrollback,
        _damage: &DamageRegion,
        height: i64,
        cols: u16,
        win: Value<'_>,
        user_scrolled_up: bool,
        render_screen: bool,
    ) -> Result<()> {
        if self.alt_screen {
            if self.needs_full_rebuild {
                // Prepare a clean empty buffer skeleton for diff renderers
                // (row-diff / char-diff) so they render alt-screen once via
                // their own overlay pipeline without double-rendering or
                // leaving stale text-properties underneath overlays.
                let nil = env.intern("nil")?;
                let vtermrs_sym = env.intern("vtermrs")?;
                let img_sym = env.intern("vtermrs-image")?;
                let t_sym = env.intern("t")?;
                env.call("remove-overlays", [nil, nil, vtermrs_sym, t_sym])?;
                env.call("remove-overlays", [nil, nil, img_sym, t_sym])?;
                env.call("erase-buffer", [])?;
                let empty_lines = "\n".repeat(height.saturating_sub(1) as usize);
                if !empty_lines.is_empty() {
                    env.call("insert", [empty_lines.as_str().into_lisp(env)?])?;
                }
                self.linenum = height;
                self.needs_full_rebuild = false;
                self.prev_rows.clear();
            }
            return Ok(());
        }

        let (sb_start, expected_sb) = self.effective_sb_window(scrollback.len());
        if self.needs_full_rebuild
            || self.is_buffer_scrollback_desynced(env, height)?
            || (self.sb_pending == 0 && self.sb_current != expected_sb as i64)
        {
            if render_screen {
                self.rebuild_buffer_batched(
                    env,
                    backend,
                    scrollback,
                    height,
                    cols,
                    user_scrolled_up,
                )?;
            } else {
                // Diff renderers (row-diff / char-diff): rebuild scrollback +
                // empty screen skeleton once so the diff loop renders screen
                // rows cleanly without double-rendering or leaving stale text
                // properties under overlays.
                let nil = env.intern("nil")?;
                let vtermrs_sym = env.intern("vtermrs")?;
                let img_sym = env.intern("vtermrs-image")?;
                let t_sym = env.intern("t")?;
                env.call("remove-overlays", [nil, nil, vtermrs_sym, t_sym])?;
                env.call("remove-overlays", [nil, nil, img_sym, t_sym])?;
                env.call("erase-buffer", [])?;
                if expected_sb > 0 {
                    let sb_rows: Vec<Vec<Cell>> = scrollback
                        .get_oldest_range(sb_start, expected_sb)
                        .into_iter()
                        .map(|line| line.cells)
                        .collect();
                    let (block_text, block_spans) =
                        Self::build_rows_block_text_and_spans(&sb_rows, cols, true);
                    let start_pos: i64 = env.call("point", [])?.into_rust()?;
                    env.call("insert", [block_text.as_str().into_lisp(env)?])?;
                    let face_sym = env.intern("face")?;
                    for (s, e, fg, bg, attrs, ul_style, ul_color) in block_spans {
                        let face = self.build_face_with_underline(
                            env, &fg, &bg, &attrs, &ul_style, &ul_color,
                        )?;
                        if face.is_not_nil() {
                            env.call(
                                "put-text-property",
                                [
                                    (start_pos + s as i64).into_lisp(env)?,
                                    (start_pos + e as i64).into_lisp(env)?,
                                    face_sym,
                                    face,
                                ],
                            )?;
                        }
                    }
                }
                let empty_lines = "\n".repeat(height.saturating_sub(1) as usize);
                if !empty_lines.is_empty() {
                    env.call("insert", [empty_lines.as_str().into_lisp(env)?])?;
                }
                self.sb_current = expected_sb as i64;
                self.linenum = self.sb_current + height;
                self.buffer_lines.set(Some(self.linenum));
                self.sb_pending = 0;
                self.needs_full_rebuild = false;
                if win.is_not_nil() && !user_scrolled_up {
                    let screen_start_line = self.sb_current + 1;
                    self.goto_line(env, screen_start_line)?;
                    let screen_start_pos = env.call("point", [])?;
                    env.call("set-window-start", [win, screen_start_pos, t_sym])?;
                }
            }
            self.prev_rows.clear();
            return Ok(());
        }

        if self.sb_pending > 0 {
            let new_lines = self.sb_pending;
            let sb_len = scrollback.len();

            let insert_line = self.sb_current + 1;
            self.goto_line(env, insert_line)?;

            let lines_to_render = (new_lines as usize).min(sb_len);
            let sb_rows: Vec<Vec<Cell>> = scrollback
                .get_oldest_range(sb_len.saturating_sub(lines_to_render), lines_to_render)
                .into_iter()
                .map(|line| line.cells)
                .collect();
            let rendered = sb_rows.len() as i64;
            if rendered > 0 {
                // An overlay at the insertion point would grow over the new
                // lines and keep its color there. All screen rows are drawn
                // again below, so drop the overlays first.
                env.call(
                    "remove-overlays",
                    [
                        env.call("point", [])?,
                        env.call("point-max", [])?,
                        env.intern("vtermrs")?,
                        env.intern("t")?,
                    ],
                )?;
                let (block_text, block_spans) =
                    Self::build_rows_block_text_and_spans(&sb_rows, cols, true);
                let start_pos: i64 = env.call("point", [])?.into_rust()?;
                env.call("insert", [block_text.as_str().into_lisp(env)?])?;
                let face_sym = env.intern("face")?;
                for (s, e, fg, bg, attrs, ul_style, ul_color) in block_spans {
                    let face = self.build_face_with_underline(
                        env, &fg, &bg, &attrs, &ul_style, &ul_color,
                    )?;
                    if face.is_not_nil() {
                        env.call(
                            "put-text-property",
                            [
                                (start_pos + s as i64).into_lisp(env)?,
                                (start_pos + e as i64).into_lisp(env)?,
                                face_sym,
                                face,
                            ],
                        )?;
                    }
                }
            }

            self.sb_current += rendered;
            self.linenum += rendered;
            self.buffer_lines_changed(rendered);
            self.sb_pending = 0;

            // Keep Emacs buffer strictly bounded to `scrollback.len()` when the
            // ring buffer evicts old lines at `max_scrollback`, preventing both
            // unbounded Emacs buffer growth and spurious full-buffer rebuild freezes.
            let (_, max_sb) = self.effective_sb_window(sb_len);
            if self.sb_current > max_sb as i64 {
                let excess = self.sb_current - max_sb as i64;
                let pmin = env.call("point-min", [])?;
                env.call("goto-char", [pmin])?;
                env.call("forward-line", [excess.into_lisp(env)?])?;
                let del_end = env.call("point", [])?;
                let vtermrs_sym = env.intern("vtermrs")?;
                let img_sym = env.intern("vtermrs-image")?;
                let t_sym = env.intern("t")?;
                env.call("remove-overlays", [pmin, del_end, vtermrs_sym, t_sym])?;
                env.call("remove-overlays", [pmin, del_end, img_sym, t_sym])?;
                env.call("delete-region", [pmin, del_end])?;
                self.evicted_chars += del_end.into_rust::<i64>()? - pmin.into_rust::<i64>()?;
                self.sb_current -= excess;
                self.linenum -= excess;
                self.buffer_lines_changed(-excess);
                if self.sb_window_trimmed {
                    self.sb_window_start = sb_len.saturating_sub(self.sb_current as usize);
                }
            }

            if render_screen {
                // Refresh the entire visible screen so multi-line scrolls never leave stale rows.
                let full_screen_damage = DamageRegion {
                    start_row: 0,
                    end_row: height as u16,
                    is_full_redraw: true,
                };
                self.refresh_damaged_screen_rows(
                    env,
                    backend,
                    &full_screen_damage,
                    height,
                    cols,
                )?;
            }
            // Always invalidate diff row cache after scrollback insertion so row-diff/char-diff
            // never diff against stale pre-scroll rows even with partial backend damage.
            self.prev_rows.clear();

            if win.is_not_nil() && !user_scrolled_up {
                let screen_start_line = self.sb_current + 1;
                self.goto_line(env, screen_start_line)?;
                let screen_start_pos = env.call("point", [])?;
                env.call("set-window-start", [win, screen_start_pos, env.intern("t")?])?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn refresh_screen_with_scrollback(
        &mut self,
        env: &Env,
        backend: &dyn VtBackend,
        scrollback: &RingScrollback,
        damage: &DamageRegion,
        height: i64,
        cols: u16,
        win: Value<'_>,
        user_scrolled_up: bool,
    ) -> Result<()> {
        let regions = if damage.is_full_redraw {
            vec![damage.clone()]
        } else {
            backend.get_damaged_regions()
        };
        let is_full = regions
            .iter()
            .any(|r| r.is_full_redraw || (r.start_row == 0 && r.end_row >= height as u16));

        if self.alt_screen {
            if is_full || self.needs_full_rebuild {
                self.apply_prerendered_frame(env, backend)?;
                self.needs_full_rebuild = false;
            } else {
                for region in &regions {
                    self.refresh_damaged_rows_text_property(env, backend, region, cols)?;
                }
            }
        } else if self.needs_full_rebuild
            || self.is_buffer_scrollback_desynced(env, height)?
            || self.sb_current != self.effective_sb_window(scrollback.len()).1 as i64
        {
            // Structural rebuild only (initial scrollback, alt-screen exit, resize, or clear).
            self.rebuild_buffer_batched(env, backend, scrollback, height, cols, user_scrolled_up)?;
        } else {
            // Normal screen update: update damaged visible rows in-place without erasing buffer
            // or touching scrollback (eliminates flicker on Enter / scrolling / full-screen updates).
            let effective_regions = if is_full {
                vec![DamageRegion {
                    start_row: 0,
                    end_row: height as u16,
                    is_full_redraw: true,
                }]
            } else {
                regions
            };
            for region in &effective_regions {
                self.refresh_damaged_rows_text_property(env, backend, region, cols)?;
            }

            // Keep window-start pinned to the live screen top when not browsing scrollback,
            // preventing Emacs from recentering/drifting during inline TUI redraws (claude/codex/agy).
            if win.is_not_nil() && !user_scrolled_up {
                let screen_start_line = self.sb_current + 1;
                self.goto_line(env, screen_start_line)?;
                let screen_start_pos = env.call("point", [])?;
                env.call("set-window-start", [win, screen_start_pos, env.intern("t")?])?;
            }
        }

        Ok(())
    }

    fn refresh_damaged_screen_rows(
        &mut self,
        env: &Env,
        backend: &dyn VtBackend,
        damage: &DamageRegion,
        height: i64,
        cols: u16,
    ) -> Result<()> {
        let screen_start_line = self.sb_current + 1;

        let (start_row, end_row) = if damage.is_full_redraw {
            (0u16, height as u16)
        } else {
            (damage.start_row, damage.end_row.min(height as u16))
        };

        let all_rows = backend.get_screen_rows_batch(start_row, end_row);
        if !all_rows.is_empty() {
            let first_linenr = screen_start_line + start_row as i64;
            let last_linenr = first_linenr + all_rows.len() as i64 - 1;
            self.goto_line(env, first_linenr)?;
            let block_start: i64 = env.call("line-beginning-position", [])?.into_rust()?;
            self.goto_line(env, last_linenr)?;
            let block_end: i64 = env.call("line-end-position", [])?.into_rust()?;

            let vtermrs_sym = env.intern("vtermrs")?;
            env.call(
                "remove-overlays",
                [
                    block_start.into_lisp(env)?,
                    block_end.into_lisp(env)?,
                    vtermrs_sym,
                    true.into_lisp(env)?,
                ],
            )?;
            if block_end > block_start {
                env.call(
                    "delete-region",
                    [block_start.into_lisp(env)?, block_end.into_lisp(env)?],
                )?;
            }
            env.call("goto-char", [block_start.into_lisp(env)?])?;

            let (block_text, block_spans) =
                Self::build_rows_block_text_and_spans(&all_rows, cols, false);
            env.call("insert", [block_text.as_str().into_lisp(env)?])?;

            let face_sym = env.intern("face")?;
            for (s, e, fg, bg, attrs, ul_style, ul_color) in block_spans {
                let face = self.build_face_with_underline(
                    env, &fg, &bg, &attrs, &ul_style, &ul_color,
                )?;
                if face.is_not_nil() {
                    env.call(
                        "put-text-property",
                        [
                            (block_start + s as i64).into_lisp(env)?,
                            (block_start + e as i64).into_lisp(env)?,
                            face_sym,
                            face,
                        ],
                    )?;
                }
            }
        }

        let max_linenum = self.sb_current + height;
        if self.linenum > max_linenum {
            let del_cnt = self.linenum - max_linenum;
            let del_linenr = max_linenum + 1;
            self.goto_line(env, del_linenr)?;
            self.delete_lines(env, del_cnt)?;
            self.linenum = max_linenum;
            self.buffer_lines.set(None);
        }

        Ok(())
    }

    fn refresh_screen_lines(
        &mut self,
        env: &Env,
        backend: &dyn VtBackend,
        height: i64,
        cols: u16,
    ) -> Result<()> {
        let full = DamageRegion {
            start_row: 0,
            end_row: height as u16,
            is_full_redraw: true,
        };
        self.refresh_damaged_screen_rows(env, backend, &full, height, cols)
    }

    /// Batched full-buffer rebuild using `scrollback.get_oldest_range()` (each cold
    /// block decompressed once) + single `insert` + span `put-text-property` pass.
    fn rebuild_buffer_batched(
        &mut self,
        env: &Env,
        backend: &dyn VtBackend,
        scrollback: &RingScrollback,
        height: i64,
        cols: u16,
        user_scrolled_up: bool,
    ) -> Result<()> {
        let sb_len = scrollback.len();
        let (sb_start, sb_count) = self.effective_sb_window(sb_len);
        let sb_lines = scrollback.get_oldest_range(sb_start, sb_count);
        let screen_rows = backend.get_screen_rows_batch(0, height.max(0) as u16);

        let mut all_rows: Vec<Vec<Cell>> = Vec::with_capacity(sb_lines.len() + screen_rows.len());
        for line in sb_lines {
            all_rows.push(line.cells);
        }
        all_rows.extend(screen_rows);

        let (block_text, all_spans) =
            Self::build_rows_block_text_and_spans(&all_rows, cols, false);

        env.call("erase-buffer", [])?;
        let nil = env.intern("nil")?;
        let t_sym = env.intern("t")?;
        let vtermrs_sym = env.intern("vtermrs")?;
        let img_sym = env.intern("vtermrs-image")?;
        env.call("remove-overlays", [nil, nil, vtermrs_sym, t_sym])?;
        env.call("remove-overlays", [nil, nil, img_sym, t_sym])?;
        if !block_text.is_empty() {
            env.call("insert", [block_text.as_str().into_lisp(env)?])?;
        }

        let face_sym = env.intern("face")?;
        let buf_end: i64 = env.call("point-max", [])?.into_rust()?;
        for (s, e, fg, bg, attrs, ul_style, ul_color) in all_spans {
            let face =
                self.build_face_with_underline(env, &fg, &bg, &attrs, &ul_style, &ul_color)?;
            if face.is_not_nil() {
                let start = (1 + s as i64).clamp(1, buf_end);
                let end = (1 + e as i64).clamp(1, buf_end);
                if end > start {
                    env.call(
                        "put-text-property",
                        [start.into_lisp(env)?, end.into_lisp(env)?, face_sym, face],
                    )?;
                }
            }
        }

        self.sb_current = sb_count as i64;
        self.linenum = self.sb_current + height;
        self.buffer_lines.set(Some(self.linenum));
        self.sb_pending = 0;
        self.sb_window_start = sb_start;
        self.sb_window_limit = if self.sb_window_trimmed {
            self.sb_window_limit
        } else {
            sb_count
        };
        self.needs_full_rebuild = false;

        let win = Self::preferred_buffer_window(env)?;
        if win.is_not_nil() && !user_scrolled_up {
            let screen_start_line = self.sb_current + 1;
            self.goto_line(env, screen_start_line)?;
            let screen_start_pos = env.call("point", [])?;
            env.call("set-window-start", [win, screen_start_pos])?;
        }
        Ok(())
    }

    pub(crate) fn build_scrollback_line_text_and_spans(
        cells: &[Cell],
        cols: u16,
    ) -> (
        String,
        Vec<(
            usize,
            usize,
            Color,
            Color,
            CellAttrs,
            UnderlineStyle,
            Option<Color>,
        )>,
    ) {
        let (mut text, spans) = Self::build_rows_block_text_and_spans(
            std::slice::from_ref(&cells.to_vec()),
            cols,
            true,
        );
        if text.ends_with('\n') {
            text.pop();
        }
        (text, spans)
    }

    pub(crate) fn build_rows_block_text_and_spans(
        rows: &[Vec<Cell>],
        cols: u16,
        trailing_newline: bool,
    ) -> (
        String,
        Vec<(
            usize,
            usize,
            Color,
            Color,
            CellAttrs,
            UnderlineStyle,
            Option<Color>,
        )>,
    ) {
        let mut block = String::with_capacity(rows.len() * (cols as usize + 1));
        let mut all_spans = Vec::new();
        let mut block_char_offset = 0usize;

        for (r_idx, cells) in rows.iter().enumerate() {
            let mut line_text = String::with_capacity(cols as usize);
            let mut line_spans: Vec<(
                usize,
                usize,
                Color,
                Color,
                CellAttrs,
                UnderlineStyle,
                Option<Color>,
            )> = Vec::new();
            let mut span_start = 0usize;
            let mut char_pos = 0usize;
            let mut last_fg = Color::Default;
            let mut last_bg = Color::Default;
            let mut last_attrs = CellAttrs::empty();
            let mut last_ul_style = UnderlineStyle::None;
            let mut last_ul_color: Option<Color> = None;
            let mut first_cell = true;

            // Preserve full historical cell width for scrollback rows, trimming only
            // unstyled trailing ASCII spaces (preserving BCE bg / reverse / strike / underline).
            let mut max_col = cells.len();
            while max_col > 0 {
                let c = &cells[max_col - 1];
                let is_jamo = c.char_count > 0 && is_hangul_jamo(c.chars[0]);
                if !is_jamo && c.width == 0 {
                    max_col -= 1;
                    continue;
                }
                let is_plain_space = c.char_count == 0
                    || (c.char_count == 1 && matches!(c.chars[0], ' ' | '\0' | '\r' | '\n'));
                let has_visible_bg_or_line = c.bg != Color::Default
                    || c.attrs.contains(CellAttrs::REVERSE)
                    || c.attrs.contains(CellAttrs::STRIKE)
                    || c.attrs.contains(CellAttrs::OVERLINE)
                    || c.attrs.contains(CellAttrs::UNDERLINE)
                    || c.underline_style.is_underlined();
                if is_plain_space && !has_visible_bg_or_line {
                    max_col -= 1;
                } else {
                    break;
                }
            }
            if !trailing_newline && r_idx + 1 == rows.len() && max_col == 0 && !cells.is_empty() {
                // Keep 1 space on an otherwise-empty final screen line so Emacs
                // `(count-lines (point-min) (point-max))` counts all terminal rows.
                max_col = 1;
            }
            let mut col = 0;
            while col < max_col {
                let cell = &cells[col];
                let is_jamo = cell.char_count > 0 && is_hangul_jamo(cell.chars[0]);
                if !is_jamo && cell.width == 0 {
                    col += 1;
                    continue;
                }
                if !first_cell
                    && (cell.fg != last_fg
                        || cell.bg != last_bg
                        || cell.attrs != last_attrs
                        || cell.underline_style != last_ul_style
                        || cell.underline_color != last_ul_color)
                {
                    if char_pos > span_start
                        && (last_fg != Color::Default
                            || last_bg != Color::Default
                            || !last_attrs.is_empty()
                            || last_ul_style.is_underlined())
                    {
                        line_spans.push((
                            span_start,
                            char_pos,
                            last_fg,
                            last_bg,
                            last_attrs,
                            last_ul_style,
                            last_ul_color,
                        ));
                    }
                    span_start = char_pos;
                }
                last_fg = cell.fg.clone();
                last_bg = cell.bg.clone();
                last_attrs = cell.attrs;
                last_ul_style = cell.underline_style;
                last_ul_color = cell.underline_color.clone();
                first_cell = false;

                char_pos += Self::append_cell_chars(cell, &mut line_text);
                col += 1;
            }
            if char_pos > span_start
                && (last_fg != Color::Default
                    || last_bg != Color::Default
                    || !last_attrs.is_empty()
                    || last_ul_style.is_underlined())
            {
                line_spans.push((
                    span_start,
                    char_pos,
                    last_fg,
                    last_bg,
                    last_attrs,
                    last_ul_style,
                    last_ul_color,
                ));
            }

            let normalized: std::borrow::Cow<'_, str> = if line_text.is_ascii() {
                std::borrow::Cow::Borrowed(&line_text)
            } else {
                std::borrow::Cow::Owned(line_text.nfc().collect())
            };
            let max_chars = normalized.chars().count();
            if line_text.as_str() == normalized.as_ref() {
                for (s, e, fg, bg, attrs, ul_style, ul_color) in line_spans {
                    let cs = s.min(max_chars);
                    let ce = e.min(max_chars);
                    if ce > cs {
                        all_spans.push((
                            block_char_offset + cs,
                            block_char_offset + ce,
                            fg,
                            bg,
                            attrs,
                            ul_style,
                            ul_color,
                        ));
                    }
                }
            } else {
                // Map pre-NFC char indices to exact post-NFC char indices so colored
                // spans after decomposed Hangul Jamo / combining marks stay aligned.
                let orig_char_to_byte: Vec<usize> = line_text
                    .char_indices()
                    .map(|(b, _)| b)
                    .chain(std::iter::once(line_text.len()))
                    .collect();
                let orig_chars = orig_char_to_byte.len().saturating_sub(1);
                for (s, e, fg, bg, attrs, ul_style, ul_color) in line_spans {
                    let sb = orig_char_to_byte[s.min(orig_chars)];
                    let eb = orig_char_to_byte[e.min(orig_chars)];
                    let cs = line_text[..sb].nfc().count().min(max_chars);
                    let ce = line_text[..eb].nfc().count().min(max_chars);
                    if ce > cs {
                        all_spans.push((
                            block_char_offset + cs,
                            block_char_offset + ce,
                            fg,
                            bg,
                            attrs,
                            ul_style,
                            ul_color,
                        ));
                    }
                }
            }
            block.push_str(&normalized);
            block_char_offset += max_chars;

            if trailing_newline || r_idx + 1 < rows.len() {
                block.push('\n');
                block_char_offset += 1;
            }
        }

        (block, all_spans)
    }

    fn refresh_damaged_rows(
        &self,
        env: &Env,
        backend: &dyn VtBackend,
        damage: &DamageRegion,
        cols: u16,
    ) -> Result<()> {
        let start_row = damage.start_row;
        let end_row = damage.end_row;

        if end_row <= start_row {
            return Ok(());
        }

        let all_rows = backend.get_screen_rows_batch(start_row, end_row);

        for (idx, row_cells) in all_rows.iter().enumerate() {
            let row = start_row as i32 + idx as i32;
            let linenr = self.row_to_linenr(row);
            self.goto_line(env, linenr)?;

            let line_start: i64 = env.call("point", [])?.into_rust()?;
            let line_end = env.call("line-end-position", [])?;

            let vtermrs_sym = env.intern("vtermrs")?;
            let t_sym = env.intern("t")?;
            env.call(
                "remove-overlays",
                [line_start.into_lisp(env)?, line_end, vtermrs_sym, t_sym],
            )?;
            env.call("delete-region", [line_start.into_lisp(env)?, line_end])?;

            self.render_line_from_cells(env, row_cells, cols)?;
        }

        Ok(())
    }

    fn refresh_screen_overlay(
        &self,
        env: &Env,
        backend: &dyn VtBackend,
        rows: i32,
        cols: u16,
    ) -> Result<()> {
        let nil = env.intern("nil")?;
        let vtermrs_sym = env.intern("vtermrs")?;
        let img_sym = env.intern("vtermrs-image")?;
        let t_sym = env.intern("t")?;
        env.call("remove-overlays", [nil, nil, vtermrs_sym, t_sym])?;
        env.call("remove-overlays", [nil, nil, img_sym, t_sym])?;
        env.call("erase-buffer", [])?;

        let all_rows = backend.get_screen_rows_batch(0, rows as u16);
        for (row_idx, row_cells) in all_rows.iter().enumerate() {
            self.render_line_from_cells(env, row_cells, cols)?;
            if row_idx < rows as usize - 1 {
                env.call("insert", ["\n".into_lisp(env)?])?;
            }
        }

        Ok(())
    }

    /// Batch pre-rendering for alt screen: 3 + N funcalls (vs ~96 for row-by-row)
    pub fn apply_prerendered_frame(&mut self, env: &Env, backend: &dyn VtBackend) -> Result<()> {
        let frame = self.prerender_frame(backend);

        env.call("erase-buffer", [])?;
        let nil = env.intern("nil")?;
        let t_sym = env.intern("t")?;
        let vtermrs_sym = env.intern("vtermrs")?;
        let img_sym = env.intern("vtermrs-image")?;
        env.call("remove-overlays", [nil, nil, vtermrs_sym, t_sym])?;
        env.call("remove-overlays", [nil, nil, img_sym, t_sym])?;
        env.call("insert", [frame.text.as_str().into_lisp(env)?])?;

        // prerender_frame emits 0-based character offsets; convert directly to
        // 1-based Emacs buffer positions (O(1) per span, safe for CJK/emoji).
        let total_chars = frame.text.chars().count();
        let face_sym = env.intern("face")?;
        for (start, end, face_str) in &frame.spans {
            if !face_str.is_empty() {
                let face = self.parse_face_string(env, face_str)?;
                if face.is_not_nil() {
                    let c_start = (*start).min(total_chars);
                    let c_end = (*end).min(total_chars);
                    if c_end > c_start {
                        let start_pos = (c_start + 1) as i64;
                        let end_pos = (c_end + 1) as i64;
                        env.call(
                            "put-text-property",
                            [
                                start_pos.into_lisp(env)?,
                                end_pos.into_lisp(env)?,
                                face_sym,
                                face,
                            ],
                        )?;
                    }
                }
            }
        }

        Ok(())
    }

    fn refresh_screen_text_property(
        &self,
        env: &Env,
        backend: &dyn VtBackend,
        rows: i32,
        cols: u16,
    ) -> Result<()> {
        let mut text = String::with_capacity((rows as usize) * (cols as usize + 1));
        let mut spans: Vec<(
            usize,
            usize,
            Color,
            Color,
            CellAttrs,
            UnderlineStyle,
            Option<Color>,
        )> = Vec::new();

        let all_rows = backend.get_screen_rows_batch(0, rows as u16);

        let mut char_pos = 0usize;
        for (row_idx, row_cells) in all_rows.iter().enumerate() {
            let mut col = 0usize;
            let mut span_start = char_pos;
            let mut last_fg = Color::Default;
            let mut last_bg = Color::Default;
            let mut last_attrs = CellAttrs::empty();
            let mut last_ul_style = UnderlineStyle::None;
            let mut last_ul_color: Option<Color> = None;
            let mut first_cell = true;

            while col < row_cells.len() && col < cols as usize {
                let cell = &row_cells[col];

                let is_jamo = cell.char_count > 0 && is_hangul_jamo(cell.chars[0]);
                if !is_jamo && cell.width == 0 {
                    col += 1;
                    continue;
                }

                if !first_cell
                    && (cell.fg != last_fg
                        || cell.bg != last_bg
                        || cell.attrs != last_attrs
                        || cell.underline_style != last_ul_style
                        || cell.underline_color != last_ul_color)
                {
                    if char_pos > span_start {
                        spans.push((
                            span_start,
                            char_pos,
                            last_fg.clone(),
                            last_bg.clone(),
                            last_attrs,
                            last_ul_style,
                            last_ul_color.clone(),
                        ));
                    }
                    span_start = char_pos;
                }

                last_fg = cell.fg.clone();
                last_bg = cell.bg.clone();
                last_attrs = cell.attrs;
                last_ul_style = cell.underline_style;
                last_ul_color = cell.underline_color.clone();
                first_cell = false;

                char_pos += Self::append_cell_chars(cell, &mut text);

                col += cell.width.max(1) as usize;
            }

            if char_pos > span_start {
                spans.push((
                    span_start,
                    char_pos,
                    last_fg.clone(),
                    last_bg.clone(),
                    last_attrs,
                    last_ul_style,
                    last_ul_color.clone(),
                ));
            }

            if row_idx < (rows as usize).saturating_sub(1) {
                text.push('\n');
                char_pos += 1;
            }
        }

        env.call("erase-buffer", [])?;
        let nil = env.intern("nil")?;
        let t_sym = env.intern("t")?;
        let vtermrs_sym = env.intern("vtermrs")?;
        let img_sym = env.intern("vtermrs-image")?;
        env.call("remove-overlays", [nil, nil, vtermrs_sym, t_sym])?;
        env.call("remove-overlays", [nil, nil, img_sym, t_sym])?;
        env.call("insert", [text.as_str().into_lisp(env)?])?;

        let face_sym = env.intern("face")?;
        for (c_start, c_end, fg, bg, attrs, ul_style, ul_color) in spans {
            let face =
                self.build_face_with_underline(env, &fg, &bg, &attrs, &ul_style, &ul_color)?;
            if face.is_not_nil() && c_end > c_start {
                let start_pos = (c_start + 1) as i64;
                let end_pos = (c_end + 1) as i64;
                env.call(
                    "put-text-property",
                    [
                        start_pos.into_lisp(env)?,
                        end_pos.into_lisp(env)?,
                        face_sym,
                        face,
                    ],
                )?;
            }
        }

        Ok(())
    }

    fn refresh_damaged_rows_text_property(
        &mut self,
        env: &Env,
        backend: &dyn VtBackend,
        damage: &DamageRegion,
        cols: u16,
    ) -> Result<()> {
        let start_row = damage.start_row as i32;
        let end_row = damage.end_row as i32;

        if end_row <= start_row {
            return Ok(());
        }

        // Batch contiguous multi-row updates into a single delete-region + insert FFI call
        // instead of per-row goto_line/delete-region/insert loops (cuts 24-row FFI calls ~20x).
        if end_row - start_row > 1 {
            return self.refresh_damaged_screen_rows(
                env,
                backend,
                damage,
                backend.get_rows() as i64,
                cols,
            );
        }

        let vtermrs_sym = env.intern("vtermrs")?;
        for row in start_row..end_row {
            let linenr = self.row_to_linenr(row);
            self.goto_line(env, linenr)?;

            let line_start: i64 = env.call("point", [])?.into_rust()?;
            let line_end: i64 = env.call("line-end-position", [])?.into_rust()?;

            // Clear any stale overlays from prior full redraws (e.g. after find/htop)
            // as well as existing text properties on this row before replacing its text.
            if line_end >= line_start {
                env.call(
                    "remove-overlays",
                    [
                        line_start.into_lisp(env)?,
                        line_end.into_lisp(env)?,
                        vtermrs_sym,
                        true.into_lisp(env)?,
                    ],
                )?;
            }
            if line_end > line_start {
                env.call(
                    "remove-text-properties",
                    [
                        line_start.into_lisp(env)?,
                        line_end.into_lisp(env)?,
                        env.call("list", [env.intern("face")?, env.intern("nil")?])?,
                    ],
                )?;
                env.call(
                    "delete-region",
                    [line_start.into_lisp(env)?, line_end.into_lisp(env)?],
                )?;
            }

            let rows = backend.get_screen_rows_batch(row as u16, (row + 1) as u16);
            let (text, spans) = Self::build_rows_block_text_and_spans(&rows, cols, false);
            env.call("insert", [text.as_str().into_lisp(env)?])?;

            // Fetch point-max AFTER insert so newly typed text on the last line is never clipped.
            let new_point_max: i64 = env.call("point-max", [])?.into_rust()?;
            let row_start = line_start as usize;
            for (start, end, fg, bg, attrs, ul_style, ul_color) in spans {
                let face =
                    self.build_face_with_underline(env, &fg, &bg, &attrs, &ul_style, &ul_color)?;
                if face.is_not_nil() {
                    let start_pos = ((row_start + start) as i64).min(new_point_max);
                    let end_pos = ((row_start + end) as i64).min(new_point_max);

                    if start_pos >= end_pos {
                        continue;
                    }

                    env.call(
                        "put-text-property",
                        [
                            start_pos.into_lisp(env)?,
                            end_pos.into_lisp(env)?,
                            env.intern("face")?,
                            face,
                        ],
                    )?;
                }
            }
        }

        Ok(())
    }

    fn render_row_text_property(
        &self,
        backend: &dyn VtBackend,
        row: i32,
        cols: u16,
    ) -> (String, Vec<(usize, usize, Color, Color, CellAttrs)>) {
        let rows = backend.get_rows_batch(row, row + 1);
        if let Some(row_cells) = rows.into_iter().next() {
            self.render_cells_text_property(&row_cells, cols)
        } else {
            (String::new(), Vec::new())
        }
    }

    fn render_cells_text_property(
        &self,
        row_cells: &[Cell],
        cols: u16,
    ) -> (String, Vec<(usize, usize, Color, Color, CellAttrs)>) {
        use unicode_width::UnicodeWidthChar;

        let mut text = String::with_capacity(cols as usize);
        let mut spans: Vec<(usize, usize, Color, Color, CellAttrs)> = Vec::new();

        let mut col = 0usize;
        let mut pos = 0usize;
        let mut span_start = 0usize;
        let mut last_fg = Color::Default;
        let mut last_bg = Color::Default;
        let mut last_attrs = CellAttrs::empty();
        let mut first_cell = true;

        let mut skip_next = false;
        while col < row_cells.len() && col < cols as usize {
            let cell = &row_cells[col];

            // Skip continuation cells: width=0 only (preserve NFD Hangul jamo)
            let is_jamo = cell.char_count > 0 && is_hangul_jamo(cell.chars[0]);
            if !is_jamo && cell.width == 0 {
                skip_next = false;
                col += 1;
                continue;
            }

            // If previous was wide char, check if this is a continuation cell
            if skip_next {
                skip_next = false;
                // Only skip if this looks like a true continuation cell (char_count=0 or null char)
                if cell.char_count == 0 || (cell.char_count == 1 && cell.chars[0] == '\0') {
                    col += 1;
                    continue;
                }
                // Otherwise, it's a real character (including space) - don't skip
            }

            if !first_cell && (cell.fg != last_fg || cell.bg != last_bg || cell.attrs != last_attrs)
            {
                if pos > span_start {
                    spans.push((
                        span_start,
                        pos,
                        last_fg.clone(),
                        last_bg.clone(),
                        last_attrs,
                    ));
                }
                span_start = pos;
            }

            last_fg = cell.fg.clone();
            last_bg = cell.bg.clone();
            last_attrs = cell.attrs;
            first_cell = false;

            if cell.char_count == 0 {
                text.push(' ');
                pos += 1;
            } else {
                for i in 0..cell.char_count as usize {
                    let ch = if cell.chars[i] == '\0' {
                        ' '
                    } else {
                        cell.chars[i]
                    };
                    text.push(ch);
                    pos += 1;
                    if i == 0 && ch.width().unwrap_or(1) > 1 {
                        skip_next = true;
                    }
                }
            }

            col += 1;
        }

        if pos > span_start {
            spans.push((span_start, pos, last_fg, last_bg, last_attrs));
        }

        let (normalized_text, normalized_spans) = normalize_text_with_spans(&text, spans);

        (normalized_text, normalized_spans)
    }

    fn delete_overlays_in_region(&self, env: &Env, start_row: i32, end_row: i32) -> Result<()> {
        let start_linenr = self.row_to_linenr(start_row);
        let end_linenr = self.row_to_linenr(end_row);

        self.goto_line(env, start_linenr)?;
        let start_pos = env.call("point", [])?;

        self.goto_line(env, end_linenr)?;
        let end_pos = env.call("line-end-position", [])?;

        let vtermrs_sym = env.intern("vtermrs")?;
        let t_sym = env.intern("t")?;
        env.call("remove-overlays", [start_pos, end_pos, vtermrs_sym, t_sym])?;
        Ok(())
    }

    fn refresh_lines(
        &self,
        env: &Env,
        backend: &dyn VtBackend,
        start_row: i32,
        end_row: i32,
        cols: u16,
    ) -> Result<()> {
        let height = backend.get_rows() as i32;
        for row in start_row..end_row {
            self.render_line(env, backend, row, cols)?;
            if row < height - 1 {
                env.call("insert", ["\n".into_lisp(env)?])?;
            }
        }
        Ok(())
    }

    fn refresh_lines_with_newlines(
        &self,
        env: &Env,
        backend: &dyn VtBackend,
        start_row: i32,
        end_row: i32,
        cols: u16,
        newline_count: i64,
    ) -> Result<()> {
        let _num_rows = end_row - start_row;
        for (i, row) in (start_row..end_row).enumerate() {
            self.render_line(env, backend, row, cols)?;
            if (i as i64) < newline_count {
                env.call("insert", ["\n".into_lisp(env)?])?;
            }
        }
        Ok(())
    }

    /// If the renderer thinks the buffer is initialized, but the Emacs buffer
    /// was externally emptied (point-min == point-max), force a full re-render
    /// so we never leave a permanent blank screen.
    fn check_buffer_empty_desync(&mut self, env: &Env, height: i64) -> Result<()> {
        if self.initialized && height > 0 {
            let pmin: i64 = env.call("point-min", [])?.into_rust()?;
            let pmax: i64 = env.call("point-max", [])?.into_rust()?;
            if pmin == pmax {
                self.initialized = false;
                self.sb_current = 0;
                self.prev_rows.clear();
                self.buffer_lines.set(None);
            }
        }
        Ok(())
    }

    fn goto_line(&self, env: &Env, linenr: i64) -> Result<()> {
        if let Some(lines) = self.buffer_lines.get() {
            if linenr <= lines && linenr > lines / 2 {
                env.call("goto-char", [env.call("point-max", [])?])?;
                env.call("forward-line", [(linenr - lines).into_lisp(env)?])?;
                return Ok(());
            }
        }
        env.call("goto-char", [env.call("point-min", [])?])?;
        if linenr > 1 {
            let rem: i64 = env
                .call("forward-line", [(linenr - 1).into_lisp(env)?])?
                .into_rust()?;
            let missing = if !env.call("bolp", [])?.is_not_nil()
                && env.call("eobp", [])?.is_not_nil()
            {
                rem + 1
            } else {
                rem
            };
            if missing > 0 {
                self.buffer_lines.set(None);
                env.call("goto-char", [env.call("point-max", [])?])?;
                let newlines = "\n".repeat(missing as usize);
                env.call("insert", [newlines.as_str().into_lisp(env)?])?;
            }
        }
        Ok(())
    }

    /// Move to `target_linenr` incrementally from `current_line` when moving
    /// forward in ascending row loops, avoiding O(changed_rows * scrollback)
    /// repeated scans from `(point-min)` on every frame.
    fn goto_line_incremental(
        &self,
        env: &Env,
        current_line: &mut Option<i64>,
        target_linenr: i64,
    ) -> Result<()> {
        match *current_line {
            Some(cur) if target_linenr >= cur => {
                let delta = target_linenr - cur;
                let rem: i64 = env
                    .call("forward-line", [delta.into_lisp(env)?])?
                    .into_rust()?;
                let missing = if delta > 0
                    && !env.call("bolp", [])?.is_not_nil()
                    && env.call("eobp", [])?.is_not_nil()
                {
                    rem + 1
                } else {
                    rem
                };
                if missing > 0 {
                    env.call("goto-char", [env.call("point-max", [])?])?;
                    let newlines = "\n".repeat(missing as usize);
                    env.call("insert", [newlines.as_str().into_lisp(env)?])?;
                }
            }
            _ => {
                self.goto_line(env, target_linenr)?;
            }
        }
        *current_line = Some(target_linenr);
        Ok(())
    }

    fn delete_lines(&self, env: &Env, count: i64) -> Result<()> {
        if count <= 0 {
            return Ok(());
        }
        let start: i64 = env.call("point", [])?.into_rust()?;
        env.call("forward-line", [count.into_lisp(env)?])?;
        let end: i64 = env.call("point", [])?.into_rust()?;
        env.call(
            "delete-region",
            [start.into_lisp(env)?, end.into_lisp(env)?],
        )?;
        Ok(())
    }

    fn adjust_cursor(
        &mut self,
        env: &Env,
        backend: &dyn VtBackend,
        cursor: CursorPos,
    ) -> Result<()> {
        let rows = backend.get_rows();
        if rows == 0 {
            return Ok(());
        }
        let clamped_row = cursor.row.min(rows - 1);
        let row_idx = clamped_row as usize;

        // If a previous row had trailing spaces padded for cursor alignment and
        // the cursor has now moved to a different row, invalidate that old row's
        // diff cache once so the next diff pass reconciles it without per-frame oscillation.
        if let Some(prev_padded) = self.last_padded_row {
            if prev_padded != row_idx {
                if let Some(slot) = self.prev_rows.get_mut(prev_padded) {
                    *slot = None;
                }
                self.last_padded_row = None;
            }
        }

        let linenr = self.row_to_linenr(clamped_row as i32);
        self.goto_line(env, linenr)?;

        if cursor.col > 0 {
            let row_cells = backend.get_screen_line(clamped_row);
            let target_col = (cursor.col as usize).min(row_cells.len());
            let mut prefix = String::with_capacity(target_col * 2);
            let mut col = 0usize;
            while col < target_col {
                let cell = &row_cells[col];
                let is_jamo = cell.char_count > 0 && is_hangul_jamo(cell.chars[0]);
                if !is_jamo && cell.width == 0 {
                    col += 1;
                    continue;
                }
                // Use append_cell_chars so multi-codepoint clusters (>6 chars via extra_chars)
                // match the exact buffer text inserted by the renderer.
                Self::append_cell_chars(cell, &mut prefix);
                col += if is_jamo {
                    1
                } else {
                    (cell.width as usize).max(1)
                };
            }
            let char_offset = prefix.nfc().count();
            if char_offset > 0 {
                let line_start: i64 = env.call("point", [])?.into_rust()?;
                let line_end: i64 = env.call("line-end-position", [])?.into_rust()?;
                let line_len = (line_end - line_start).max(0) as usize;
                if char_offset > line_len {
                    // Pad trailing spaces on the cursor row when diff renderers trimmed
                    // them so cursor stays at the exact column (e.g. "ls " or indented empty lines).
                    // Track `last_padded_row` instead of XOR-mutating `prev.hash` so diff renderers
                    // do not oscillate every frame while the cursor remains on this row.
                    let pad = char_offset - line_len;
                    let pad_str = " ".repeat(pad);
                    env.call("goto-char", [line_end.into_lisp(env)?])?;
                    env.call("insert", [pad_str.as_str().into_lisp(env)?])?;
                    self.last_padded_row = Some(row_idx);
                }
                let target_pos = line_start + char_offset as i64;
                env.call("goto-char", [target_pos.into_lisp(env)?])?;
            }
        }

        Ok(())
    }

    fn render_line(&self, env: &Env, backend: &dyn VtBackend, row: i32, cols: u16) -> Result<()> {
        let rows = backend.get_rows_batch(row, row + 1);
        let row_cells = match rows.into_iter().next() {
            Some(cells) => cells,
            None => return Ok(()),
        };

        self.render_line_from_cells(env, &row_cells, cols)
    }

    fn render_line_from_cells(&self, env: &Env, row_cells: &[Cell], cols: u16) -> Result<()> {
        if row_cells.is_empty() {
            return Ok(());
        }

        let bounded: Vec<Cell> = row_cells.iter().take(cols as usize).cloned().collect();
        let (text, spans) = Self::build_rows_block_text_and_spans(&[bounded], cols, false);
        let max_chars = text.chars().count();

        let start_pos: i64 = env.call("point", [])?.into_rust()?;
        if !text.is_empty() {
            env.call("insert", [text.as_str().into_lisp(env)?])?;
        }

        // Apply text properties (ghostel-style: 1 FFI call/span, zero overlay overhead)
        let face_sym = env.intern("face")?;
        for (span_start, span_end, fg, bg, attrs, ul_style, ul_color) in spans {
            let clamped_start = span_start.min(max_chars);
            let clamped_end = span_end.min(max_chars);
            if clamped_end <= clamped_start {
                continue;
            }
            let face =
                self.build_face_with_underline(env, &fg, &bg, &attrs, &ul_style, &ul_color)?;
            if face.is_not_nil() {
                let prop_start = start_pos + clamped_start as i64;
                let prop_end = start_pos + clamped_end as i64;
                env.call(
                    "put-text-property",
                    [
                        prop_start.into_lisp(env)?,
                        prop_end.into_lisp(env)?,
                        face_sym,
                        face,
                    ],
                )?;
            }
        }

        Ok(())
    }

    fn create_overlay(
        &self,
        env: &Env,
        start: i64,
        end: i64,
        cell: &crate::backend::Cell,
    ) -> Result<()> {
        let face = self.build_face_with_underline(
            env,
            &cell.fg,
            &cell.bg,
            &cell.attrs,
            &cell.underline_style,
            &cell.underline_color,
        )?;
        if face.is_not_nil() {
            let overlay = env.call("make-overlay", [start.into_lisp(env)?, end.into_lisp(env)?])?;
            env.call("overlay-put", [overlay, env.intern("face")?, face])?;
            env.call(
                "overlay-put",
                [overlay, env.intern("vtermrs")?, true.into_lisp(env)?],
            )?;
        }
        Ok(())
    }

    fn is_eol(&self, backend: &dyn VtBackend, row: i32, start_col: u16, cols: u16) -> bool {
        let mut col = start_col;
        while col < cols {
            let cell = backend.get_cell(row, col);
            if cell.char() != '\0' {
                return false;
            }
            col += cell.width.max(1) as u16;
        }
        true
    }

    fn compare_cells(&self, a: &crate::backend::Cell, b: &crate::backend::Cell) -> bool {
        a.fg == b.fg
            && a.bg == b.bg
            && a.attrs == b.attrs
            && a.underline_style == b.underline_style
            && a.underline_color == b.underline_color
    }

    fn build_face<'a>(
        &self,
        env: &'a Env,
        fg: &Color,
        bg: &Color,
        attrs: &CellAttrs,
    ) -> Result<Value<'a>> {
        self.build_face_with_underline(env, fg, bg, attrs, &UnderlineStyle::None, &None)
    }

    pub(crate) fn build_face_with_underline<'a>(
        &self,
        env: &'a Env,
        fg: &Color,
        bg: &Color,
        attrs: &CellAttrs,
        underline_style: &UnderlineStyle,
        underline_color: &Option<Color>,
    ) -> Result<Value<'a>> {
        let mut props: Vec<Value> = Vec::with_capacity(16);

        let is_conceal = attrs.contains(CellAttrs::CONCEAL);
        let is_reverse = attrs.contains(CellAttrs::REVERSE);

        if is_conceal && is_reverse {
            // SGR 8 (conceal) + SGR 7 (reverse): effective bg is original fg
            // (or default fg), and concealed glyph matches that effective bg.
            let conceal_color = if let Some(fg_val) = self.color_to_value(env, fg)? {
                Some(fg_val)
            } else {
                env.call("vtermrs--default-fg-color", [])
                    .ok()
                    .filter(|v| v.is_not_nil())
            };
            if let Some(c_val) = conceal_color {
                props.push(env.intern(":foreground")?);
                props.push(c_val);
                props.push(env.intern(":background")?);
                props.push(c_val);
            }
        } else {
            if is_conceal {
                let conceal_fg = if let Some(bg_val) = self.color_to_value(env, bg)? {
                    Some(bg_val)
                } else {
                    env.call("vtermrs--default-bg-color", [])
                        .ok()
                        .filter(|v| v.is_not_nil())
                };
                if let Some(fg_val) = conceal_fg {
                    props.push(env.intern(":foreground")?);
                    props.push(fg_val);
                }
            } else if let Some(fg_val) = self.color_to_value(env, fg)? {
                props.push(env.intern(":foreground")?);
                if attrs.contains(CellAttrs::DIM) {
                    if let Ok(hex) = fg_val.into_rust::<String>() {
                        if let Some(dimmed) = Self::dim_hex_color(&hex) {
                            props.push(dimmed.into_lisp(env)?);
                        } else {
                            props.push(fg_val);
                        }
                    } else {
                        props.push(fg_val);
                    }
                } else {
                    props.push(fg_val);
                }
            } else if attrs.contains(CellAttrs::DIM) {
                props.push(env.intern(":foreground")?);
                props.push(Self::dim_default_color(env)?);
            }

            if let Some(bg_val) = self.color_to_value(env, bg)? {
                props.push(env.intern(":background")?);
                props.push(bg_val);
            }
        }

        if attrs.contains(CellAttrs::BOLD) {
            props.push(env.intern(":weight")?);
            props.push(env.intern("bold")?);
        } else if attrs.contains(CellAttrs::DIM) {
            props.push(env.intern(":weight")?);
            props.push(env.intern("light")?);
        }

        if attrs.contains(CellAttrs::ITALIC) {
            props.push(env.intern(":slant")?);
            props.push(env.intern("italic")?);
        }

        if underline_style.is_underlined() || attrs.contains(CellAttrs::UNDERLINE) {
            let style = if underline_style.is_underlined() {
                *underline_style
            } else {
                UnderlineStyle::Single
            };
            props.push(env.intern(":underline")?);
            if style == UnderlineStyle::Single
                && matches!(underline_color, None | Some(Color::Default))
            {
                props.push(env.intern("t")?);
            } else {
                let mut ul_props: Vec<Value> = Vec::with_capacity(4);
                if let Some(ref uc) = underline_color {
                    if let Some(uc_val) = self.color_to_value(env, uc)? {
                        ul_props.push(env.intern(":color")?);
                        ul_props.push(uc_val);
                    }
                }
                let style_sym = match style {
                    UnderlineStyle::Single => Some("line"),
                    UnderlineStyle::Double => Some("double-line"),
                    UnderlineStyle::Curly => Some("wave"),
                    UnderlineStyle::Dotted => Some("dots"),
                    UnderlineStyle::Dashed => Some("dashes"),
                    UnderlineStyle::None => None,
                };
                if let Some(style_sym) = style_sym {
                    ul_props.push(env.intern(":style")?);
                    ul_props.push(env.intern(style_sym)?);
                }
                if ul_props.is_empty() {
                    props.push(env.intern("t")?);
                } else {
                    props.push(env.call("list", &ul_props)?);
                }
            }
        }

        if attrs.contains(CellAttrs::STRIKE) {
            props.push(env.intern(":strike-through")?);
            props.push(env.intern("t")?);
        }

        if attrs.contains(CellAttrs::OVERLINE) {
            props.push(env.intern(":overline")?);
            props.push(env.intern("t")?);
        }

        if is_reverse && !is_conceal {
            props.push(env.intern(":inverse-video")?);
            props.push(env.intern("t")?);
        }

        if props.is_empty() {
            return env.intern("nil");
        }

        env.call("list", &props)
    }

    fn dim_hex_color(hex: &str) -> Option<String> {
        let bytes = hex.as_bytes();
        if bytes.len() != 7 || bytes[0] != b'#' {
            return None;
        }
        let r = u8::from_str_radix(&hex[1..3], 16).ok()?;
        let g = u8::from_str_radix(&hex[3..5], 16).ok()?;
        let b = u8::from_str_radix(&hex[5..7], 16).ok()?;
        let buf = rgb_to_hex_buf(
            ((r as u16) * 2 / 3) as u8,
            ((g as u16) * 2 / 3) as u8,
            ((b as u16) * 2 / 3) as u8,
        );
        Some(unsafe { std::str::from_utf8_unchecked(&buf) }.to_string())
    }

    fn color_to_value<'a>(&self, env: &'a Env, color: &Color) -> Result<Option<Value<'a>>> {
        match color {
            Color::Default => Ok(None),
            Color::Indexed(idx) => {
                // Consult buffer-local OSC 4 custom palette override first if set,
                // then fall back to Rust ANSI_PALETTE (synced via vtermrs--set-ansi-palette)
                // and xterm 256-color math.
                if let Ok(sym) = env.intern("vtermrs--custom-palette") {
                    if env
                        .call("boundp", [sym])
                        .map(|v| v.is_not_nil())
                        .unwrap_or(false)
                    {
                        if let Ok(pal) = env.call("symbol-value", [sym]) {
                            if env
                                .call("vectorp", [pal])
                                .map(|v| v.is_not_nil())
                                .unwrap_or(false)
                            {
                                let len: i64 = env
                                    .call("length", [pal])
                                    .and_then(|v| v.into_rust())
                                    .unwrap_or(0);
                                if (*idx as i64) < len {
                                    if let Ok(entry) =
                                        env.call("aref", [pal, (*idx as i64).into_lisp(env)?])
                                    {
                                        if let Ok(s) = entry.into_rust::<String>() {
                                            if !s.is_empty() {
                                                return Ok(Some(s.into_lisp(env)?));
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                let i = *idx as i32;
                if i < 16 {
                    let palette = ANSI_PALETTE.read();
                    Ok(Some(palette[i as usize].as_str().into_lisp(env)?))
                } else if i < 232 {
                    let idx = i - 16;
                    let r = idx / 36;
                    let g = (idx % 36) / 6;
                    let b = idx % 6;
                    let buf = rgb_to_hex_buf(
                        if r == 0 { 0 } else { (55 + r * 40) as u8 },
                        if g == 0 { 0 } else { (55 + g * 40) as u8 },
                        if b == 0 { 0 } else { (55 + b * 40) as u8 },
                    );
                    let s = unsafe { std::str::from_utf8_unchecked(&buf) };
                    Ok(Some(s.into_lisp(env)?))
                } else {
                    let gray = (8 + (i - 232) * 10) as u8;
                    let buf = rgb_to_hex_buf(gray, gray, gray);
                    let s = unsafe { std::str::from_utf8_unchecked(&buf) };
                    Ok(Some(s.into_lisp(env)?))
                }
            }
            Color::Rgb(r, g, b) => {
                let buf = rgb_to_hex_buf(*r, *g, *b);
                let s = unsafe { std::str::from_utf8_unchecked(&buf) };
                Ok(Some(s.into_lisp(env)?))
            }
        }
    }

    /// The color of faint text that has no color of its own.
    fn dim_default_color(env: &Env) -> Result<Value<'_>> {
        match env.call("vtermrs--default-dim-color", []) {
            Ok(color) => Ok(color),
            // An older vtermrs.el does not have this function.
            Err(_) => "#808080".into_lisp(env),
        }
    }

    fn color_to_string(&self, color: &Color) -> Option<String> {
        Self::color_to_string_static(color)
    }

    pub fn build_face_string_static(fg: &Color, bg: &Color, attrs: &CellAttrs) -> String {
        Self::build_face_string_with_underline(fg, bg, attrs, &UnderlineStyle::None, &None)
    }

    pub fn build_face_string_with_underline(
        fg: &Color,
        bg: &Color,
        attrs: &CellAttrs,
        underline_style: &UnderlineStyle,
        underline_color: &Option<Color>,
    ) -> String {
        let mut parts = Vec::new();

        let color_token = |color: &Color| -> Option<String> {
            match color {
                Color::Indexed(idx) => Some(format!("idx:{}", idx)),
                _ => Self::color_to_string_static(color),
            }
        };

        let is_conceal = attrs.contains(CellAttrs::CONCEAL);
        let is_reverse = attrs.contains(CellAttrs::REVERSE);

        if is_conceal && is_reverse {
            let token = color_token(fg).unwrap_or_else(|| "fg:default".to_string());
            parts.push(format!(":foreground \"{}\"", token));
            parts.push(format!(":background \"{}\"", token));
        } else {
            if is_conceal {
                if let Some(bg_str) = color_token(bg) {
                    parts.push(format!(":foreground \"{}\"", bg_str));
                } else {
                    parts.push(":foreground \"bg:default\"".to_string());
                }
            } else if let Some(fg_str) = color_token(fg) {
                let fg_out = if attrs.contains(CellAttrs::DIM) {
                    if let Some(rest) = fg_str.strip_prefix("idx:") {
                        format!("dim-idx:{}", rest)
                    } else {
                        Self::dim_hex_color(&fg_str).unwrap_or(fg_str)
                    }
                } else {
                    fg_str
                };
                parts.push(format!(":foreground \"{}\"", fg_out));
            } else if attrs.contains(CellAttrs::DIM) {
                parts.push(":foreground \"dim-fg:default\"".to_string());
            }
            if let Some(bg_str) = color_token(bg) {
                parts.push(format!(":background \"{}\"", bg_str));
            }
        }
        if attrs.contains(CellAttrs::BOLD) {
            parts.push(":weight bold".to_string());
        } else if attrs.contains(CellAttrs::DIM) {
            parts.push(":weight light".to_string());
        }
        if attrs.contains(CellAttrs::ITALIC) {
            parts.push(":slant italic".to_string());
        }

        // Underline with style and color support
        if underline_style.is_underlined() || attrs.contains(CellAttrs::UNDERLINE) {
            let style = if underline_style.is_underlined() {
                *underline_style
            } else {
                UnderlineStyle::Single
            };

            let style_str = match style {
                UnderlineStyle::None => "",
                UnderlineStyle::Single => "line",
                UnderlineStyle::Double => "double-line",
                UnderlineStyle::Curly => "wave",
                UnderlineStyle::Dotted => "dots",
                UnderlineStyle::Dashed => "dashes",
            };

            let ul_color_token = |color: &Color| -> Option<String> {
                match color {
                    Color::Indexed(idx) => Some(format!("idx:{}", idx)),
                    _ => Self::color_to_string_static(color),
                }
            };

            match (style_str, underline_color) {
                ("", _) => {}
                ("line", None) | ("line", Some(Color::Default)) => {
                    parts.push(":underline t".to_string())
                }
                (s, None) | (s, Some(Color::Default)) => {
                    parts.push(format!(":underline (:style {})", s))
                }
                ("line", Some(color)) => {
                    if let Some(color_str) = ul_color_token(color) {
                        parts.push(format!(":underline (:color \"{}\")", color_str));
                    } else {
                        parts.push(":underline t".to_string());
                    }
                }
                (s, Some(color)) => {
                    if let Some(color_str) = ul_color_token(color) {
                        parts.push(format!(
                            ":underline (:color \"{}\" :style {})",
                            color_str, s
                        ));
                    } else {
                        parts.push(format!(":underline (:style {})", s));
                    }
                }
            }
        }

        if attrs.contains(CellAttrs::STRIKE) {
            parts.push(":strike-through t".to_string());
        }
        if attrs.contains(CellAttrs::OVERLINE) {
            parts.push(":overline t".to_string());
        }
        if is_reverse && !is_conceal {
            parts.push(":inverse-video t".to_string());
        }

        parts.join(" ")
    }

    fn color_to_string_static(color: &Color) -> Option<String> {
        match color {
            Color::Default => None,
            Color::Indexed(idx) => {
                let i = *idx as i32;
                if i < 16 {
                    let palette = ANSI_PALETTE.read();
                    palette.get(i as usize).cloned()
                } else if i < 232 {
                    let idx = i - 16;
                    let r = idx / 36;
                    let g = (idx % 36) / 6;
                    let b = idx % 6;
                    Some(format!(
                        "#{:02X}{:02X}{:02X}",
                        if r == 0 { 0 } else { 55 + r * 40 },
                        if g == 0 { 0 } else { 55 + g * 40 },
                        if b == 0 { 0 } else { 55 + b * 40 }
                    ))
                } else {
                    let gray = 8 + (i - 232) * 10;
                    Some(format!("#{:02X}{:02X}{:02X}", gray, gray, gray))
                }
            }
            Color::Rgb(r, g, b) => Some(format!("#{:02X}{:02X}{:02X}", r, g, b)),
        }
    }

    #[inline]
    fn simple_hash(s: &str) -> u64 {
        xxhash_rust::xxh3::xxh3_64(s.as_bytes())
    }

    /// Append a cell's sanitized, NFC-normalized characters to `out`, returning
    /// the number of `char`s appended (always >= 1 so column alignment and the
    /// 1-line-per-row invariant are never broken by NUL/CR/LF or corrupt char_count).
    fn append_cell_chars(cell: &Cell, out: &mut String) -> usize {
        if cell.char_count == 0 {
            out.push(' ');
            1
        } else if cell.char_count == 1 {
            let ch = match cell.chars[0] {
                '\0' | '\n' | '\r' => ' ',
                c => c,
            };
            out.push(ch);
            1
        } else {
            let count = (cell.char_count as usize).min(cell.chars.len());
            let mut added = 0usize;
            for ch in cell.chars[..count]
                .iter()
                .copied()
                .filter(|&c| c != '\0' && c != '\n' && c != '\r')
                .nfc()
            {
                out.push(ch);
                added += 1;
            }
            if added == 0 {
                out.push(' ');
                1
            } else {
                added
            }
        }
    }

    pub fn render_cells_to_hash(&self, cells: &[Cell]) -> RowHash {
        Self::render_cells_to_hash_static(cells)
    }

    pub fn render_cells_to_hash_static(cells: &[Cell]) -> RowHash {
        let mut content = String::with_capacity(cells.len());
        let mut spans: Vec<(usize, usize, String)> = Vec::new();

        let mut col = 0usize;
        let mut span_start = 0usize;
        let mut char_pos = 0usize;
        let mut last_fg = Color::Default;
        let mut last_bg = Color::Default;
        let mut last_attrs = CellAttrs::empty();
        let mut last_underline_style = UnderlineStyle::None;
        let mut last_underline_color: Option<Color> = None;
        let mut first_cell = true;

        while col < cells.len() {
            let cell = &cells[col];

            let is_jamo = cell.char_count > 0 && is_hangul_jamo(cell.chars[0]);

            if !is_jamo && cell.width == 0 {
                col += 1;
                continue;
            }

            if !first_cell
                && (cell.fg != last_fg
                    || cell.bg != last_bg
                    || cell.attrs != last_attrs
                    || cell.underline_style != last_underline_style
                    || cell.underline_color != last_underline_color)
            {
                let face_str = Self::build_face_string_with_underline(
                    &last_fg,
                    &last_bg,
                    &last_attrs,
                    &last_underline_style,
                    &last_underline_color,
                );
                if !face_str.is_empty() && char_pos > span_start {
                    spans.push((span_start, char_pos, face_str));
                }
                span_start = char_pos;
            }

            last_fg = cell.fg.clone();
            last_bg = cell.bg.clone();
            last_attrs = cell.attrs;
            last_underline_style = cell.underline_style;
            last_underline_color = cell.underline_color.clone();
            first_cell = false;

            char_pos += Self::append_cell_chars(cell, &mut content);

            let step = if is_jamo {
                1
            } else {
                cell.width.max(1) as usize
            };
            col += step;
        }

        let face_str = Self::build_face_string_with_underline(
            &last_fg,
            &last_bg,
            &last_attrs,
            &last_underline_style,
            &last_underline_color,
        );
        if !face_str.is_empty() && char_pos > span_start {
            spans.push((span_start, char_pos, face_str));
        }

        let normalized_content: String = if content.is_ascii() {
            content.clone()
        } else {
            content.nfc().collect()
        };
        if content != normalized_content {
            let orig_char_to_byte: Vec<usize> = content
                .char_indices()
                .map(|(b, _)| b)
                .chain(std::iter::once(content.len()))
                .collect();
            let norm_chars = normalized_content.chars().count();
            spans.retain_mut(|(s, e, _)| {
                let (cs, ce) =
                    remap_char_range_for_nfc(&content, &orig_char_to_byte, norm_chars, *s, *e);
                *s = cs;
                *e = ce;
                *e > *s
            });
        }
        // Preserve trailing spaces that carry visible styling (BCE background fill,
        // reverse-video statuslines in vim/htop, shaded code blocks in claude/codex),
        // and only trim plain ASCII padding spaces (preserving NBSP U+00A0 / CJK U+3000).
        let text_end = normalized_content.trim_end_matches(' ').chars().count();
        let styled_end = spans
            .iter()
            .filter(|(_, _, f)| {
                f.contains(":background")
                    || f.contains(":inverse-video")
                    || f.contains(":underline")
                    || f.contains(":strike-through")
                    || f.contains(":overline")
            })
            .map(|(_, e, _)| *e)
            .max()
            .unwrap_or(0);
        let keep_chars = text_end.max(styled_end);
        let content_trimmed: String = normalized_content.chars().take(keep_chars).collect();
        let max_chars = content_trimmed.chars().count();
        spans.retain_mut(|(s, e, _)| {
            *s = (*s).min(max_chars);
            *e = (*e).min(max_chars);
            *e > *s
        });
        let mut hash = Self::simple_hash(&content_trimmed);
        for (s, e, f) in &spans {
            let span_mix = Self::simple_hash(f).wrapping_mul(0x9e37_79b9_7f4a_7c15)
                ^ ((*s as u64).wrapping_mul(0xbf58_476d_1ce4_e5b9))
                ^ ((*e as u64).wrapping_mul(0x94d0_49bb_1331_11eb));
            hash = hash
                .rotate_left(13)
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                ^ span_mix;
        }

        RowHash {
            hash,
            content: content_trimmed,
            spans,
        }
    }

    pub fn prerender_scrollback_line(
        &self,
        cells: &[Cell],
    ) -> (String, Vec<(usize, usize, String)>) {
        let row_hash = Self::render_cells_to_hash_static(cells);
        (row_hash.content, row_hash.spans)
    }

    pub fn prerender_frame(&self, backend: &dyn VtBackend) -> PrerenderedFrame {
        let rows = backend.get_rows();
        let cols = backend.get_cols();
        let cursor = backend.get_cursor();

        let all_rows = backend.get_screen_rows_batch(0, rows);

        // Avoid Rayon thread-pool dispatch overhead on small screens (< 48 rows);
        // parallelize on large screens (e.g. 100x200).
        let row_hashes: Vec<RowHash> = if all_rows.len() >= 48 {
            all_rows
                .par_iter()
                .map(|row_cells| Self::render_cells_to_hash_static(row_cells))
                .collect()
        } else {
            all_rows
                .iter()
                .map(|row_cells| Self::render_cells_to_hash_static(row_cells))
                .collect()
        };

        // Sequential: merge results (must maintain order)
        let mut text = String::with_capacity((rows as usize) * (cols as usize + 1));
        let mut spans: Vec<(usize, usize, String)> = Vec::new();
        let mut pos = 0usize;

        for (row_idx, row_hash) in row_hashes.iter().enumerate() {
            for (start, end, face_str) in &row_hash.spans {
                spans.push((pos + start, pos + end, face_str.clone()));
            }

            text.push_str(&row_hash.content);
            pos += row_hash.content.chars().count();

            if row_idx + 1 < row_hashes.len() {
                text.push('\n');
                pos += 1;
            }
        }

        PrerenderedFrame {
            text,
            spans,
            cursor: (cursor.row, cursor.col),
            rows,
            cols,
        }
    }

    pub fn render_row_to_hash(&self, backend: &dyn VtBackend, row: i32) -> RowHash {
        let cols = backend.get_cols();
        let row_cells = if let Ok(row_u16) = u16::try_from(row) {
            let end_u16 = row_u16.saturating_add(1);
            let batch = if end_u16 > row_u16 {
                backend.get_screen_rows_batch(row_u16, end_u16)
            } else {
                Vec::new()
            };
            if batch.is_empty() {
                vec![Cell::new(' '); cols as usize]
            } else {
                batch[0].clone()
            }
        } else {
            vec![Cell::new(' '); cols as usize]
        };
        self.render_cells_to_hash(&row_cells)
    }

    fn reconcile_padded_row_damage(&mut self, cursor_row: usize, damage: &DamageRegion) -> DamageRegion {
        let mut eff = damage.clone();
        if let Some(padded_row) = self.last_padded_row {
            if padded_row != cursor_row {
                if let Some(slot) = self.prev_rows.get_mut(padded_row) {
                    *slot = None;
                }
                self.last_padded_row = None;
                let pr = padded_row as u16;
                if eff.end_row <= eff.start_row {
                    eff.start_row = pr;
                    eff.end_row = pr.saturating_add(1);
                } else {
                    eff.start_row = eff.start_row.min(pr);
                    eff.end_row = eff.end_row.max(pr.saturating_add(1));
                }
            }
        }
        eff
    }

    pub(crate) fn prerender_diff(
        &mut self,
        backend: &dyn VtBackend,
        damage: &DamageRegion,
    ) -> Vec<(i32, RowHash)> {
        let rows = backend.get_rows();
        let was_reset = self.prev_rows.len() != rows as usize;
        if was_reset {
            self.prev_rows = vec![None; rows as usize];
        }

        let (start_row, end_row) = if was_reset || damage.is_full_redraw {
            (0i32, rows as i32)
        } else {
            (
                damage.start_row.min(rows) as i32,
                damage.end_row.min(rows) as i32,
            )
        };

        if end_row <= start_row {
            return Vec::new();
        }

        let batch_rows = backend.get_screen_rows_batch(start_row as u16, end_row as u16);

        // Parallel: compute hashes for all damaged rows
        let new_hashes: Vec<(i32, RowHash)> = batch_rows
            .par_iter()
            .enumerate()
            .map(|(idx, row_cells)| {
                let row = start_row + idx as i32;
                let hash = Self::render_cells_to_hash_static(row_cells);
                (row, hash)
            })
            .collect();

        // Sequential: filter changed rows and update cache
        let mut changed_rows = Vec::new();
        for (row, new_hash) in new_hashes {
            let row_idx = match usize::try_from(row) {
                Ok(i) if i < self.prev_rows.len() => i,
                _ => continue,
            };
            let needs_update = match &self.prev_rows[row_idx] {
                Some(prev) => {
                    prev.hash != new_hash.hash
                        || prev.content != new_hash.content
                        || prev.spans != new_hash.spans
                }
                None => true,
            };

            if needs_update {
                // Do not commit self.prev_rows[row_idx] yet; commit only after
                // Emacs buffer/overlay updates succeed so an error cannot leave
                // prev_rows ahead of the visible buffer.
                changed_rows.push((row, new_hash));
            }
        }

        changed_rows
    }

    pub fn render_diff_and_flush_with_scrollback(
        &mut self,
        env: &Env,
        backend: &dyn VtBackend,
        scrollback: &RingScrollback,
        damage: &DamageRegion,
    ) -> Result<()> {
        let height = backend.get_rows() as i64;
        let cols = backend.get_cols();
        let cursor = backend.get_cursor();

        self.begin_frame(env)?;
        self.check_buffer_empty_desync(env, height)?;

        let win = Self::preferred_buffer_window(env)?;
        let saved_point: i64 = env.call("point", [])?.into_rust()?;
        let user_scrolled_up = self.is_user_scrolled_up(env, win)?;

        if !self.initialized {
            self.linenum = height;
            self.sb_current = 0;
            self.buffer_lines.set(None);
            self.prev_rows.clear();
            self.initialized = true;
            if !self.alt_screen && !scrollback.is_empty() {
                self.needs_full_rebuild = true;
            } else {
                let nil = env.intern("nil")?;
                let vtermrs_sym = env.intern("vtermrs")?;
                let img_sym = env.intern("vtermrs-image")?;
                let t_sym = env.intern("t")?;
                env.call("remove-overlays", [nil, nil, vtermrs_sym, t_sym])?;
                env.call("remove-overlays", [nil, nil, img_sym, t_sym])?;
                env.call("erase-buffer", [])?;
                let empty_lines = "\n".repeat(height.saturating_sub(1) as usize);
                if !empty_lines.is_empty() {
                    env.call("insert", [empty_lines.as_str().into_lisp(env)?])?;
                }
                self.needs_full_rebuild = false;
            }
        }

        self.refresh_scrollback_from_ring(
            env,
            backend,
            scrollback,
            damage,
            height,
            cols,
            win,
            user_scrolled_up,
            false,
        )?;

        let eff_damage = self.reconcile_padded_row_damage(cursor.row as usize, damage);
        let changed_rows = self.prerender_diff(backend, &eff_damage);

        if changed_rows.is_empty() {
            if win.is_not_nil() && !user_scrolled_up && !self.alt_screen {
                let screen_start_line = self.sb_current + 1;
                self.goto_line(env, screen_start_line)?;
                let screen_start_pos = env.call("point", [])?;
                env.call("set-window-start", [win, screen_start_pos, env.intern("t")?])?;
            }
            self.park_cursor_or_adjust(env, backend, cursor, user_scrolled_up, saved_point)?;
            return self.end_frame(env, backend);
        }

        let vtermrs_sym = env.intern("vtermrs")?;
        let face_sym = env.intern("face")?;
        let mut current_line: Option<i64> = None;
        for (row, row_hash) in changed_rows {
            let row_result: Result<()> = (|| {
                let linenr = self.row_to_linenr(row);
                self.goto_line_incremental(env, &mut current_line, linenr)?;

                let line_start: i64 = env.call("point", [])?.into_rust()?;
                let line_end = env.call("line-end-position", [])?;
                env.call(
                    "remove-overlays",
                    [
                        line_start.into_lisp(env)?,
                        line_end,
                        vtermrs_sym,
                        true.into_lisp(env)?,
                    ],
                )?;
                env.call("delete-region", [line_start.into_lisp(env)?, line_end])?;

                env.call("insert", [row_hash.content.as_str().into_lisp(env)?])?;
                let new_line_end: i64 = env.call("line-end-position", [])?.into_rust()?;

                for (start, end, face_str) in &row_hash.spans {
                    if !face_str.is_empty() && end > start {
                        let span_start = (line_start + *start as i64).min(new_line_end);
                        let span_end = (line_start + *end as i64).min(new_line_end);
                        if span_end > span_start {
                            let face = self.parse_face_string(env, face_str)?;
                            if face.is_not_nil() {
                                let overlay = env.call(
                                    "make-overlay",
                                    [span_start.into_lisp(env)?, span_end.into_lisp(env)?],
                                )?;
                                env.call("overlay-put", [overlay, face_sym, face])?;
                                env.call(
                                    "overlay-put",
                                    [overlay, vtermrs_sym, true.into_lisp(env)?],
                                )?;
                            }
                        }
                    }
                }
                Ok(())
            })();
            if let Err(e) = row_result {
                self.needs_full_rebuild = true;
                self.prev_rows.clear();
                return Err(e);
            }
            if (row as usize) < self.prev_rows.len() {
                self.prev_rows[row as usize] = Some(row_hash);
            }
        }

        if win.is_not_nil() && !user_scrolled_up && !self.alt_screen {
            let screen_start_line = self.sb_current + 1;
            self.goto_line(env, screen_start_line)?;
            let screen_start_pos = env.call("point", [])?;
            env.call("set-window-start", [win, screen_start_pos, env.intern("t")?])?;
        }
        self.park_cursor_or_adjust(env, backend, cursor, user_scrolled_up, saved_point)?;

        self.end_frame(env, backend)
    }

    fn parse_face_string<'a>(&self, env: &'a Env, face_str: &str) -> Result<Value<'a>> {
        let mut props: Vec<Value> = Vec::new();

        let parts: Vec<&str> = face_str.split_whitespace().collect();
        let mut i = 0;
        while i < parts.len() {
            match parts[i] {
                ":foreground" | ":background" => {
                    if i + 1 < parts.len() {
                        let key = env.intern(parts[i])?;
                        let val_str = parts[i + 1].trim_matches('"');
                        if let Some(rest) = val_str.strip_prefix("dim-idx:") {
                            let idx: i64 = rest.parse().unwrap_or(0);
                            let args = env.call("list", &[])?;
                            let color =
                                env.call("vtermrs--get-color", [idx.into_lisp(env)?, args])?;
                            if color.is_not_nil() {
                                props.push(key);
                                if let Ok(hex) = color.into_rust::<String>() {
                                    if let Some(dimmed) = Self::dim_hex_color(&hex) {
                                        props.push(dimmed.into_lisp(env)?);
                                    } else {
                                        props.push(color);
                                    }
                                } else {
                                    props.push(color);
                                }
                            }
                        } else if val_str.starts_with("idx:") {
                            let idx: i64 = val_str[4..].parse().unwrap_or(0);
                            let args = env.call("list", &[])?;
                            let color =
                                env.call("vtermrs--get-color", [idx.into_lisp(env)?, args])?;
                            if color.is_not_nil() {
                                props.push(key);
                                props.push(color);
                            }
                        } else if val_str == "dim-fg:default" {
                            props.push(key);
                            props.push(Self::dim_default_color(env)?);
                        } else if val_str == "bg:default" {
                            let color = env.call("vtermrs--default-bg-color", [])?;
                            if color.is_not_nil() {
                                props.push(key);
                                props.push(color);
                            }
                        } else if val_str == "fg:default" {
                            let color = env.call("vtermrs--default-fg-color", [])?;
                            if color.is_not_nil() {
                                props.push(key);
                                props.push(color);
                            }
                        } else {
                            props.push(key);
                            props.push(val_str.into_lisp(env)?);
                        }
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                ":weight" => {
                    if i + 1 < parts.len() {
                        props.push(env.intern(":weight")?);
                        props.push(env.intern(parts[i + 1])?);
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                ":slant" => {
                    if i + 1 < parts.len() {
                        props.push(env.intern(":slant")?);
                        props.push(env.intern(parts[i + 1])?);
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                ":underline" => {
                    if i + 1 < parts.len() && parts[i + 1] == "t" {
                        props.push(env.intern(":underline")?);
                        props.push(env.intern("t")?);
                        i += 2;
                    } else if i + 1 < parts.len() && parts[i + 1].starts_with('(') {
                        // Parse plist form: (:color "#RRGGBB" :style wave) / (:style wave) / (:color "#RRGGBB")
                        let mut ul_props: Vec<Value> = Vec::new();
                        let mut j = i + 1;
                        while j < parts.len() {
                            let tok = parts[j];
                            let clean = tok.trim_start_matches('(').trim_end_matches(')');
                            let ends_group = tok.ends_with(')');
                            if clean == ":color" && j + 1 < parts.len() {
                                let next_tok = parts[j + 1];
                                let val = next_tok
                                    .trim_end_matches(')')
                                    .trim_matches('"');
                                let color_val = if let Some(idx_str) = val.strip_prefix("idx:") {
                                    if let Ok(idx) = idx_str.parse::<i64>() {
                                        env.call("vtermrs--get-color", [idx.into_lisp(env)?])?
                                    } else {
                                        val.into_lisp(env)?
                                    }
                                } else {
                                    val.into_lisp(env)?
                                };
                                if color_val.is_not_nil() {
                                    ul_props.push(env.intern(":color")?);
                                    ul_props.push(color_val);
                                }
                                j += 2;
                                if next_tok.ends_with(')') {
                                    break;
                                }
                            } else if clean == ":style" && j + 1 < parts.len() {
                                let next_tok = parts[j + 1];
                                let sym = next_tok.trim_end_matches(')');
                                ul_props.push(env.intern(":style")?);
                                ul_props.push(env.intern(sym)?);
                                j += 2;
                                if next_tok.ends_with(')') {
                                    break;
                                }
                            } else {
                                j += 1;
                                if ends_group {
                                    break;
                                }
                            }
                        }
                        if !ul_props.is_empty() {
                            props.push(env.intern(":underline")?);
                            props.push(env.call("list", &ul_props)?);
                        } else {
                            props.push(env.intern(":underline")?);
                            props.push(env.intern("t")?);
                        }
                        i = j;
                    } else {
                        i += 1;
                    }
                }
                ":strike-through" | ":inverse-video" | ":overline" => {
                    if i + 1 < parts.len() && parts[i + 1] == "t" {
                        props.push(env.intern(parts[i])?);
                        props.push(env.intern("t")?);
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                _ => i += 1,
            }
        }

        if props.is_empty() {
            return env.intern("nil");
        }

        env.call("list", &props)
    }

    pub fn clear_row_cache(&mut self) {
        self.prev_rows.clear();
    }

    fn compute_text_diff(old: &str, new: &str) -> Vec<TextOp> {
        if old == new {
            return Vec::new();
        }

        // Guard against O((N+M)*D) Myers diff stalls on very long lines.
        const MAX_CHAR_DIFF_BYTES: usize = 1024;
        if old.len() > MAX_CHAR_DIFF_BYTES || new.len() > MAX_CHAR_DIFF_BYTES {
            let mut ops = Vec::with_capacity(2);
            let old_chars = old.chars().count();
            if old_chars > 0 {
                ops.push(TextOp::Delete {
                    start: 0,
                    end: old_chars,
                });
            }
            if !new.is_empty() {
                ops.push(TextOp::Insert {
                    offset: old_chars,
                    text: new.to_string(),
                });
            }
            return ops;
        }

        let diff = TextDiff::from_chars(old, new);
        let mut ops = Vec::new();
        let mut old_pos = 0usize;

        for change in diff.iter_all_changes() {
            match change.tag() {
                ChangeTag::Equal => {
                    old_pos += change.value().chars().count();
                }
                ChangeTag::Delete => {
                    let len = change.value().chars().count();
                    ops.push(TextOp::Delete {
                        start: old_pos,
                        end: old_pos + len,
                    });
                    old_pos += len;
                }
                ChangeTag::Insert => {
                    ops.push(TextOp::Insert {
                        offset: old_pos,
                        text: change.value().to_string(),
                    });
                }
            }
        }

        Self::merge_text_ops(ops)
    }

    fn merge_text_ops(ops: Vec<TextOp>) -> Vec<TextOp> {
        if ops.is_empty() {
            return ops;
        }

        let mut merged = Vec::with_capacity(ops.len());
        let mut iter = ops.into_iter().peekable();

        while let Some(op) = iter.next() {
            match op {
                TextOp::Delete { start, end } => {
                    let mut current_end = end;
                    while let Some(TextOp::Delete {
                        start: next_start,
                        end: next_end,
                    }) = iter.peek()
                    {
                        if *next_start == current_end {
                            current_end = *next_end;
                            iter.next();
                        } else {
                            break;
                        }
                    }
                    merged.push(TextOp::Delete {
                        start,
                        end: current_end,
                    });
                }
                TextOp::Insert { offset, text } => {
                    let mut current_text = text;
                    while let Some(TextOp::Insert {
                        offset: next_offset,
                        text: next_text,
                    }) = iter.peek()
                    {
                        if *next_offset == offset {
                            current_text.push_str(next_text);
                            iter.next();
                        } else {
                            break;
                        }
                    }
                    merged.push(TextOp::Insert {
                        offset,
                        text: current_text,
                    });
                }
            }
        }

        merged
    }

    fn adjust_position_after_text_ops(pos: usize, text_ops: &[TextOp]) -> usize {
        let mut adjusted = pos as isize;

        for op in text_ops {
            match op {
                TextOp::Delete { start, end } => {
                    if pos >= *end {
                        adjusted -= (*end - *start) as isize;
                    } else if pos > *start {
                        adjusted -= (pos - *start) as isize;
                    }
                }
                TextOp::Insert { offset, text } => {
                    if pos >= *offset {
                        adjusted += text.chars().count() as isize;
                    }
                }
            }
        }

        adjusted.max(0) as usize
    }

    fn compute_span_diff(
        old_spans: &[(usize, usize, String)],
        new_spans: &[(usize, usize, String)],
        text_ops: &[TextOp],
    ) -> Vec<OverlayOp> {
        let adjusted_old: Vec<(usize, usize, String)> = old_spans
            .iter()
            .map(|(start, end, face)| {
                let new_start = Self::adjust_position_after_text_ops(*start, text_ops);
                let new_end = Self::adjust_position_after_text_ops(*end, text_ops);
                (new_start, new_end, face.clone())
            })
            .filter(|(start, end, _)| start < end)
            .collect();

        let mut ops = Vec::new();

        for (start, end, face) in &adjusted_old {
            let still_exists = new_spans
                .iter()
                .any(|(ns, ne, nf)| ns == start && ne == end && nf == face);
            if !still_exists {
                ops.push(OverlayOp::Remove {
                    start: *start,
                    end: *end,
                });
            }
        }

        for (start, end, face) in new_spans {
            let already_exists = adjusted_old
                .iter()
                .any(|(os, oe, of)| os == start && oe == end && of == face);
            if !already_exists {
                ops.push(OverlayOp::Add {
                    start: *start,
                    end: *end,
                    face: face.clone(),
                });
            }
        }

        ops
    }

    fn compute_char_diff(prev: &RowHash, curr: &RowHash) -> CharDiff {
        let text_ops = Self::compute_text_diff(&prev.content, &curr.content);
        let overlay_ops = Self::compute_span_diff(&prev.spans, &curr.spans, &text_ops);

        CharDiff {
            text_ops,
            overlay_ops,
        }
    }

    fn compute_row_diff(&self, prev: &RowHash, curr: &RowHash) -> RowDiff {
        if prev.content != curr.content {
            return RowDiff::ContentChanged(curr.clone());
        }

        if prev.spans == curr.spans {
            return RowDiff::Unchanged;
        }

        let mut removed = Vec::new();
        let mut added = Vec::new();

        for old_span in &prev.spans {
            if !curr
                .spans
                .iter()
                .any(|s| s.0 == old_span.0 && s.1 == old_span.1 && s.2 == old_span.2)
            {
                removed.push((old_span.0, old_span.1));
            }
        }

        for new_span in &curr.spans {
            if !prev
                .spans
                .iter()
                .any(|s| s.0 == new_span.0 && s.1 == new_span.1 && s.2 == new_span.2)
            {
                added.push(new_span.clone());
            }
        }

        if removed.is_empty() && added.is_empty() {
            RowDiff::Unchanged
        } else {
            RowDiff::SpansChanged { removed, added }
        }
    }

    pub fn render_char_diff_and_flush_with_scrollback(
        &mut self,
        env: &Env,
        backend: &dyn VtBackend,
        scrollback: &RingScrollback,
        damage: &DamageRegion,
    ) -> Result<()> {
        let height = backend.get_rows() as i64;
        let cols = backend.get_cols();
        let cursor = backend.get_cursor();

        self.begin_frame(env)?;
        self.check_buffer_empty_desync(env, height)?;

        let win = Self::preferred_buffer_window(env)?;
        let saved_point: i64 = env.call("point", [])?.into_rust()?;
        let user_scrolled_up = self.is_user_scrolled_up(env, win)?;

        let mut force_full = false;
        if !self.initialized {
            self.linenum = height;
            self.sb_current = 0;
            self.buffer_lines.set(None);
            self.prev_rows.clear();
            self.initialized = true;
            force_full = true;
            if !self.alt_screen && !scrollback.is_empty() {
                self.needs_full_rebuild = true;
            } else {
                let nil = env.intern("nil")?;
                let vtermrs_sym = env.intern("vtermrs")?;
                let img_sym = env.intern("vtermrs-image")?;
                let t_sym = env.intern("t")?;
                env.call("remove-overlays", [nil, nil, vtermrs_sym, t_sym])?;
                env.call("remove-overlays", [nil, nil, img_sym, t_sym])?;
                env.call("erase-buffer", [])?;
                let empty_lines = "\n".repeat(height.saturating_sub(1) as usize);
                if !empty_lines.is_empty() {
                    env.call("insert", [empty_lines.as_str().into_lisp(env)?])?;
                }
                self.needs_full_rebuild = false;
            }
        }

        self.refresh_scrollback_from_ring(
            env,
            backend,
            scrollback,
            damage,
            height,
            cols,
            win,
            user_scrolled_up,
            false,
        )?;

        let rows = backend.get_rows();
        let height_changed = self.prev_rows.len() != rows as usize;
        if height_changed {
            self.prev_rows = vec![None; rows as usize];
        }
        let eff_damage = self.reconcile_padded_row_damage(cursor.row as usize, damage);
        let (start_row, end_row) =
            if force_full || eff_damage.is_full_redraw || height_changed || self.prev_rows.is_empty() {
                (0i32, rows as i32)
            } else {
                (eff_damage.start_row.min(rows) as i32, eff_damage.end_row.min(rows) as i32)
            };

        let mut current_line: Option<i64> = None;
        for row in start_row..end_row {
            let new_hash = self.render_row_to_hash(backend, row);

            let is_cache_miss = self.prev_rows[row as usize].is_none();
            let char_diff = match &self.prev_rows[row as usize] {
                Some(prev) => Self::compute_char_diff(prev, &new_hash),
                None => CharDiff {
                    text_ops: vec![TextOp::Insert {
                        offset: 0,
                        text: new_hash.content.clone(),
                    }],
                    overlay_ops: new_hash
                        .spans
                        .iter()
                        .map(|(s, e, f): &(usize, usize, String)| OverlayOp::Add {
                            start: *s,
                            end: *e,
                            face: f.clone(),
                        })
                        .collect(),
                },
            };

            if char_diff.text_ops.is_empty() && char_diff.overlay_ops.is_empty() {
                self.prev_rows[row as usize] = Some(new_hash);
                continue;
            }

            let row_result: Result<()> = (|| {
                let linenr = self.row_to_linenr(row);
                self.goto_line_incremental(env, &mut current_line, linenr)?;
                let line_start: i64 = env.call("point", [])?.into_rust()?;
                let line_end: i64 = env.call("line-end-position", [])?.into_rust()?;
                let actual_line_len = (line_end - line_start).max(0) as usize;
                let expected_prev_len = self.prev_rows[row as usize]
                    .as_ref()
                    .map(|p| p.content.chars().count());
                let needs_line_resync =
                    is_cache_miss || expected_prev_len != Some(actual_line_len);

                if needs_line_resync {
                    if line_end > line_start {
                        env.call(
                            "remove-overlays",
                            [
                                line_start.into_lisp(env)?,
                                line_end.into_lisp(env)?,
                                env.intern("vtermrs")?,
                                true.into_lisp(env)?,
                            ],
                        )?;
                        env.call(
                            "delete-region",
                            [line_start.into_lisp(env)?, line_end.into_lisp(env)?],
                        )?;
                    }
                    if !new_hash.content.is_empty() {
                        env.call("goto-char", [line_start.into_lisp(env)?])?;
                        env.call("insert", [new_hash.content.as_str().into_lisp(env)?])?;
                    }
                } else {
                    let mut offset_adjustment: isize = 0;

                    for op in &char_diff.text_ops {
                        match op {
                            TextOp::Delete { start, end } => {
                                let adj_start =
                                    (*start as isize + offset_adjustment).max(0) as i64;
                                let adj_end = (*end as isize + offset_adjustment).max(0) as i64;
                                let del_start = line_start + adj_start;
                                let del_end = line_start + adj_end;
                                env.call(
                                    "delete-region",
                                    [del_start.into_lisp(env)?, del_end.into_lisp(env)?],
                                )?;
                                offset_adjustment -= (end - start) as isize;
                            }
                            TextOp::Insert { offset, text } => {
                                let adj_offset =
                                    (*offset as isize + offset_adjustment).max(0) as i64;
                                let insert_pos = line_start + adj_offset;
                                env.call("goto-char", [insert_pos.into_lisp(env)?])?;
                                env.call("insert", [text.as_str().into_lisp(env)?])?;
                                offset_adjustment += text.chars().count() as isize;
                            }
                        }
                    }
                }

                // Re-apply authoritative face spans for this modified line after text_ops.
                // Incremental delete/insert stretches or shifts existing Emacs overlays when
                // line length changes (e.g., CJK <-> ASCII), so clearing 'vtermrs overlays on
                // this line and applying `new_hash.spans` eliminates stretched/ghost colors.
                env.call("goto-char", [line_start.into_lisp(env)?])?;
                let new_line_end: i64 = env.call("line-end-position", [])?.into_rust()?;
                let vtermrs_sym = env.intern("vtermrs")?;
                let face_sym = env.intern("face")?;
                if new_line_end > line_start {
                    let nil_sym = env.intern("nil")?;
                    let props = env.call("list", [face_sym, nil_sym])?;
                    env.call(
                        "remove-text-properties",
                        [
                            line_start.into_lisp(env)?,
                            new_line_end.into_lisp(env)?,
                            props,
                        ],
                    )?;
                }
                env.call(
                    "remove-overlays",
                    [
                        line_start.into_lisp(env)?,
                        new_line_end.into_lisp(env)?,
                        vtermrs_sym,
                        true.into_lisp(env)?,
                    ],
                )?;
                for (start, end, face) in &new_hash.spans {
                    if !face.is_empty() && end > start {
                        let span_start = (line_start + *start as i64).min(new_line_end);
                        let span_end = (line_start + *end as i64).min(new_line_end);
                        if span_end > span_start {
                            let face_val = self.parse_face_string(env, face)?;
                            if face_val.is_not_nil() {
                                let overlay = env.call(
                                    "make-overlay",
                                    [span_start.into_lisp(env)?, span_end.into_lisp(env)?],
                                )?;
                                env.call("overlay-put", [overlay, face_sym, face_val])?;
                                env.call(
                                    "overlay-put",
                                    [overlay, vtermrs_sym, true.into_lisp(env)?],
                                )?;
                            }
                        }
                    }
                }
                Ok(())
            })();
            if let Err(e) = row_result {
                self.needs_full_rebuild = true;
                self.prev_rows.clear();
                return Err(e);
            }

            self.prev_rows[row as usize] = Some(new_hash);
        }

        if win.is_not_nil() && !user_scrolled_up && !self.alt_screen {
            let screen_start_line = self.sb_current + 1;
            self.goto_line(env, screen_start_line)?;
            let screen_start_pos = env.call("point", [])?;
            env.call("set-window-start", [win, screen_start_pos, env.intern("t")?])?;
        }
        self.park_cursor_or_adjust(env, backend, cursor, user_scrolled_up, saved_point)?;

        self.end_frame(env, backend)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_compute_text_diff_identical() {
        let ops = BatchRenderer::compute_text_diff("hello", "hello");
        assert!(ops.is_empty());
    }

    #[test]
    fn test_compute_text_diff_simple_insert() {
        let ops = BatchRenderer::compute_text_diff("helo", "hello");
        assert_eq!(ops.len(), 1);
        assert!(matches!(&ops[0], TextOp::Insert { offset: 3, text } if text == "l"));
    }

    #[test]
    fn test_compute_text_diff_simple_delete() {
        let ops = BatchRenderer::compute_text_diff("hello", "helo");
        assert_eq!(ops.len(), 1);
        assert!(matches!(&ops[0], TextOp::Delete { start: 3, end: 4 }));
    }

    #[test]
    fn test_compute_text_diff_replace_single_char() {
        let ops = BatchRenderer::compute_text_diff("cat", "bat");
        assert!(!ops.is_empty());
        let has_delete = ops.iter().any(|op| matches!(op, TextOp::Delete { .. }));
        let has_insert = ops
            .iter()
            .any(|op| matches!(op, TextOp::Insert { text, .. } if text == "b"));
        assert!(has_delete);
        assert!(has_insert);
    }

    #[test]
    fn test_compute_text_diff_progress_bar() {
        let old = "[====      ] 40%";
        let new = "[=====     ] 50%";
        let ops = BatchRenderer::compute_text_diff(old, new);
        assert!(!ops.is_empty());
        let has_insert = ops.iter().any(|op| matches!(op, TextOp::Insert { .. }));
        let has_delete = ops.iter().any(|op| matches!(op, TextOp::Delete { .. }));
        assert!(has_insert || has_delete);
    }

    #[test]
    fn test_compute_text_diff_unicode() {
        let old = "Hello 世界";
        let new = "Hello 世界!";
        let ops = BatchRenderer::compute_text_diff(old, new);
        assert_eq!(ops.len(), 1);
        assert!(matches!(&ops[0], TextOp::Insert { text, .. } if text == "!"));
    }

    #[test]
    fn test_compute_text_diff_unicode_replace() {
        let old = "안녕하세요";
        let new = "안녕하세용";
        let ops = BatchRenderer::compute_text_diff(old, new);
        assert!(!ops.is_empty());
    }

    #[test]
    fn test_compute_text_diff_empty_to_content() {
        let ops = BatchRenderer::compute_text_diff("", "hello");
        assert_eq!(ops.len(), 1);
        assert!(matches!(&ops[0], TextOp::Insert { offset: 0, text } if text == "hello"));
    }

    #[test]
    fn test_compute_text_diff_content_to_empty() {
        let ops = BatchRenderer::compute_text_diff("hello", "");
        assert_eq!(ops.len(), 1);
        assert!(matches!(&ops[0], TextOp::Delete { start: 0, end: 5 }));
    }

    #[test]
    fn test_compute_text_diff_middle_insert() {
        let ops = BatchRenderer::compute_text_diff("ac", "abc");
        assert_eq!(ops.len(), 1);
        assert!(matches!(&ops[0], TextOp::Insert { offset: 1, text } if text == "b"));
    }

    #[test]
    fn test_compute_text_diff_middle_delete() {
        let ops = BatchRenderer::compute_text_diff("abc", "ac");
        assert_eq!(ops.len(), 1);
        assert!(matches!(&ops[0], TextOp::Delete { start: 1, end: 2 }));
    }

    #[test]
    fn test_compute_text_diff_multiple_changes() {
        let old = "AAAA BBBB CCCC";
        let new = "AAAA XXXX CCCC";
        let ops = BatchRenderer::compute_text_diff(old, new);
        assert!(!ops.is_empty());
    }

    #[test]
    fn test_compute_text_diff_prefix_suffix_same() {
        let old = "prefix_middle_suffix";
        let new = "prefix_CHANGED_suffix";
        let ops = BatchRenderer::compute_text_diff(old, new);
        assert!(!ops.is_empty());
    }

    #[test]
    fn test_merge_text_ops_consecutive_deletes() {
        let ops = vec![
            TextOp::Delete { start: 0, end: 1 },
            TextOp::Delete { start: 1, end: 2 },
            TextOp::Delete { start: 2, end: 3 },
        ];
        let merged = BatchRenderer::merge_text_ops(ops);
        assert_eq!(merged.len(), 1);
        assert!(matches!(&merged[0], TextOp::Delete { start: 0, end: 3 }));
    }

    #[test]
    fn test_merge_text_ops_consecutive_inserts() {
        let ops = vec![
            TextOp::Insert {
                offset: 5,
                text: "a".to_string(),
            },
            TextOp::Insert {
                offset: 5,
                text: "b".to_string(),
            },
            TextOp::Insert {
                offset: 5,
                text: "c".to_string(),
            },
        ];
        let merged = BatchRenderer::merge_text_ops(ops);
        assert_eq!(merged.len(), 1);
        assert!(matches!(&merged[0], TextOp::Insert { offset: 5, text } if text == "abc"));
    }

    #[test]
    fn test_merge_text_ops_non_consecutive() {
        let ops = vec![
            TextOp::Delete { start: 0, end: 1 },
            TextOp::Delete { start: 5, end: 6 },
        ];
        let merged = BatchRenderer::merge_text_ops(ops);
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn test_adjust_position_no_ops() {
        let pos = BatchRenderer::adjust_position_after_text_ops(10, &[]);
        assert_eq!(pos, 10);
    }

    #[test]
    fn test_adjust_position_after_delete_before() {
        let ops = vec![TextOp::Delete { start: 0, end: 5 }];
        let pos = BatchRenderer::adjust_position_after_text_ops(10, &ops);
        assert_eq!(pos, 5);
    }

    #[test]
    fn test_adjust_position_after_delete_after() {
        let ops = vec![TextOp::Delete { start: 15, end: 20 }];
        let pos = BatchRenderer::adjust_position_after_text_ops(10, &ops);
        assert_eq!(pos, 10);
    }

    #[test]
    fn test_adjust_position_after_insert_before() {
        let ops = vec![TextOp::Insert {
            offset: 0,
            text: "hello".to_string(),
        }];
        let pos = BatchRenderer::adjust_position_after_text_ops(10, &ops);
        assert_eq!(pos, 15);
    }

    #[test]
    fn test_adjust_position_after_insert_after() {
        let ops = vec![TextOp::Insert {
            offset: 15,
            text: "hello".to_string(),
        }];
        let pos = BatchRenderer::adjust_position_after_text_ops(10, &ops);
        assert_eq!(pos, 10);
    }

    #[test]
    fn test_adjust_position_complex() {
        let ops = vec![
            TextOp::Delete { start: 0, end: 3 },
            TextOp::Insert {
                offset: 0,
                text: "XX".to_string(),
            },
        ];
        let pos = BatchRenderer::adjust_position_after_text_ops(10, &ops);
        assert_eq!(pos, 9);
    }

    #[test]
    fn test_compute_span_diff_no_change() {
        let old = vec![(0, 5, "bold".to_string())];
        let new = vec![(0, 5, "bold".to_string())];
        let ops = BatchRenderer::compute_span_diff(&old, &new, &[]);
        assert!(ops.is_empty());
    }

    #[test]
    fn test_compute_span_diff_add_span() {
        let old: Vec<(usize, usize, String)> = vec![];
        let new = vec![(0, 5, "bold".to_string())];
        let ops = BatchRenderer::compute_span_diff(&old, &new, &[]);
        assert_eq!(ops.len(), 1);
        assert!(matches!(&ops[0], OverlayOp::Add { start: 0, end: 5, face } if face == "bold"));
    }

    #[test]
    fn test_compute_span_diff_remove_span() {
        let old = vec![(0, 5, "bold".to_string())];
        let new: Vec<(usize, usize, String)> = vec![];
        let ops = BatchRenderer::compute_span_diff(&old, &new, &[]);
        assert_eq!(ops.len(), 1);
        assert!(matches!(&ops[0], OverlayOp::Remove { start: 0, end: 5 }));
    }

    #[test]
    fn test_compute_span_diff_change_face() {
        let old = vec![(0, 5, "bold".to_string())];
        let new = vec![(0, 5, "italic".to_string())];
        let ops = BatchRenderer::compute_span_diff(&old, &new, &[]);
        assert_eq!(ops.len(), 2);
    }

    #[test]
    fn test_compute_span_diff_with_text_delete() {
        let old = vec![(5, 10, "red".to_string())];
        let new = vec![(2, 7, "red".to_string())];
        let text_ops = vec![TextOp::Delete { start: 0, end: 3 }];
        let ops = BatchRenderer::compute_span_diff(&old, &new, &text_ops);
        assert!(ops.is_empty());
    }

    #[test]
    fn test_compute_span_diff_with_text_insert() {
        let old = vec![(0, 5, "blue".to_string())];
        let new = vec![(3, 8, "blue".to_string())];
        let text_ops = vec![TextOp::Insert {
            offset: 0,
            text: "XXX".to_string(),
        }];
        let ops = BatchRenderer::compute_span_diff(&old, &new, &text_ops);
        assert!(ops.is_empty());
    }

    #[test]
    fn test_compute_span_diff_span_deleted_by_text_change() {
        let old = vec![(2, 5, "green".to_string())];
        let new: Vec<(usize, usize, String)> = vec![];
        let text_ops = vec![TextOp::Delete { start: 0, end: 10 }];
        let ops = BatchRenderer::compute_span_diff(&old, &new, &text_ops);
        assert!(ops.is_empty());
    }

    #[test]
    fn test_compute_char_diff_text_only() {
        let prev = RowHash {
            hash: 0,
            content: "hello".to_string(),
            spans: vec![],
        };
        let curr = RowHash {
            hash: 1,
            content: "hello!".to_string(),
            spans: vec![],
        };
        let diff = BatchRenderer::compute_char_diff(&prev, &curr);
        assert!(!diff.text_ops.is_empty());
        assert!(diff.overlay_ops.is_empty());
    }

    #[test]
    fn test_compute_char_diff_spans_only() {
        let prev = RowHash {
            hash: 0,
            content: "hello".to_string(),
            spans: vec![],
        };
        let curr = RowHash {
            hash: 0,
            content: "hello".to_string(),
            spans: vec![(0, 5, "bold".to_string())],
        };
        let diff = BatchRenderer::compute_char_diff(&prev, &curr);
        assert!(diff.text_ops.is_empty());
        assert!(!diff.overlay_ops.is_empty());
    }

    #[test]
    fn test_compute_char_diff_both() {
        let prev = RowHash {
            hash: 0,
            content: "hello".to_string(),
            spans: vec![(0, 5, "red".to_string())],
        };
        let curr = RowHash {
            hash: 1,
            content: "hello world".to_string(),
            spans: vec![(0, 5, "red".to_string()), (6, 11, "blue".to_string())],
        };
        let diff = BatchRenderer::compute_char_diff(&prev, &curr);
        assert!(!diff.text_ops.is_empty());
        assert!(!diff.overlay_ops.is_empty());
    }

    #[test]
    fn test_compute_char_diff_progress_bar_scenario() {
        let prev = RowHash {
            hash: 0,
            content: "[####      ] 40%".to_string(),
            spans: vec![(1, 5, ":foreground \"green\"".to_string())],
        };
        let curr = RowHash {
            hash: 1,
            content: "[#####     ] 50%".to_string(),
            spans: vec![(1, 6, ":foreground \"green\"".to_string())],
        };
        let diff = BatchRenderer::compute_char_diff(&prev, &curr);
        assert!(!diff.text_ops.is_empty() || !diff.overlay_ops.is_empty());
    }

    #[test]
    fn test_compute_char_diff_cursor_movement() {
        let prev = RowHash {
            hash: 0,
            content: "command_".to_string(),
            spans: vec![],
        };
        let curr = RowHash {
            hash: 1,
            content: "command_x".to_string(),
            spans: vec![],
        };
        let diff = BatchRenderer::compute_char_diff(&prev, &curr);
        assert_eq!(diff.text_ops.len(), 1);
        assert!(matches!(&diff.text_ops[0], TextOp::Insert { offset: 8, text } if text == "x"));
    }

    #[test]
    fn test_compute_char_diff_backspace() {
        let prev = RowHash {
            hash: 0,
            content: "hello".to_string(),
            spans: vec![],
        };
        let curr = RowHash {
            hash: 1,
            content: "hell".to_string(),
            spans: vec![],
        };
        let diff = BatchRenderer::compute_char_diff(&prev, &curr);
        assert_eq!(diff.text_ops.len(), 1);
        assert!(matches!(
            &diff.text_ops[0],
            TextOp::Delete { start: 4, end: 5 }
        ));
    }

    #[test]
    fn test_compute_char_diff_multiple_spans_shift() {
        let prev = RowHash {
            hash: 0,
            content: "RED GREEN BLUE".to_string(),
            spans: vec![
                (0, 3, "red".to_string()),
                (4, 9, "green".to_string()),
                (10, 14, "blue".to_string()),
            ],
        };
        let curr = RowHash {
            hash: 1,
            content: "XRED GREEN BLUE".to_string(),
            spans: vec![
                (1, 4, "red".to_string()),
                (5, 10, "green".to_string()),
                (11, 15, "blue".to_string()),
            ],
        };
        let diff = BatchRenderer::compute_char_diff(&prev, &curr);
        assert!(!diff.text_ops.is_empty());
    }
}

#[cfg(test)]
mod empty_cell_tests {
    use super::*;
    use crate::backend::Cell;

    #[test]
    fn test_render_cells_with_leading_empty() {
        let renderer = BatchRenderer::new();

        // Create cells: 4 empty + "TEXT" + 2 empty
        let mut cells = Vec::new();
        for _ in 0..4 {
            cells.push(Cell {
                chars: ['\0'; 6],
                char_count: 0,
                width: 1,
                fg: Color::Default,
                bg: Color::Default,
                attrs: CellAttrs::empty(),
                underline_style: crate::backend::UnderlineStyle::None,
                underline_color: None,
            });
        }
        for c in "TEXT".chars() {
            cells.push(Cell {
                chars: {
                    let mut arr = ['\0'; 6];
                    arr[0] = c;
                    arr
                },
                char_count: 1,
                width: 1,
                fg: Color::Default,
                bg: Color::Default,
                attrs: CellAttrs::empty(),
                underline_style: crate::backend::UnderlineStyle::None,
                underline_color: None,
            });
        }
        for _ in 0..2 {
            cells.push(Cell {
                chars: ['\0'; 6],
                char_count: 0,
                width: 1,
                fg: Color::Default,
                bg: Color::Default,
                attrs: CellAttrs::empty(),
                underline_style: crate::backend::UnderlineStyle::None,
                underline_color: None,
            });
        }

        let row_hash = renderer.render_cells_to_hash(&cells);
        assert_eq!(
            row_hash.content, "    TEXT",
            "Leading spaces should be preserved"
        );
    }

    #[test]
    fn test_build_face_string_underline_single() {
        let face = BatchRenderer::build_face_string_with_underline(
            &Color::Default,
            &Color::Default,
            &CellAttrs::empty(),
            &UnderlineStyle::Single,
            &None,
        );
        assert_eq!(face, ":underline t");
    }

    #[test]
    fn test_build_face_string_underline_double() {
        let face = BatchRenderer::build_face_string_with_underline(
            &Color::Default,
            &Color::Default,
            &CellAttrs::empty(),
            &UnderlineStyle::Double,
            &None,
        );
        assert_eq!(face, ":underline (:style double-line)");
    }

    #[test]
    fn test_build_face_string_underline_curly() {
        let face = BatchRenderer::build_face_string_with_underline(
            &Color::Default,
            &Color::Default,
            &CellAttrs::empty(),
            &UnderlineStyle::Curly,
            &None,
        );
        assert_eq!(face, ":underline (:style wave)");
    }

    #[test]
    fn test_build_face_string_underline_dotted() {
        let face = BatchRenderer::build_face_string_with_underline(
            &Color::Default,
            &Color::Default,
            &CellAttrs::empty(),
            &UnderlineStyle::Dotted,
            &None,
        );
        assert_eq!(face, ":underline (:style dots)");
    }

    #[test]
    fn test_build_face_string_underline_dashed() {
        let face = BatchRenderer::build_face_string_with_underline(
            &Color::Default,
            &Color::Default,
            &CellAttrs::empty(),
            &UnderlineStyle::Dashed,
            &None,
        );
        assert_eq!(face, ":underline (:style dashes)");
    }

    #[test]
    fn test_build_face_string_underline_with_color() {
        let face = BatchRenderer::build_face_string_with_underline(
            &Color::Default,
            &Color::Default,
            &CellAttrs::empty(),
            &UnderlineStyle::Single,
            &Some(Color::Rgb(255, 0, 0)),
        );
        assert_eq!(face, ":underline (:color \"#FF0000\")");
    }

    #[test]
    fn test_build_face_string_underline_curly_with_color() {
        let face = BatchRenderer::build_face_string_with_underline(
            &Color::Default,
            &Color::Default,
            &CellAttrs::empty(),
            &UnderlineStyle::Curly,
            &Some(Color::Rgb(255, 128, 0)),
        );
        assert_eq!(face, ":underline (:color \"#FF8000\" :style wave)");
    }

    #[test]
    fn test_build_face_string_underline_attr_fallback() {
        // When underline_style is None but UNDERLINE attr is set, should use Single
        let face = BatchRenderer::build_face_string_with_underline(
            &Color::Default,
            &Color::Default,
            &CellAttrs::UNDERLINE,
            &UnderlineStyle::None,
            &None,
        );
        assert_eq!(face, ":underline t");
    }

    #[test]
    fn test_build_face_string_combined_attrs_with_underline() {
        let face = BatchRenderer::build_face_string_with_underline(
            &Color::Rgb(255, 255, 255),
            &Color::Rgb(0, 0, 0),
            &CellAttrs::BOLD,
            &UnderlineStyle::Curly,
            &Some(Color::Rgb(255, 0, 0)),
        );
        assert!(face.contains(":foreground \"#FFFFFF\""));
        assert!(face.contains(":background \"#000000\""));
        assert!(face.contains(":weight bold"));
        assert!(face.contains(":underline (:color \"#FF0000\" :style wave)"));
    }

    #[test]
    fn test_render_cells_to_hash_with_underline_style() {
        let mut cells = Vec::new();

        for c in "normal".chars() {
            cells.push(Cell {
                chars: {
                    let mut arr = ['\0'; 6];
                    arr[0] = c;
                    arr
                },
                char_count: 1,
                width: 1,
                fg: Color::Default,
                bg: Color::Default,
                attrs: CellAttrs::empty(),
                underline_style: UnderlineStyle::None,
                underline_color: None,
            });
        }

        for c in "error".chars() {
            cells.push(Cell {
                chars: {
                    let mut arr = ['\0'; 6];
                    arr[0] = c;
                    arr
                },
                char_count: 1,
                width: 1,
                fg: Color::Default,
                bg: Color::Default,
                attrs: CellAttrs::empty(),
                underline_style: UnderlineStyle::Curly,
                underline_color: Some(Color::Rgb(255, 0, 0)),
            });
        }

        let row_hash = BatchRenderer::render_cells_to_hash_static(&cells);
        assert_eq!(row_hash.content, "normalerror");
        assert!(!row_hash.spans.is_empty());
        let error_span = row_hash
            .spans
            .iter()
            .find(|(start, end, _)| *start == 6 && *end == 11);
        assert!(error_span.is_some(), "Should have span for 'error' text");
        let (_, _, face) = error_span.unwrap();
        assert!(
            face.contains(":underline"),
            "Face should contain underline: {}",
            face
        );
        assert!(
            face.contains("wave"),
            "Face should contain wave style: {}",
            face
        );
        assert!(
            face.contains("#FF0000"),
            "Face should contain red color: {}",
            face
        );
    }

    #[test]
    fn test_adjust_position_after_text_ops_multibyte_char_count() {
        let ops = vec![TextOp::Insert {
            offset: 1,
            text: "한글🚀".to_string(), // 10 UTF-8 bytes, 3 chars
        }];
        assert_eq!(BatchRenderer::adjust_position_after_text_ops(0, &ops), 0);
        assert_eq!(BatchRenderer::adjust_position_after_text_ops(1, &ops), 4);
        assert_eq!(BatchRenderer::adjust_position_after_text_ops(5, &ops), 8);
    }

    #[test]
    fn test_build_rows_block_text_and_spans_nfd_hangul_alignment() {
        // Decomposed Hangul Jamo for '한' (U+1112 U+1161 U+11AB) split across 3 cells,
        // followed by colored "OK".
        let mut cells = Vec::new();
        for ch in ['\u{1112}', '\u{1161}', '\u{11AB}'] {
            cells.push(Cell::new(ch));
        }
        for ch in ['O', 'K'] {
            let mut c = Cell::new(ch);
            c.fg = Color::Rgb(0, 255, 0);
            cells.push(c);
        }
        let (text, spans) = BatchRenderer::build_rows_block_text_and_spans(&[cells], 10, false);
        assert_eq!(text, "한OK");
        assert_eq!(spans.len(), 1);
        assert_eq!((spans[0].0, spans[0].1), (1, 3));
        assert_eq!(spans[0].2, Color::Rgb(0, 255, 0));
    }

    #[test]
    fn test_render_cells_to_hash_static_nfd_hangul_span_alignment() {
        let mut cells = Vec::new();
        for ch in ['\u{1112}', '\u{1161}', '\u{11AB}'] {
            cells.push(Cell::new(ch));
        }
        for ch in ['O', 'K'] {
            let mut c = Cell::new(ch);
            c.fg = Color::Rgb(255, 0, 0);
            cells.push(c);
        }
        let row_hash = BatchRenderer::render_cells_to_hash_static(&cells);
        assert_eq!(row_hash.content, "한OK");
        assert_eq!(row_hash.spans.len(), 1);
        assert_eq!((row_hash.spans[0].0, row_hash.spans[0].1), (1, 3));
        assert!(row_hash.spans[0].2.contains("#FF0000"));
    }

    #[test]
    fn test_normalize_text_with_spans_nfd_hangul_char_offsets() {
        let nfd = "\u{1112}\u{1161}\u{11AB}RED";
        let spans = vec![(3, 6, Color::Rgb(255, 0, 0), Color::Default, CellAttrs::empty())];
        let (norm, out) = normalize_text_with_spans(nfd, spans);
        assert_eq!(norm, "한RED");
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].0, out[0].1), (1, 4));
    }

    struct StubBackend {
        rows: u16,
        cols: u16,
        screen: Vec<Vec<Cell>>,
    }

    impl VtBackend for StubBackend {
        fn new(rows: u16, cols: u16) -> emacs::Result<Self> {
            Ok(Self {
                rows,
                cols,
                screen: Vec::new(),
            })
        }
        fn process_input(&mut self, _bytes: &[u8]) -> emacs::Result<()> {
            Ok(())
        }
        fn resize(&mut self, rows: u16, cols: u16) -> emacs::Result<()> {
            self.rows = rows;
            self.cols = cols;
            Ok(())
        }
        fn get_rows(&self) -> u16 {
            self.rows
        }
        fn get_cols(&self) -> u16 {
            self.cols
        }
        fn get_cursor(&self) -> crate::backend::CursorPos {
            crate::backend::CursorPos { row: 0, col: 0 }
        }
        fn get_screen_cell(&self, row: u16, col: u16) -> Cell {
            self.screen
                .get(row as usize)
                .and_then(|r| r.get(col as usize))
                .cloned()
                .unwrap_or_else(|| Cell::new(' '))
        }
        fn get_screen_line(&self, row: u16) -> Vec<Cell> {
            self.screen
                .get(row as usize)
                .cloned()
                .unwrap_or_else(|| vec![Cell::new(' '); self.cols as usize])
        }
        fn get_screen_rows_batch(&self, start_row: u16, end_row: u16) -> Vec<Vec<Cell>> {
            let s = start_row as usize;
            let e = (end_row as usize).min(self.screen.len());
            if s >= e {
                Vec::new()
            } else {
                self.screen[s..e].to_vec()
            }
        }
        fn is_screen_eol(&self, _row: u16, col: u16) -> bool {
            col >= self.cols
        }
        fn get_damage(&self) -> DamageRegion {
            DamageRegion {
                start_row: 0,
                end_row: self.rows,
                is_full_redraw: false,
            }
        }
        fn clear_damage(&mut self) {}
        fn get_title(&self) -> Option<String> {
            None
        }
        fn get_directory(&self) -> Option<String> {
            None
        }
        fn keyboard_unichar(&mut self, _c: char, _modifiers: crate::backend::Modifiers) {}
        fn keyboard_key(
            &mut self,
            _key: crate::backend::TermKey,
            _modifiers: crate::backend::Modifiers,
        ) {
        }
        fn keyboard_start_paste(&mut self) {}
        fn keyboard_end_paste(&mut self) {}
        fn output_read(&mut self, _buf: &mut [u8]) -> usize {
            0
        }
    }

    #[test]
    fn test_prerender_zero_rows_negative_row_and_height_change_invalidation() {
        let mut renderer = BatchRenderer::new();

        // 1. rows == 0 must not panic with subtraction underflow in prerender_frame
        let zero_backend = StubBackend {
            rows: 0,
            cols: 10,
            screen: Vec::new(),
        };
        let frame = renderer.prerender_frame(&zero_backend);
        assert_eq!(frame.text, "");
        assert!(frame.spans.is_empty());

        // 2. render_row_to_hash with negative row or u16::MAX/i32::MAX must not wrap/panic
        let neg_hash = renderer.render_row_to_hash(&zero_backend, -1);
        assert_eq!(neg_hash.content, "");
        let max_hash = renderer.render_row_to_hash(&zero_backend, i32::MAX);
        assert_eq!(max_hash.content, "");

        // 3. prerender_diff clears stale prev_rows on height change so identical content re-emits
        let row_a: Vec<Cell> = "AAA".chars().map(Cell::new).collect();
        let b2 = StubBackend {
            rows: 2,
            cols: 3,
            screen: vec![row_a.clone(), row_a.clone()],
        };
        let dmg2 = DamageRegion {
            start_row: 0,
            end_row: 2,
            is_full_redraw: false,
        };
        let first = renderer.prerender_diff(&b2, &dmg2);
        assert_eq!(first.len(), 2);

        // Shrink to 1 row: prev_rows must be invalidated so row 0 is re-emitted
        let b1 = StubBackend {
            rows: 1,
            cols: 3,
            screen: vec![row_a],
        };
        let dmg1 = DamageRegion {
            start_row: 0,
            end_row: 1,
            is_full_redraw: false,
        };
        let after_shrink = renderer.prerender_diff(&b1, &dmg1);
        assert_eq!(
            after_shrink.len(),
            1,
            "prerender_diff must clear stale prev_rows when height changes"
        );
    }

    #[test]
    fn test_conceal_plus_reverse_and_unicode_trailing_space_preservation() {
        // 1. CONCEAL + REVERSE with explicit fg/bg uses fg for both and omits :inverse-video
        let cr_explicit = BatchRenderer::build_face_string_static(
            &Color::Rgb(255, 0, 0),
            &Color::Rgb(0, 0, 255),
            &(CellAttrs::CONCEAL | CellAttrs::REVERSE),
        );
        assert!(cr_explicit.contains(":foreground \"#FF0000\""));
        assert!(cr_explicit.contains(":background \"#FF0000\""));
        assert!(!cr_explicit.contains(":inverse-video"));

        // 2. CONCEAL + REVERSE with default colors uses fg:default for both and omits :inverse-video
        let cr_default = BatchRenderer::build_face_string_static(
            &Color::Default,
            &Color::Default,
            &(CellAttrs::CONCEAL | CellAttrs::REVERSE),
        );
        assert!(cr_default.contains(":foreground \"fg:default\""));
        assert!(cr_default.contains(":background \"fg:default\""));
        assert!(!cr_default.contains(":inverse-video"));

        // 3. render_cells_to_hash_static preserves trailing NBSP (U+00A0) and CJK space (U+3000)
        //    while still trimming trailing ASCII padding spaces
        let nbsp_cells = vec![
            Cell::new('A'),
            Cell::new('\u{00A0}'),
            Cell::new(' '),
            Cell::new(' '),
        ];
        let nbsp_hash = BatchRenderer::render_cells_to_hash_static(&nbsp_cells);
        assert_eq!(nbsp_hash.content, "A\u{00A0}");

        let cjk_sp_cells = vec![
            Cell::new('한'),
            Cell::new('\u{3000}'),
            Cell::new(' '),
        ];
        let cjk_hash = BatchRenderer::render_cells_to_hash_static(&cjk_sp_cells);
        assert_eq!(cjk_hash.content, "한\u{3000}");
    }

    #[test]
    fn test_v0133_effective_sb_window_trim_and_bold_dim_and_underline_default() {
        // 1. effective_sb_window honors sb_window_start even when sb_window_limit == 0
        let mut r = BatchRenderer::new();
        r.sb_window_trimmed = true;
        r.sb_window_start = 4;
        r.sb_window_limit = 0;
        assert_eq!(r.effective_sb_window(10), (4, 6));
        r.sb_window_limit = 3;
        assert_eq!(r.effective_sb_window(10), (4, 3));

        // 2. build_rows_block_text_and_spans trims plain trailing spaces while preserving BCE bg
        let mut bce_space = Cell::new(' ');
        bce_space.bg = Color::Rgb(10, 20, 30);
        let row = vec![Cell::new('X'), bce_space, Cell::new(' '), Cell::new(' ')];
        let (text, spans) = BatchRenderer::build_rows_block_text_and_spans(&[row], 4, false);
        assert_eq!(text, "X ");
        assert_eq!(spans.len(), 1);
        assert_eq!((spans[0].0, spans[0].1), (1, 2));

        // 3. BOLD + DIM attenuates explicit foreground hex while preserving :weight bold
        let bold_dim = BatchRenderer::build_face_string_with_underline(
            &Color::Rgb(150, 90, 60),
            &Color::Default,
            &(CellAttrs::BOLD | CellAttrs::DIM),
            &UnderlineStyle::Single,
            &Some(Color::Default),
        );
        assert!(bold_dim.contains(":weight bold"));
        assert!(bold_dim.contains(":foreground \"#643C28\"") || bold_dim.contains(":foreground \"#643c28\""));
        assert!(bold_dim.contains(":underline t"));
    }

    #[cfg(feature = "backend-alacritty")]
    #[test]
    fn test_v0133_alacritty_get_damage_nondestructive_and_bce_eol() {
        use crate::backend::alacritty::AlacrittyBackend;
        let mut backend = AlacrittyBackend::new(5, 10).unwrap();
        backend.process_input(b"\x1b[?2026hHello\x1b[?2026l").unwrap();
        let d1 = backend.get_damage();
        let d2 = backend.get_damage();
        assert!(d1.is_full_redraw, "first get_damage after sync end must be full redraw");
        assert!(d2.is_full_redraw, "repeated get_damage before clear_damage must not drop full redraw");
        backend.clear_damage();
        let d3 = backend.get_damage();
        assert!(!d3.is_full_redraw, "clear_damage must reset sync_flushed_pending");

        // BCE background space at col 5 must not be reported as EOL
        backend.process_input(b"\x1b[2J\x1b[H\x1b[41m      \x1b[0m").unwrap();
        assert!(!backend.is_screen_eol(0, 3), "BCE-styled space cell must not be EOL");
    }

    #[cfg(feature = "backend-wezterm")]
    #[test]
    fn test_v0133_wezterm_scroll_marks_full_damage_and_invalidated() {
        use crate::backend::wezterm::WeztermBackend;
        let mut backend = WeztermBackend::new(4, 20).unwrap();
        backend.process_input(b"L1\r\nL2\r\nL3\r\nL4").unwrap();
        backend.clear_damage();
        // Scroll by 1 line so L1 enters scrollback
        backend.process_input(b"\r\nL5").unwrap();
        let dmg = backend.get_damage();
        assert!(dmg.is_full_redraw, "WezTerm scrollback growth must mark full redraw damage");
        assert!(backend.is_invalidated(), "WezTerm scrollback growth must mark backend invalidated");
    }

    #[test]
    fn test_v0134_scrollback_empty_line_and_dim_idx_and_apc_overflow() {
        // 1. build_scrollback_line_text_and_spans returns "" (no spurious space) on empty row
        let empty_row = vec![Cell::new(' '), Cell::new(' '), Cell::new(' ')];
        let (text, spans) = BatchRenderer::build_scrollback_line_text_and_spans(&empty_row, 3);
        assert_eq!(text, "");
        assert!(spans.is_empty());

        // 2. BOLD + DIM on Color::Indexed emits dim-idx:N token
        let face_str = BatchRenderer::build_face_string_with_underline(
            &Color::Indexed(1),
            &Color::Default,
            &(CellAttrs::BOLD | CellAttrs::DIM),
            &UnderlineStyle::None,
            &None,
        );
        assert!(face_str.contains(":foreground \"dim-idx:1\""));
        assert!(face_str.contains(":weight bold"));

        // 3. Oversized APC payload (> MAX_APC_PAYLOAD_LEN = 32 MiB) stays in ApcPayload
        //    until ST without leaking raw Base64 to terminal output.
        let mut osc = crate::osc_interceptor::OscInterceptor::new();
        assert!(osc.process(b"\x1b_Ga=T,f=100;").is_empty());
        let chunk = vec![b'A'; 1024 * 1024];
        for _ in 0..33 {
            assert!(osc.process(&chunk).is_empty());
        }
        let passthrough = osc.process(b"TAIL\x1b\\OK");
        assert_eq!(passthrough, b"OK");
    }

    #[cfg(feature = "backend-ghostty")]
    #[test]
    fn test_v0134_ghostty_cache_survives_clear_damage_and_bce_eol() {
        use crate::backend::ghostty::GhosttyBackend;
        let mut backend = GhosttyBackend::new(4, 20).unwrap();
        backend.process_input(b"FIRST").unwrap();
        let _ = backend.get_screen_rows_batch(0, 4);
        backend.process_input(b"\x1b[HSECOND").unwrap();
        // Clearing damage BEFORE reading rows must not lock in stale cached_rows
        backend.clear_damage();
        let rows = backend.get_screen_rows_batch(0, 1);
        let text: String = rows[0].iter().take(6).map(|c| c.chars[0]).collect();
        assert_eq!(text, "SECOND");

        // BCE background space must not be reported as EOL
        backend.process_input(b"\x1b[2J\x1b[H\x1b[41m      \x1b[0m").unwrap();
        assert!(!backend.is_screen_eol(0, 2));
    }

    #[cfg(feature = "backend-wezterm")]
    #[test]
    fn test_v0134_wezterm_bce_eol() {
        use crate::backend::wezterm::WeztermBackend;
        let mut backend = WeztermBackend::new(4, 20).unwrap();
        backend.process_input(b"\x1b[2J\x1b[H\x1b[41m      \x1b[0m").unwrap();
        assert!(!backend.is_screen_eol(0, 2));
    }

    #[cfg(feature = "backend-alacritty")]
    #[test]
    fn test_v0134_alacritty_alt_screen_invalidates() {
        use crate::backend::alacritty::AlacrittyBackend;
        let mut backend = AlacrittyBackend::new(4, 20).unwrap();
        backend.clear_damage();
        backend.process_input(b"\x1b[?1049h").unwrap();
        assert!(backend.is_invalidated());
        assert!(backend.get_damage().is_full_redraw);
    }

    #[test]
    fn test_v0135_rasterless_sixel_and_snapshot_damage_and_key_order() {
        // 1. Sixel without "Pan;Pad;Ph;Pv raster attributes still parses and produces image
        let ch = crate::event::create_event_channel();
        let mut osc = crate::osc_interceptor::OscInterceptor::new();
        osc.set_event_sender(ch.sender());
        let _ = osc.process(b"\x1bPq#1;2;100;0;0~~~-~~~\x1b\\");
        let events = ch.drain();
        let has_sixel = events.iter().any(|e| {
            matches!(
                e,
                crate::event::TermEvent::SixelImage(img) if img.width == 3 && img.height == 12
            )
        });
        assert!(has_sixel, "rasterless Sixel image must be parsed with scanned 3x12 bounds");

        // 2. VtBackend::snapshot_damage must not underflow when start_row > rows
        #[cfg(feature = "backend-libvtermrs")]
        {
            use crate::backend::libvtermrs::LibvtermrsBackend;
            let mut b = LibvtermrsBackend::new(4, 10).unwrap();
            let snap = b.snapshot_damage(&DamageRegion {
                start_row: 10,
                end_row: 12,
                is_full_redraw: false,
            });
            assert_eq!(snap.rows, 0);

            // 3. LibvtermrsBackend key ordering: queued regular key precedes F1 / Ctrl+Backspace
            b.keyboard_unichar('a', crate::backend::Modifiers::empty());
            b.keyboard_key(
                crate::backend::TermKey::Backspace,
                crate::backend::Modifiers::CTRL,
            );
            let mut buf = [0u8; 32];
            let n = b.output_read(&mut buf);
            assert_eq!(&buf[..n], b"a\x08", "Ctrl+Backspace must not jump ahead of queued 'a'");
        }
    }

    #[test]
    fn test_v0136_kitty_traversal_guard_and_split_osc_st_and_image_storage_cleanup() {
        // 1. Kitty t=t must reject `..` path traversal and NOT delete target file
        let tmp_dir = std::env::temp_dir();
        let victim = tmp_dir.join(format!(
            "vtermrs-tty-graphics-protocol-victim-{}.bin",
            std::process::id()
        ));
        std::fs::write(&victim, b"SAFE").unwrap();
        let traversal = format!(
            "{}/../{}/{}",
            tmp_dir.display(),
            tmp_dir.file_name().unwrap().to_string_lossy(),
            victim.file_name().unwrap().to_string_lossy()
        );
        use base64_simd::STANDARD;
        let b64 = STANDARD.encode_to_string(traversal.as_bytes());
        let seq = format!("\x1b_Ga=T,t=t,f=100;{}\x1b\\", b64);
        let mut osc = crate::osc_interceptor::OscInterceptor::new();
        let _ = osc.process(seq.as_bytes());
        assert!(
            victim.exists(),
            "Kitty t=t must NOT delete file referenced via .. traversal"
        );
        let _ = std::fs::remove_file(&victim);

        // 2. OscInterceptor::is_in_osc_escape detects split ST (\x1b at chunk end)
        let mut osc2 = crate::osc_interceptor::OscInterceptor::new();
        let _ = osc2.process(b"\x1b]1337;ClearScrollback\x1b");
        assert!(osc2.is_in_osc());
        assert!(osc2.is_in_osc_escape());
        let _ = osc2.process(b"\\");
        assert!(!osc2.is_in_osc());

        // 3. ImageStorage::store cleans up TempFile when rejected by pixel limit
        let temp_img = tmp_dir.join(format!("vtermrs-reject-temp-{}.bin", std::process::id()));
        std::fs::write(&temp_img, b"1234").unwrap();
        let mut storage =
            crate::image_storage::ImageStorage::new(crate::image_storage::ImageLimits::default());
        let res = storage.store(
            crate::image_storage::ImageSource::TempFile(temp_img.clone()),
            Some(100_000),
            Some(100_000),
            crate::image_storage::ImageFormat::Png,
        );
        assert!(res.is_none());
        assert!(
            !temp_img.exists(),
            "Rejected TempFile must be cleaned up by ImageStorage::store"
        );
    }

    #[test]
    fn test_v0137_csi_combining_mark_nfc_and_sixel_zero_raster_and_binary_cursor_shape() {
        // 1. Sixel with "1;1;0;0 raster attributes preserves scanned dimensions instead of wiping to 0x0
        let ch = crate::event::create_event_channel();
        let mut osc = crate::osc_interceptor::OscInterceptor::new();
        osc.set_event_sender(ch.sender());
        let _ = osc.process(b"\x1bPq\"1;1;0;0#1;2;100;0;0~~~-~~~\x1b\\");
        let events = ch.drain();
        assert!(
            events.iter().any(|e| matches!(
                e,
                crate::event::TermEvent::SixelImage(img) if img.width == 3 && img.height == 12
            )),
            "Sixel with 0;0 raster attributes must keep scanned 3x12 bounds"
        );

        // 2. CSI final byte followed by UTF-8 combining mark (e.g. \x1b[0m + U+0301) must NOT be NFC-composed into ḿ
        #[cfg(feature = "backend-libvtermrs")]
        {
            let backend = crate::backend::libvtermrs::LibvtermrsBackend::new(4, 20).unwrap();
            let term = crate::term::Term::new(backend, 4, 20).unwrap();
            term.write_input("\x1b[31mA \x1b[0m\u{0301}B".as_bytes())
                .unwrap();
            let row0 = term.backend.read().get_screen_line(0);
            assert_eq!(row0[0].chars[0], 'A');
            assert_eq!(row0[0].fg, Color::Indexed(1));
            // After \x1b[0m, fg must be reset to Default (not corrupted into \x1b[0ḿ)
            assert!(
                row0.iter().any(|c| c.chars[0] == 'B' && c.fg == Color::Default),
                "SGR reset before combining mark must not be corrupted by NFC"
            );
        }

        // 3. BinaryTermEvent::CursorShapeChanged round-trips through rkyv
        let frame = crate::frame_protocol::BinaryFrameData {
            rows: vec![],
            cursor_row: 0,
            cursor_col: 0,
            cursor_visible: true,
            title: None,
            directory: None,
            num_rows: 1,
            num_cols: 1,
            is_full_frame: false,
            events: vec![crate::frame_protocol::BinaryTermEvent::CursorShapeChanged(
                "bar".to_string(),
            )],
        };
        let bytes = rkyv::to_bytes::<rkyv::rancor::Error>(&frame).unwrap();
        let archived =
            rkyv::access::<crate::frame_protocol::ArchivedBinaryFrameData, rkyv::rancor::Error>(
                &bytes,
            )
            .unwrap();
        assert_eq!(archived.events.len(), 1);
    }

    #[test]
    fn test_v0138_image_rejects_special_file_and_sixel_repeat_zero() {
        // 1. ImageSource::LocalFile("/dev/zero") must be rejected immediately (no OOM)
        #[cfg(unix)]
        {
            let dev_zero =
                crate::image_storage::ImageSource::LocalFile(std::path::PathBuf::from("/dev/zero"));
            let err = dev_zero.read_data_with_limit(1024).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        }

        // 2. Sixel repeat !0~ and !~ must draw 1 column (matching DEC spec & scan_sixel_bounds)
        let ch = crate::event::create_event_channel();
        let mut osc = crate::osc_interceptor::OscInterceptor::new();
        osc.set_event_sender(ch.sender());
        let _ = osc.process(b"\x1bPq#1;2;100;0;0!0~!\x7e\x1b\\");
        let events = ch.drain();
        let sixel = events.into_iter().find_map(|e| match e {
            crate::event::TermEvent::SixelImage(img) => Some(img),
            _ => None,
        });
        let img = sixel.expect("Sixel with !0~ and !~ must parse");
        assert_eq!((img.width, img.height), (2, 6));
        // Both column 0 and column 1 must have non-zero alpha pixels
        assert!(img.data[3] > 0, "col 0 (!0~) must draw");
        assert!(img.data[7] > 0, "col 1 (!~) must draw");
    }

    #[test]
    fn test_v0139_eighth_pass_audit_regressions() {
        // 1. RingScrollback::get_oldest_range must saturate on start + usize::MAX
        let mut sb = crate::scrollback::RingScrollback::new(10);
        sb.push(crate::scrollback::ScrollbackLine::new(80));
        sb.push(crate::scrollback::ScrollbackLine::new(80));
        let slice = sb.get_oldest_range(1, usize::MAX);
        assert_eq!(slice.len(), 1);

        // 2. Kitty t=s SharedMemory rejects untrusted POSIX shm names before shm_open/shm_unlink
        #[cfg(unix)]
        {
            let shm = crate::image_storage::ImageSource::SharedMemory {
                name: "/pulse-shm-12345".to_string(),
                offset: 0,
                size: 64,
            };
            let err = shm.read_data_with_limit(1024).unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        }

        // 3. Kitty t=f rejects reading arbitrary files outside temp directory
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            // base64("/etc/hosts") = L2V0Yy9ob3N0cw==
            let _ = osc.process(b"\x1b_Ga=t,t=f,f=100;L2V0Yy9ob3N0cw==\x1b\\");
            let events = ch.drain();
            let rejected = events.into_iter().any(|e| {
                matches!(
                    e,
                    crate::event::TermEvent::KittyImage(img)
                        if matches!(img.source, Some(crate::image_storage::ImageSource::Rejected { .. }))
                )
            });
            assert!(rejected, "Kitty t=f must reject paths outside temp dir");
        }

        // 4. Consecutive ESC (0x1B 0x1B) must still intercept following OSC sequence
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            let _ = osc.process(b"\x1b\x1b]0;DoubleEscTitle\x07");
            let events = ch.drain();
            let has_title = events.into_iter().any(|e| {
                matches!(e, crate::event::TermEvent::WindowTitleChanged(ref t) if t == "DoubleEscTitle")
            });
            assert!(has_title, "ESC ESC ]0;... must still intercept OSC title");
        }
    }

    #[test]
    fn test_v0140_ninth_pass_audit_regressions() {
        // 1. ImageSource::LocalFile rejects symlinks via O_NOFOLLOW on Unix
        #[cfg(unix)]
        {
            let tmp = std::env::temp_dir();
            let target = tmp.join(format!("vtermrs-v0140-target-{}.bin", std::process::id()));
            let link = tmp.join(format!("vtermrs-v0140-link-{}.bin", std::process::id()));
            let _ = std::fs::remove_file(&link);
            std::fs::write(&target, b"secret-bytes").unwrap();
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let src = crate::image_storage::ImageSource::LocalFile(link.clone());
            assert!(src.read_data_with_limit(1024).is_err(), "symlink must be rejected by O_NOFOLLOW");
            let _ = std::fs::remove_file(&link);
            let _ = std::fs::remove_file(&target);
        }

        // 2. Kitty a=q,t=t (Query) must NOT delete temp file
        {
            let tmp_path = std::env::temp_dir().join(format!(
                "tty-graphics-protocol-v0140-q-{}.bin",
                std::process::id()
            ));
            std::fs::write(&tmp_path, b"PNGDATA").unwrap();
            let b64 = base64_simd::STANDARD
                .encode_to_string(tmp_path.to_string_lossy().as_bytes());
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            let seq = format!("\x1b_Ga=q,i=1,t=t,s=1,v=1;{}\x1b\\", b64);
            let _ = osc.process(seq.as_bytes());
            assert!(tmp_path.exists(), "Kitty a=q must not unlink temp file");
            let _ = std::fs::remove_file(&tmp_path);
        }

        // 3. Aborted CSI followed by ESC must still intercept OSC title
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            let _ = osc.process(b"\x1b[1\x1b]0;AfterAbortedCsi\x07");
            let events = ch.drain();
            let has_title = events.into_iter().any(|e| {
                matches!(e, crate::event::TermEvent::WindowTitleChanged(ref t) if t == "AfterAbortedCsi")
            });
            assert!(has_title, "Aborted CSI + ESC must enter Escape and intercept OSC");
        }

        // 4. handle_osc_param with 8-bit ST (0x9C) terminates empty-payload OSC 110
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            let _ = osc.process(b"\x1b]110\x9c");
            let events = ch.drain();
            let has_reset = events.into_iter().any(|e| {
                matches!(
                    e,
                    crate::event::TermEvent::ColorChanged {
                        target: crate::event::ColorTarget::Foreground,
                        color: None,
                    }
                )
            });
            assert!(has_reset, "OSC 110 + 0x9C must emit ColorReset(Foreground)");
        }

        // 5. handle_dcs_param with 8-bit ST (0x9C) clears dcs_payload so next Sixel parses
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            let _ = osc.process(b"\x1bPq\x9c\x1bPq#1;2;100;0;0~\x1b\\");
            let events = ch.drain();
            let has_sixel = events
                .into_iter()
                .any(|e| matches!(e, crate::event::TermEvent::SixelImage(img) if img.width == 1));
            assert!(has_sixel, "DCS param 0x9C must clear dcs_payload before next Sixel");
        }
    }

    #[test]
    fn test_v0141_tenth_pass_audit_regressions() {
        // 1. handle_osc_start on 0x1B enters Escape so the next OSC is intercepted
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            let _ = osc.process(b"\x1b]\x1b]0;AfterOscStartEsc\x07");
            let has_title = ch.drain().into_iter().any(|e| {
                matches!(e, crate::event::TermEvent::WindowTitleChanged(ref t) if t == "AfterOscStartEsc")
            });
            assert!(has_title, "ESC ] ESC ]0;... must still intercept OSC title");
        }

        // 2. handle_apc_start on CAN (0x18) aborts APC and passes following text through
        {
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            let out = osc.process(b"\x1b_\x18hello");
            assert_eq!(out, b"hello");
            assert!(osc.is_in_ground());
        }

        // 3. handle_osc_escape on BEL (0x07) terminates OSC cleanly
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            let out = osc.process(b"\x1b]0;EscBel\x1b\x07AFTER");
            assert_eq!(out, b"AFTER");
            assert!(osc.is_in_ground());
        }

        // 4. Kitty I=<image_number> upload must NOT hijack in-flight i=7,m=1 chunked transfer
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            // Start chunked i=7 (m=1)
            let _ = osc.process(b"\x1b_Ga=t,i=7,f=100,m=1;QUFB\x1b\\");
            // Interleave I=42 (m=0)
            let _ = osc.process(b"\x1b_Ga=T,I=42,f=100;QkJC\x1b\\");
            let events = ch.drain();
            let hijacked_7 = events.iter().any(|e| {
                matches!(e, crate::event::TermEvent::KittyImage(img) if img.image_id == Some(7))
            });
            assert!(!hijacked_7, "I=42 must not prematurely finalize/hijack i=7");
        }

        // 5. Term::write_input must NOT clear scrollback when \x1b[3J is inside an OSC title
        #[cfg(feature = "backend-wezterm")]
        {
            let backend = crate::backend::wezterm::WeztermBackend::new(3, 20).unwrap();
            let term = crate::term::Term::with_scrollback(backend, 3, 20, 100).expect("create Term");
            for i in 0..8 {
                term.write_input(format!("line {}\r\n", i).as_bytes()).unwrap();
            }
            let _ = term.event_channel.drain();
            term.write_input(b"\x1b]0;title \x1b[3J end\x07").unwrap();
            let cleared_in_osc = term
                .event_channel
                .drain()
                .into_iter()
                .any(|e| matches!(e, crate::event::TermEvent::ScrollbackClear));
            assert!(!cleared_in_osc, "\\x1b[3J inside OSC 0 title must not emit ScrollbackClear");
            term.write_input(b"\x1b[3J").unwrap();
            let cleared_in_ground = term
                .event_channel
                .drain()
                .into_iter()
                .any(|e| matches!(e, crate::event::TermEvent::ScrollbackClear));
            assert!(cleared_in_ground, "Ground \\x1b[3J must emit ScrollbackClear");
        }
    }

    #[test]
    fn test_v0142_eleventh_pass_audit_regressions() {
        // 1. try_intercept_csi must NOT false-positive on extra CSI intermediate bytes
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            let _ = osc.process(b"\x1b[3$J\x1b[?1000$h");
            let events = ch.drain();
            let false_clear = events
                .iter()
                .any(|e| matches!(e, crate::event::TermEvent::ScrollbackClear));
            assert!(!false_clear, "CSI 3 $ J must not trigger ScrollbackClear");
            assert!(!osc.mouse_mode().basic, "CSI ? 1000 $ h must not enable mouse mode");
        }

        // 2. Oversized CSI (> 4096 bytes) must discard trailing params and enter Escape on 0x1B
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            let mut seq = Vec::with_capacity(5100);
            seq.extend_from_slice(b"\x1b[");
            seq.resize(5000, b'0');
            seq.extend_from_slice(b"\x1b]0;AfterBigCsi\x07");
            let out = osc.process(&seq);
            assert!(out.is_empty(), "oversized CSI must not leak trailing param bytes: {:?}", out);
            let has_title = ch.drain().into_iter().any(|e| {
                matches!(e, crate::event::TermEvent::WindowTitleChanged(ref t) if t == "AfterBigCsi")
            });
            assert!(has_title, "0x1B terminating oversized CSI must enter Escape and intercept OSC");
        }

        // 3. Sixel raster attrs `"` with smaller Ph;Pv and extra `;99` param must not clip or leak
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            let _ = osc.process(b"\x1bPq#1;2;100;0;0~~~\"1;1;1;1;99\x1b\\");
            let img = ch.drain().into_iter().find_map(|e| match e {
                crate::event::TermEvent::SixelImage(img) => Some(img),
                _ => None,
            }).expect("Sixel with late raster attrs must parse");
            assert_eq!(img.width, 3, "Sixel raster attrs must not shrink below scanned pixel width");
            assert_eq!(img.height, 6, "Sixel raster attrs must not shrink below scanned pixel height");
        }

        // 4. Split CSI 3 J across two write_input chunks must flush before trailing lines
        #[cfg(feature = "backend-wezterm")]
        {
            let backend = crate::backend::wezterm::WeztermBackend::new(3, 20).unwrap();
            let term = crate::term::Term::with_scrollback(backend, 3, 20, 100).expect("create Term");
            let _ = term.event_channel.drain();
            term.write_input(b"\x1b[3").unwrap();
            assert!(term.interceptor.lock().is_in_csi());
            term.write_input(b"Jhello\r\n").unwrap();
            assert!(term.interceptor.lock().is_in_ground());
        }
    }

    #[test]
    fn test_v0143_twelfth_pass_audit_regressions() {
        // 1. CSI 3 J (and leading-zero CSI 03 J) must set clear_scrollback_seen
        {
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            let _ = osc.process(b"\x1b[3J");
            assert!(osc.take_clear_scrollback_seen(), "CSI 3 J must set clear_scrollback_seen");
            let _ = osc.process(b"\x1b[03J");
            assert!(osc.take_clear_scrollback_seen(), "CSI 03 J must set clear_scrollback_seen");
        }

        // 2. ESC split across chunk boundary (`\x1b` then `[3J` + post-clear lines) must preserve post-clear scrollback
        #[cfg(feature = "backend-alacritty")]
        {
            let backend = crate::backend::alacritty::AlacrittyBackend::new(3, 20).unwrap();
            let term = crate::term::Term::with_scrollback(backend, 3, 20, 100).expect("create Term");
            for i in 0..8 {
                term.write_input(format!("OLD{i}\r\n").as_bytes()).unwrap();
            }
            let old_evs = term.drain_render_events();
            assert!(
                old_evs.iter().any(|e| matches!(
                    e,
                    crate::event::TermEvent::ScrollbackPush(_) | crate::event::TermEvent::ScrollbackPushBatch(_)
                )),
                "initial OLD lines must emit scrollback push events"
            );
            // Chunk 1 ends right after ESC
            term.write_input(b"\x1b").unwrap();
            assert!(term.interceptor.lock().is_in_escape());
            // Chunk 2 completes CSI 3 J and immediately emits new scrolled lines
            let mut chunk2 = b"[3J".to_vec();
            for i in 0..6 {
                chunk2.extend_from_slice(format!("NEW{i}\r\n").as_bytes());
            }
            term.write_input(&chunk2).unwrap();
            assert!(term.interceptor.lock().is_in_ground());
            let evs = term.drain_render_events();
            let clear_pos = evs.iter().position(|e| matches!(e, crate::event::TermEvent::ScrollbackClear))
                .expect("split ESC+[3J must emit ScrollbackClear");
            let has_new_after_clear = evs[clear_pos + 1..].iter().any(|e| match e {
                crate::event::TermEvent::ScrollbackPush(line) => {
                    let s: String = line.cells.iter().map(|c| c.chars[0]).collect();
                    s.starts_with("NEW")
                }
                crate::event::TermEvent::ScrollbackPushBatch(lines) => lines.iter().any(|line| {
                    let s: String = line.cells.iter().map(|c| c.chars[0]).collect();
                    s.starts_with("NEW")
                }),
                _ => false,
            });
            assert!(has_new_after_clear, "NEW lines must arrive AFTER ScrollbackClear");
        }

        // 3. WeztermBackend::keyboard_key must wait for newly encoded key even if output buf already has bytes
        #[cfg(feature = "backend-wezterm")]
        {
            use crate::backend::{Modifiers, TermKey, VtBackend};
            let mut backend = crate::backend::wezterm::WeztermBackend::new(4, 20).unwrap();
            // Trigger a DSR query first so ThreadedWriter queues a reply before keyboard_key
            backend.process_input(b"\x1b[6n").unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
            backend.keyboard_key(TermKey::Up, Modifiers::default());
            let mut buf = [0u8; 64];
            let n = backend.output_read(&mut buf);
            let out = &buf[..n];
            assert!(
                out.windows(3).any(|w| w == b"\x1b[A"),
                "Up keystroke must be flushed even when output buffer already held a query reply, got {:?}",
                out
            );
        }
    }

    #[test]
    fn test_v0144_thirteenth_pass_audit_regressions() {
        // 1. Overflowed DCS must reset overflow_utf8_cont on ESC so subsequent C1 ST (0x9C) terminates
        {
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            let mut input = vec![0x1B, b'P', b'q'];
            input.extend(std::iter::repeat_n(b'A', 16 * 1024 * 1024 + 64));
            input.extend_from_slice(&[0xE0, 0x1B, 0x80, 0x9C]);
            input.extend_from_slice(b"AFTER");
            let out = osc.process(&input);
            assert_eq!(out.len(), 5, "overflowed DCS must terminate at 0x9C after ESC+0x80");
            assert_eq!(out, b"AFTER");
            assert!(osc.is_in_ground());
        }

        // 2. handle_unscroll must saturate u32 CSI parameter to u16::MAX instead of wrapping
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            let _ = osc.process(b"\x1b[65536+T");
            let evs = ch.drain();
            assert!(
                evs.iter().any(|e| matches!(e, crate::event::TermEvent::Unscroll(u16::MAX))),
                "CSI 65536 + T must saturate to Unscroll(u16::MAX), got {:?}",
                evs
            );
        }
    }

    #[test]
    fn test_v0145_fourteenth_pass_audit_regressions() {
        // 1. Kitty Graphics I=<image_number> upload must not collide with anonymous (i=None, I=None) chunked transfer
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            // Start anonymous chunked transfer (key (0, 0))
            let _ = osc.process(b"\x1b_Ga=T,f=100,m=1;SGVs\x1b\\");
            // Interleave I=42 single-chunk transfer (key (0, 42))
            let _ = osc.process(b"\x1b_Ga=T,f=100,I=42,m=0;d29ybGQ=\x1b\\");
            // Finish anonymous transfer
            let _ = osc.process(b"\x1b_Gm=0;bG8=\x1b\\");
            let imgs: Vec<_> = ch
                .drain()
                .into_iter()
                .filter_map(|e| match e {
                    crate::event::TermEvent::KittyImage(img) => Some(img),
                    _ => None,
                })
                .collect();
            assert_eq!(imgs.len(), 2, "both I=42 and anonymous transfer must emit distinct KittyImages");
            assert_eq!(imgs[0].image_number, Some(42));
            if let Some(crate::image_storage::ImageSource::Inline(ref data)) = imgs[0].source {
                assert_eq!(data.as_slice(), b"world");
            } else {
                panic!("expected Inline source for I=42");
            }
            assert_eq!(imgs[1].image_number, None);
            if let Some(crate::image_storage::ImageSource::Inline(ref data)) = imgs[1].source {
                assert_eq!(data.as_slice(), b"Hello");
            } else {
                panic!("expected Inline source for anonymous transfer");
            }
        }

        // 2. Non-terminated OSC_1337_CLEAR prefix (`ClearScrollback=1`) must not abort scanning for subsequent CSI 3 J
        #[cfg(feature = "backend-alacritty")]
        {
            let backend = crate::backend::alacritty::AlacrittyBackend::new(3, 20).unwrap();
            let term = crate::term::Term::with_scrollback(backend, 3, 20, 100).expect("create Term");
            let mut chunk = b"\x1b]1337;ClearScrollback=1\x07".to_vec();
            for i in 0..6 {
                chunk.extend_from_slice(format!("OLD{i}\r\n").as_bytes());
            }
            chunk.extend_from_slice(b"\x1b[3J");
            for i in 0..6 {
                chunk.extend_from_slice(format!("NEW{i}\r\n").as_bytes());
            }
            term.write_input(&chunk).unwrap();
            let evs = term.drain_render_events();
            let clear_pos = evs
                .iter()
                .position(|e| matches!(e, crate::event::TermEvent::ScrollbackClear))
                .expect("subsequent CSI 3 J after ClearScrollback=1 must emit ScrollbackClear");
            let has_new_after = evs[clear_pos + 1..].iter().any(|e| match e {
                crate::event::TermEvent::ScrollbackPush(l) => {
                    l.cells.iter().map(|c| c.chars[0]).collect::<String>().starts_with("NEW")
                }
                crate::event::TermEvent::ScrollbackPushBatch(ls) => ls.iter().any(|l| {
                    l.cells.iter().map(|c| c.chars[0]).collect::<String>().starts_with("NEW")
                }),
                _ => false,
            });
            assert!(has_new_after, "NEW lines after CSI 3 J must arrive after ScrollbackClear");
        }
    }

    #[test]
    fn test_v0146_fifteenth_pass_audit_regressions() {
        // CSI 0 + T must normalize 0 -> 1 (emitting Unscroll(1) instead of no-op Unscroll(0))
        let ch = crate::event::create_event_channel();
        let mut osc = crate::osc_interceptor::OscInterceptor::new();
        osc.set_event_sender(ch.sender());
        let _ = osc.process(b"\x1b[0+T");
        let evs = ch.drain();
        assert!(
            evs.iter().any(|e| matches!(e, crate::event::TermEvent::Unscroll(1))),
            "CSI 0 + T must normalize to Unscroll(1), got {:?}",
            evs
        );
    }

    #[test]
    fn test_v0147_sixteenth_pass_audit_regressions() {
        // 1. Private-prefix CSI with omitted first param (`CSI = ; 2 u`) must parse as [0, 2], not [2]
        {
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            let _ = osc.process(b"\x1b[=;2u");
            assert_eq!(
                osc.kitty_keyboard_flags().to_bits(),
                0,
                "CSI =;2u (OR with 0) must keep flags=0, not SET flags=2"
            );
        }

        // 2. Kitty chunk cap rejection followed by explicit-ID m=0 must discard cleanly and not drop next anonymous image
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            for id in 1..=64u32 {
                let _ = osc.process(format!("\x1b_Ga=t,f=100,i={id},m=1;SGVs\x1b\\").as_bytes());
            }
            // 65th transfer hits cap
            let _ = osc.process(b"\x1b_Ga=T,f=100,i=65,m=1;SGVs\x1b\\");
            // Explicit-ID final chunk must be discarded and clear discarding state
            let _ = osc.process(b"\x1b_Gi=65,m=0;bG8=\x1b\\");
            let evs_after_65 = ch.drain();
            assert!(
                !evs_after_65.iter().any(|e| matches!(e, crate::event::TermEvent::KittyImage(_))),
                "capped explicit-ID m=0 must not leak partial KittyImage"
            );
            // Next unrelated anonymous single-chunk image must succeed
            let _ = osc.process(b"\x1b_Ga=T,f=100;SGVsbG8=\x1b\\");
            let evs_anon = ch.drain();
            assert!(
                evs_anon.iter().any(|e| matches!(e, crate::event::TermEvent::KittyImage(_))),
                "unrelated anonymous Kitty image after capped explicit-ID m=0 must not be dropped"
            );
        }

        // 3. WeztermBackend: clear_scrollback during alt-screen must not resurrect lines on alt-screen exit
        #[cfg(feature = "backend-wezterm")]
        {
            use crate::backend::VtBackend;
            let ch = crate::event::create_event_channel();
            let mut backend = crate::backend::wezterm::WeztermBackend::new(4, 20).unwrap();
            backend.set_event_sender(ch.sender());
            for i in 0..10 {
                backend.process_input(format!("LINE{i}\r\n").as_bytes()).unwrap();
            }
            let _ = ch.drain();
            backend.process_input(b"\x1b[?1049h").unwrap();
            backend.clear_scrollback();
            let _ = ch.drain();
            backend.process_input(b"\x1b[?1049l").unwrap();
            let evs = ch.drain();
            assert!(
                !evs.iter().any(|e| matches!(
                    e,
                    crate::event::TermEvent::ScrollbackPush(_) | crate::event::TermEvent::ScrollbackPushBatch(_)
                )),
                "cleared primary scrollback must not resurrect on alt-screen exit: {:?}",
                evs
            );
        }

        // 4. WeztermBackend & AlacrittyBackend: growing height during alt-screen must NOT emit ScrollbackClear on exit
        #[cfg(feature = "backend-wezterm")]
        {
            use crate::backend::VtBackend;
            let ch = crate::event::create_event_channel();
            let mut backend = crate::backend::wezterm::WeztermBackend::new(4, 20).unwrap();
            backend.set_event_sender(ch.sender());
            for i in 0..10 {
                backend.process_input(format!("L{i}\r\n").as_bytes()).unwrap();
            }
            let _ = ch.drain();
            backend.process_input(b"\x1b[?1049h").unwrap();
            backend.resize(20, 20).unwrap();
            let _ = ch.drain();
            backend.process_input(b"\x1b[?1049l").unwrap();
            let evs = ch.drain();
            assert!(
                !evs.iter().any(|e| matches!(e, crate::event::TermEvent::ScrollbackClear)),
                "growing height in alt-screen must not emit spurious ScrollbackClear on wezterm exit"
            );
        }
        #[cfg(feature = "backend-alacritty")]
        {
            use crate::backend::VtBackend;
            let ch = crate::event::create_event_channel();
            let mut backend = crate::backend::alacritty::AlacrittyBackend::new(4, 20).unwrap();
            backend.set_event_sender(ch.sender());
            for i in 0..10 {
                backend.process_input(format!("L{i}\r\n").as_bytes()).unwrap();
            }
            let _ = ch.drain();
            backend.process_input(b"\x1b[?1049h").unwrap();
            backend.resize(20, 20).unwrap();
            let _ = ch.drain();
            backend.process_input(b"\x1b[?1049l").unwrap();
            let evs = ch.drain();
            assert!(
                !evs.iter().any(|e| matches!(e, crate::event::TermEvent::ScrollbackClear)),
                "growing height in alt-screen must not emit spurious ScrollbackClear on alacritty exit"
            );
        }
    }

    #[test]
    fn test_v0148_seventeenth_pass_audit_regressions() {
        // 1. RIS (\x1bc) must clear in-flight Kitty chunk state so subsequent anonymous images are not corrupted
        {
            let ch = crate::event::create_event_channel();
            let mut osc = crate::osc_interceptor::OscInterceptor::new();
            osc.set_event_sender(ch.sender());
            // Start chunked transfer for i=42 and abandon it before m=0
            let _ = osc.process(b"\x1b_Ga=t,f=100,i=42,m=1;SGVs\x1b\\");
            // RIS resets terminal modes and in-flight Kitty chunk state
            let _ = osc.process(b"\x1bc");
            let _ = ch.drain();
            // New anonymous single-chunk image must emit cleanly with only its own payload ("bG8=" -> "lo")
            let _ = osc.process(b"\x1b_Ga=T,f=100;bG8=\x1b\\");
            let img = ch.drain().into_iter().find_map(|e| match e {
                crate::event::TermEvent::KittyImage(img) => Some(img),
                _ => None,
            }).expect("post-RIS anonymous Kitty image must be emitted");
            assert_eq!(img.image_id, None, "post-RIS anonymous image must not inherit pre-RIS i=42");
            if let Some(crate::image_storage::ImageSource::Inline(ref data)) = img.source {
                assert_eq!(data, b"lo", "post-RIS image payload must not include abandoned pre-RIS chunk");
            } else {
                panic!("expected Inline source");
            }
        }

        // 2. AlacrittyBackend::set_max_scrollback(0) in alt-screen must not resurrect primary history on exit
        #[cfg(feature = "backend-alacritty")]
        {
            use crate::backend::VtBackend;
            let ch = crate::event::create_event_channel();
            let mut backend = crate::backend::alacritty::AlacrittyBackend::new(4, 20).unwrap();
            backend.set_event_sender(ch.sender());
            for i in 0..10 {
                backend.process_input(format!("OLD{i}\r\n").as_bytes()).unwrap();
            }
            let _ = ch.drain();
            backend.process_input(b"\x1b[?1049h").unwrap();
            backend.set_max_scrollback(0);
            let _ = ch.drain();
            backend.process_input(b"\x1b[?1049l").unwrap();
            let evs = ch.drain();
            assert!(
                !evs.iter().any(|e| matches!(
                    e,
                    crate::event::TermEvent::ScrollbackPush(_) | crate::event::TermEvent::ScrollbackPushBatch(_)
                )),
                "alacritty set_max_scrollback(0) in alt-screen must not resurrect old scrollback on exit"
            );
        }

        // 3. WeztermBackend & AlacrittyBackend: deferred clear_scrollback + RIS + trailing primary lines in same chunk
        #[cfg(feature = "backend-wezterm")]
        {
            use crate::backend::VtBackend;
            let ch = crate::event::create_event_channel();
            let mut backend = crate::backend::wezterm::WeztermBackend::new(3, 20).unwrap();
            backend.set_event_sender(ch.sender());
            for i in 0..6 {
                backend.process_input(format!("PRE{i}\r\n").as_bytes()).unwrap();
            }
            let _ = ch.drain();
            backend.process_input(b"\x1b[?1049h").unwrap();
            backend.clear_scrollback();
            let _ = ch.drain();
            let mut chunk = b"\x1bc".to_vec();
            for i in 0..8 {
                chunk.extend_from_slice(format!("POST{i}\r\n").as_bytes());
            }
            backend.process_input(&chunk).unwrap();
            let evs = ch.drain();
            let has_post = evs.iter().any(|e| match e {
                crate::event::TermEvent::ScrollbackPush(l) => {
                    l.cells.iter().map(|c| c.chars[0]).collect::<String>().starts_with("POST")
                }
                crate::event::TermEvent::ScrollbackPushBatch(ls) => ls.iter().any(|l| {
                    l.cells.iter().map(|c| c.chars[0]).collect::<String>().starts_with("POST")
                }),
                _ => false,
            });
            assert!(has_post, "wezterm post-RIS primary lines must not be wiped by deferred alt-screen clear");
        }
        #[cfg(feature = "backend-alacritty")]
        {
            use crate::backend::VtBackend;
            let ch = crate::event::create_event_channel();
            let mut backend = crate::backend::alacritty::AlacrittyBackend::new(3, 20).unwrap();
            backend.set_event_sender(ch.sender());
            for i in 0..6 {
                backend.process_input(format!("PRE{i}\r\n").as_bytes()).unwrap();
            }
            let _ = ch.drain();
            backend.process_input(b"\x1b[?1049h").unwrap();
            backend.clear_scrollback();
            let _ = ch.drain();
            let mut chunk = b"\x1bc".to_vec();
            for i in 0..8 {
                chunk.extend_from_slice(format!("POST{i}\r\n").as_bytes());
            }
            backend.process_input(&chunk).unwrap();
            let evs = ch.drain();
            let has_post = evs.iter().any(|e| match e {
                crate::event::TermEvent::ScrollbackPush(l) => {
                    l.cells.iter().map(|c| c.chars[0]).collect::<String>().starts_with("POST")
                }
                crate::event::TermEvent::ScrollbackPushBatch(ls) => ls.iter().any(|l| {
                    l.cells.iter().map(|c| c.chars[0]).collect::<String>().starts_with("POST")
                }),
                _ => false,
            });
            assert!(has_post, "alacritty post-RIS primary lines must not be wiped by deferred alt-screen clear");
        }
    }
}
