//! WezTerm VT Backend (`tattoy-wezterm-term`).

use super::{
    encode_unichar, Cell, CellAttrs, Color, CursorPos, DamageRegion, Modifiers, TermKey,
    UnderlineStyle, VtBackend,
};
#[cfg(feature = "backend-wezterm")]
use super::{TextCursor, TextRow};
use crate::event::EventSender;
use anyhow::Result;

#[cfg(feature = "backend-wezterm")]
mod imp {
    use super::*;
    use crate::backend::MovedCells;
    use crate::event::TermEvent;
    use crate::scrollback::ScrollbackLine;
    use parking_lot::{Condvar, Mutex, RwLock};
    use std::borrow::Cow;
    use std::io;
    use std::sync::Arc;
    use std::time::Duration;
    use wezterm_term::color::{ColorAttribute, ColorPalette, SrgbaTuple};
    use wezterm_term::{CellAttributes, Hyperlink, KeyCode, KeyModifiers, TerminalConfiguration, Underline};

    const INPUT_CHUNK_BYTES: usize = 32768;
    const HISTORY_FLUSH_THRESHOLD: usize = 8192;
    /// Generous internal staging buffer (> HISTORY_FLUSH_THRESHOLD) so WezTerm's
    /// internal scrollback ring never saturates before `capture_scrollback_locked`
    /// flushes lines into our unified `RingScrollback` (which enforces user max_scrollback).
    const INTERNAL_SCROLLBACK_BUFFER: usize = 16384;
    /// Split large bursts so at most this many newlines are fed before draining scrollback.
    const MAX_NEWLINES_PER_CHUNK: usize = 256;
    /// The longest text of one character, with its marks.
    const MAX_CHARACTER_BYTES: usize = 128;

    /// Stateful scanner that detects when a byte stream completes a terminal query
    /// sequence (DSR/CPR, DA1/DA2/DA3, DECRQM, XTWINOPS, Kitty keyboard query,
    /// OSC color/clipboard query, DCS query, DECID, or ENQ) that causes WezTerm to
    /// asynchronously write a response to `output`.
    /// Tracking state across `process_input` chunks ensures split queries (e.g.
    /// `b"\x1b["` followed by `b"6n"`) neither stall 50ms on chunk 1 nor drop the
    /// async reply on chunk 2.
    #[derive(Debug, Default)]
    pub(super) struct WeztermQueryScanner {
        state: QueryScanState,
    }

    #[derive(Debug, Default, Clone, Copy)]
    enum QueryScanState {
        #[default]
        Ground,
        Esc,
        Csi { first_param: Option<u8>, prev_byte: u8 },
        Osc { saw_q: bool, saw_esc: bool },
        Dcs { saw_esc: bool },
    }

    impl WeztermQueryScanner {
        /// Whether what comes next is text, not the rest of a sequence.
        pub(super) fn is_ground(&self) -> bool {
            matches!(self.state, QueryScanState::Ground)
        }

        #[inline]
        fn handle_esc_byte(&mut self, b: u8) -> bool {
            match b {
                b'[' => {
                    self.state = QueryScanState::Csi {
                        first_param: None,
                        prev_byte: 0,
                    };
                    false
                }
                b']' => {
                    self.state = QueryScanState::Osc {
                        saw_q: false,
                        saw_esc: false,
                    };
                    false
                }
                b'P' => {
                    self.state = QueryScanState::Dcs { saw_esc: false };
                    false
                }
                b'Z' => {
                    self.state = QueryScanState::Ground;
                    true
                }
                0x1b => {
                    self.state = QueryScanState::Esc;
                    false
                }
                _ => {
                    self.state = QueryScanState::Ground;
                    false
                }
            }
        }

        pub(super) fn feed(&mut self, data: &[u8]) -> bool {
            let mut triggered = false;
            for &b in data {
                match self.state {
                    QueryScanState::Ground => {
                        if b == 0x05 {
                            triggered = true;
                        } else if b == 0x1b {
                            self.state = QueryScanState::Esc;
                        }
                    }
                    QueryScanState::Esc => {
                        if self.handle_esc_byte(b) {
                            triggered = true;
                        }
                    }
                    QueryScanState::Csi {
                        first_param,
                        prev_byte,
                    } => {
                        if (0x40..=0x7e).contains(&b) {
                            let is_query = match b {
                                b'n' | b'c' | b't' | b'x' | b'y' => true,
                                b'p' => prev_byte == b'$',
                                b'u' => first_param == Some(b'?'),
                                b'q' => first_param == Some(b'>'),
                                _ => false,
                            };
                            if is_query {
                                triggered = true;
                            }
                            self.state = QueryScanState::Ground;
                        } else if b == 0x1b {
                            self.state = QueryScanState::Esc;
                        } else if b == 0x18 || b == 0x1a {
                            self.state = QueryScanState::Ground;
                        } else {
                            self.state = QueryScanState::Csi {
                                first_param: first_param.or(Some(b)),
                                prev_byte: b,
                            };
                        }
                    }
                    QueryScanState::Osc { saw_q, saw_esc } => {
                        if saw_esc {
                            if b == b'\\' {
                                if saw_q {
                                    triggered = true;
                                }
                                self.state = QueryScanState::Ground;
                            } else if b == 0x1b {
                                self.state = QueryScanState::Osc {
                                    saw_q,
                                    saw_esc: true,
                                };
                            } else if self.handle_esc_byte(b) {
                                triggered = true;
                            }
                        } else if b == 0x07 || b == 0x9c {
                            if saw_q {
                                triggered = true;
                            }
                            self.state = QueryScanState::Ground;
                        } else if b == 0x1b {
                            self.state = QueryScanState::Osc {
                                saw_q,
                                saw_esc: true,
                            };
                        } else if b == 0x18 || b == 0x1a {
                            self.state = QueryScanState::Ground;
                        } else if b == b'?' {
                            self.state = QueryScanState::Osc {
                                saw_q: true,
                                saw_esc: false,
                            };
                        }
                    }
                    QueryScanState::Dcs { saw_esc } => {
                        if saw_esc {
                            if b == b'\\' {
                                triggered = true;
                                self.state = QueryScanState::Ground;
                            } else if b == 0x1b {
                                self.state = QueryScanState::Dcs { saw_esc: true };
                            } else if self.handle_esc_byte(b) {
                                triggered = true;
                            }
                        } else if b == 0x9c {
                            triggered = true;
                            self.state = QueryScanState::Ground;
                        } else if b == 0x1b {
                            self.state = QueryScanState::Dcs { saw_esc: true };
                        } else if b == 0x18 || b == 0x1a {
                            self.state = QueryScanState::Ground;
                        }
                    }
                }
            }
            triggered
        }
    }

    struct SharedWriterState {
        buf: std::collections::VecDeque<u8>,
        flush_gen: u64,
        /// How many times `SYNC_MARK` has come.
        synced: u64,
    }

    /// The terminal writes from a thread of its own.  This, sent the same way as a
    /// paste, comes after all replies so far.  It is never given to the program.
    const SYNC_MARK: &str = "\0vtermrs-sync\0";

    /// How long to wait for `SYNC_MARK`, which only takes this long on a very busy computer.
    const SYNC_TIMEOUT: Duration = Duration::from_millis(500);

    /// Shared `io::Write` sink passed to `wezterm_term::Terminal` so all terminal
    /// query responses (DA1/DA2, DSR, CPR, OSC) and `key_down` outputs land in `output_buffer`.
    struct SharedWriter(Arc<(Mutex<SharedWriterState>, Condvar)>);

    impl io::Write for SharedWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut state = self.0 .0.lock();
            let text = buf.strip_suffix(b"\x1b[201~").unwrap_or(buf);
            let replies = if let Some(text) = text.strip_suffix(SYNC_MARK.as_bytes()) {
                state.synced += 1;
                text.strip_suffix(b"\x1b[200~").unwrap_or(text)
            } else {
                buf
            };
            crate::backend::push_bounded_output_deque(&mut state.buf, replies);
            self.0 .1.notify_all();
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            let mut state = self.0 .0.lock();
            state.flush_gen = state.flush_gen.wrapping_add(1);
            self.0 .1.notify_all();
            Ok(())
        }
    }

    #[derive(Debug)]
    struct WeztermConfig {
        scrollback_size: usize,
        custom_fg: Option<(u8, u8, u8)>,
        custom_bg: Option<(u8, u8, u8)>,
    }

    #[derive(Debug)]
    struct SharedConfig(RwLock<WeztermConfig>);

    impl TerminalConfiguration for SharedConfig {
        fn scrollback_size(&self) -> usize {
            self.0.read().scrollback_size
        }

        fn color_palette(&self) -> ColorPalette {
            let mut palette = ColorPalette::default();
            let cfg = self.0.read();
            if let Some((r, g, b)) = cfg.custom_fg {
                palette.foreground =
                    SrgbaTuple(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0);
            }
            if let Some((r, g, b)) = cfg.custom_bg {
                palette.background =
                    SrgbaTuple(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0);
            }
            palette
        }
    }

    /// The start of TEXT that continues the character before it: marks without a
    /// width, and what a joiner (ZWJ) joins. AFTER_JOINER tells that the character
    /// before ends with one.
    pub fn continuation(text: &str, after_joiner: bool) -> &str {
        let mut joins = after_joiner;
        let end = text.char_indices().find_map(|(i, c)| {
            // wezterm drops what has no width by its own table, like some vowels
            // of Hindi that other tables give a cell.
            let continues = !c.is_control()
                && !is_letter_without_width(c)
                && (joins && c != ' '
                    || wezterm_term::grapheme_column_width(c.encode_utf8(&mut [0; 4]), None) == 0);
            joins = c == '\u{200d}';
            (!continues).then_some(i)
        });
        &text[..end.unwrap_or(text.len())]
    }

    /// Whether C is a vowel or sign of Myanmar that other terminals, and Emacs, give
    /// a cell; wezterm drops it, as it has no width in its table.
    fn is_letter_without_width(c: char) -> bool {
        matches!(c, '\u{102b}' | '\u{102c}' | '\u{1038}')
    }

    /// Where the first `is_letter_without_width' in BYTES is.
    fn letter_without_width(bytes: &[u8]) -> Option<usize> {
        memchr::memmem::find_iter(bytes, b"\xE1\x80")
            .find(|&i| matches!(bytes.get(i + 2), Some(0xAB | 0xAC | 0xB8)))
    }

    /// How many of the last BYTES are the start of a character that is cut off.
    fn cut_off(bytes: &[u8]) -> usize {
        let tail = &bytes[bytes.len().saturating_sub(3)..];
        let Some(back) = tail.iter().rev().position(|&b| b & 0xC0 != 0x80) else {
            return 0;
        };
        let lead = tail[tail.len() - 1 - back];
        let len = match lead {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => 1,
        };
        if back + 1 < len { back + 1 } else { 0 }
    }

    /// BYTES without the controls U+0080 to U+009F. The library takes them for sequences
    /// such as CSI, past everything that looks at sequences here; other backends do not.
    fn without_c1(bytes: &[u8]) -> Cow<'_, [u8]> {
        let is_c1 = |i: usize| matches!(bytes.get(i + 1), Some(0x80..=0x9F));
        if !memchr::memchr_iter(0xC2, bytes).any(is_c1) {
            return Cow::Borrowed(bytes);
        }
        let mut kept = Vec::with_capacity(bytes.len());
        let mut from = 0;
        for i in memchr::memchr_iter(0xC2, bytes).filter(|&i| is_c1(i)) {
            kept.extend_from_slice(&bytes[from..i]);
            from = i + 2;
        }
        kept.extend_from_slice(&bytes[from..]);
        Cow::Owned(kept)
    }

    /// How many of BYTES to feed at once so that each row they wrap is still on a
    /// screen of ROWS rows afterwards. This breaks no character that is made of
    /// several code points, so a piece can be longer than that.
    pub fn piece_with_visible_rows(bytes: &[u8], rows: u16, cols: u16) -> usize {
        // Each column takes a byte at least, and a wide character can leave one free.
        let bytes_per_row = usize::from(cols).saturating_sub(1).max(1);
        // The first character can wrap in any case.
        let budget = usize::from(rows).saturating_sub(2) * bytes_per_row;
        let mut used = 0;
        let mut safe = None;
        for (i, &byte) in bytes.iter().enumerate() {
            // ASCII, Hangul and most Han never continue a character, except after a
            // joiner (ZWJ).
            // After 0xED there are also Hangul vowels, which do.
            let starts = match byte {
                0xED => bytes.get(i + 1).is_some_and(|&next| next < 0x9E),
                _ => byte < 0x80 || (0xE4..=0xEC).contains(&byte),
            };
            if i > 0 && starts && !bytes[..i].ends_with(b"\xE2\x80\x8D") {
                safe = Some(i);
            }
            used += if byte == b'\n' { bytes_per_row } else { 1 };
            if used > budget {
                if let Some(end) = safe {
                    return end;
                }
            }
        }
        bytes.len()
    }

    /// The start, the end and the count of the first REP sequence (CSI n b) in BYTES.
    fn repeat_sequence(bytes: &[u8]) -> Option<(usize, usize, usize)> {
        memchr::memmem::find_iter(bytes, b"\x1b[").find_map(|start| {
            let count = &bytes[start + 2..];
            let digits = count.iter().take_while(|b| b.is_ascii_digit()).count();
            let end = start + 2 + digits + 1;
            let number = count[..digits]
                .iter()
                .fold(0, |n: usize, b| n.saturating_mul(10).saturating_add(usize::from(b - b'0')));
            (count.get(digits) == Some(&b'b')).then_some((start, end, number.max(1)))
        })
    }

    /// Makes the pen write cells of the type "input". Cells that are erased never have it,
    /// though they get reverse video from the pen, which no other backend does.
    const MARK_WRITTEN: &[u8] = b"\x1b]133;B\x1b\\";

    /// The end of the first SGR sequence in BYTES that can turn on reverse video. It can
    /// also be one with 7 as a part of a color.
    fn reverse_sequence_end(bytes: &[u8]) -> Option<usize> {
        memchr::memmem::find_iter(bytes, b"\x1b[").find_map(|start| {
            let body = &bytes[start + 2..];
            let len = body.iter().take_while(|b| matches!(b, b'0'..=b';')).count();
            let reverses = body.get(len) == Some(&b'm')
                && body[..len].split(|&b| b == b';').any(|param| {
                    param.split_last().is_some_and(|(last, zeros)| {
                        *last == b'7' && zeros.iter().all(|&b| b == b'0')
                    })
                });
            reverses.then_some(start + 2 + len + 1)
        })
    }

    /// The end of the first sequence in BYTES that restores the cursor (ESC 8, CSI u) or
    /// that resets the terminal (ESC c), and so can show the main screen.
    pub fn restore_sequence_end(bytes: &[u8]) -> Option<usize> {
        memchr::memchr_iter(b'\x1b', bytes).find_map(|start| match bytes[start + 1..] {
            [b'8' | b'c', ..] => Some(start + 2),
            [b'[', b'u', ..] => Some(start + 3),
            _ => None,
        })
    }

    /// The start and the length of the first sequence in BYTES that moves cells sideways.
    fn moved_cells_sequence(bytes: &[u8]) -> Option<(usize, usize, MovedCells)> {
        memchr::memmem::find_iter(bytes, b"\x1b[").find_map(|start| {
            let (moved, len) = MovedCells::parse(&bytes[start + 2..])?;
            Some((start, 2 + len, moved))
        })
    }

    /// Whether left and right margins (mode 69) are on after BYTES, if they were ON before.
    fn side_margins_after(bytes: &[u8], on: bool) -> bool {
        const SET: &[u8] = b"\x1b[?69h";
        // Searching backwards is much slower, and hardly any output has it.
        if !on && memchr::memmem::find(bytes, SET).is_none() {
            return false;
        }
        let last = |sequence: &[u8]| memchr::memmem::rfind(bytes, sequence);
        let set = last(SET);
        let reset = last(b"\x1b[?69l").max(last(b"\x1bc")).max(last(b"\x1b[!p"));
        reset.is_none() || set > reset
    }

pub struct WeztermBackend {
        terminal: Arc<Mutex<wezterm_term::Terminal>>,
        config: Arc<SharedConfig>,
        rows: u16,
        cols: u16,
        output: Arc<(Mutex<SharedWriterState>, Condvar)>,
        pending_async_write: bool,
        /// How many times `SYNC_MARK` was sent.
        syncs: u64,
        /// The start of a character at the end of the last input.
        cut_off: Vec<u8>,
        query_scanner: WeztermQueryScanner,
        damage: DamageRegion,
        last_render_seqno: usize,
        is_invalidated: bool,
        event_tx: Option<EventSender>,
        prev_scrollback_len: usize,
        /// Columns of the lines counted by `prev_scrollback_len`.
        captured_cols: u16,
        prev_alt_screen: bool,
        pending_clear_scrollback_on_primary: bool,
        /// The main screen's cursor when the alternate screen was shown, and
        /// whether the size changed since.
        hidden_cursor: Option<(TextCursor, bool)>,
        /// Whether a saved cursor can be outside of the screen.
        is_narrowed: bool,
        /// Programs use left and right margins, whose columns only the library knows.
        side_margins: bool,
        resized_in_alt_screen: bool,
        /// The main screen got another width while the alternate one was shown.
        has_unrepaired_rows: bool,
        initial_title: String,
    }

    struct WeztermAlertHandler {
        tx: EventSender,
    }

    impl wezterm_term::AlertHandler for WeztermAlertHandler {
        fn alert(&mut self, alert: wezterm_term::Alert) {
            if matches!(alert, wezterm_term::Alert::Bell) {
                let _ = self.tx.send(TermEvent::Bell);
            }
        }
    }

    impl WeztermBackend {
        pub fn set_event_sender(&mut self, tx: EventSender) {
            self.terminal
                .lock()
                .set_notification_handler(Box::new(WeztermAlertHandler { tx: tx.clone() }));
            self.event_tx = Some(tx);
        }

        pub fn is_invalidated(&self) -> bool {
            self.is_invalidated
        }

        pub fn clear_invalidated(&mut self) {
            self.is_invalidated = false;
        }

        pub fn set_default_colors(&mut self, fg: (u8, u8, u8), bg: (u8, u8, u8)) {
            let mut cfg = self.config.0.write();
            cfg.custom_fg = Some(fg);
            cfg.custom_bg = Some(bg);
        }

        #[inline]
        fn convert_color(color: ColorAttribute) -> Color {
            match color {
                ColorAttribute::Default => Color::Default,
                ColorAttribute::PaletteIndex(idx) => Color::Indexed(idx),
                ColorAttribute::TrueColorWithPaletteFallback(rgba, _)
                | ColorAttribute::TrueColorWithDefaultFallback(rgba) => {
                    let (r, g, b, _) = rgba.to_srgb_u8();
                    Color::Rgb(r, g, b)
                }
            }
        }

        /// Whether a cell with ATTRS is shown in reverse video, see `MARK_WRITTEN`. All that
        /// resets the pen turns off both reverse video and the mark.
        #[inline]
        fn is_reverse(attrs: &CellAttributes) -> bool {
            attrs.reverse() && attrs.semantic_type() == wezterm_term::SemanticType::Input
        }

        #[inline]
        fn convert_attrs(attrs: &CellAttributes) -> CellAttrs {
            let mut flags = CellAttrs::empty();
            if attrs.intensity() == wezterm_term::Intensity::Bold {
                flags.insert(CellAttrs::BOLD);
            } else if attrs.intensity() == wezterm_term::Intensity::Half {
                flags.insert(CellAttrs::DIM);
            }
            if attrs.italic() {
                flags.insert(CellAttrs::ITALIC);
            }
            if attrs.underline() != Underline::None {
                flags.insert(CellAttrs::UNDERLINE);
            }
            if attrs.blink() != wezterm_term::Blink::None {
                flags.insert(CellAttrs::BLINK);
            }
            if Self::is_reverse(attrs) {
                flags.insert(CellAttrs::REVERSE);
            }
            if attrs.strikethrough() {
                flags.insert(CellAttrs::STRIKE);
            }
            if attrs.overline() {
                flags.insert(CellAttrs::OVERLINE);
            }
            if attrs.invisible() {
                flags.insert(CellAttrs::CONCEAL);
            }
            flags
        }

        #[inline]
        fn convert_underline_style(underline: Underline) -> UnderlineStyle {
            match underline {
                Underline::None => UnderlineStyle::None,
                Underline::Single => UnderlineStyle::Single,
                Underline::Double => UnderlineStyle::Double,
                Underline::Curly => UnderlineStyle::Curly,
                Underline::Dotted => UnderlineStyle::Dotted,
                Underline::Dashed => UnderlineStyle::Dashed,
            }
        }

        #[inline]
        fn convert_wez_line_cells(line: &mut wezterm_term::Line, cols: usize) -> Vec<Cell> {
            let wez_cells = line.cells_mut();
            let cell_count = wez_cells.len().min(cols);
            let mut result = vec![Cell::unwritten(); cols];

            let mut col = 0;
            let mut last_cell_col: Option<usize> = None;
            while col < cell_count {
                let wez_cell = &wez_cells[col];
                let width = wez_cell.width();

                if width == 0 {
                    // Preserve non-empty zero-width cells (e.g., Myanmar U+102C) by
                    // attaching their codepoints to the preceding cell instead of dropping them.
                    let s = wez_cell.str();
                    if !s.is_empty() && s != " " {
                        if let Some(prev_col) = last_cell_col {
                            let prev = &mut result[prev_col];
                            for ch in s.chars() {
                                if (prev.char_count as usize) < prev.chars.len() {
                                    prev.chars[prev.char_count as usize] = ch;
                                    prev.char_count += 1;
                                }
                            }
                        }
                    }
                    result[col] = Cell {
                        chars: ['\0'; 6],
                        char_count: 0,
                        width: 0,
                        fg: Color::Default,
                        bg: Color::Default,
                        attrs: CellAttrs::empty(),
                        underline_style: UnderlineStyle::None,
                        underline_color: None,
                    };
                    col += 1;
                    continue;
                }
                last_cell_col = Some(col);

                let mut chars = ['\0'; 6];
                let mut char_count = 0;
                for ch in wez_cell.str().chars().take(6) {
                    chars[char_count] = ch;
                    char_count += 1;
                }
                let attrs = wez_cell.attrs();
                let fg = Self::convert_color(attrs.foreground());
                let bg = Self::convert_color(attrs.background());
                let cell_attrs = Self::convert_attrs(attrs);
                let underline_style = Self::convert_underline_style(attrs.underline());
                let underline_color = match attrs.underline_color() {
                    ColorAttribute::Default => None,
                    other => Some(Self::convert_color(other)),
                };

                result[col] = Cell {
                    chars,
                    char_count: char_count as u8,
                    width: width as u8,
                    fg: fg.clone(),
                    bg: bg.clone(),
                    attrs: cell_attrs,
                    underline_style,
                    underline_color: underline_color.clone(),
                };

                // Mark trailing continuation columns of wide characters with width = 0.
                if width > 1 {
                    for offset in 1..width {
                        if col + offset < cols {
                            result[col + offset] = Cell {
                                chars: ['\0'; 6],
                                char_count: 0,
                                width: 0,
                                fg: fg.clone(),
                                bg: bg.clone(),
                                attrs: cell_attrs,
                                underline_style,
                                underline_color: underline_color.clone(),
                            };
                        }
                    }
                    col += width;
                } else {
                    col += 1;
                }
            }

            result
        }

        fn text_row(line: &wezterm_term::Line) -> TextRow {
            TextRow {
                // The second half of a last wide character can be missing.
                len: Self::last_character(line).map_or(0, |(_, end)| end).max(line.len()),
                wrapped: line.last_cell_was_wrapped(),
                blank: line.is_whitespace(),
            }
        }

        /// wezterm notes a wrap in the last cell, but looks for it in the last
        /// character, which starts one cell before if it is wide.
        fn repair_wrap(line: &mut wezterm_term::Line) {
            let cells = line.cells_mut_for_attr_changes_only();
            if !cells.last().is_some_and(|tail| tail.attrs().wrapped()) {
                return;
            }
            if let [.., character, _tail] = cells {
                if character.width() > 1 {
                    character.attrs_mut().set_wrapped(true);
                }
            }
        }

        /// Prepare the marks of wraps on the main screen for another width. The library
        /// takes them off the last cell only, so that a wide character keeps its mark when
        /// rows are joined. If the text ends with it, the line would go on in the next one
        /// the time after. Lines that go on after the last row would be lost.
        ///
        /// Such a character gets an implicit link, which programs cannot make, with its
        /// index in the returned list of the links that these characters had.
        fn prepare_rewrap(terminal: &mut wezterm_term::Terminal) -> Vec<Option<Arc<Hyperlink>>> {
            let mut links = Vec::new();
            let count = terminal.screen().scrollback_rows();
            let cursor_row = Self::cursor_row(terminal);
            let screen = terminal.screen_mut();
            // Whether the rows below are blank, and those with the rest of the line.
            let mut is_end = true;
            let mut is_rest_blank = true;
            for row in (0..count).rev() {
                let line = screen.line_mut(row);
                let is_blank = line.is_whitespace();
                let mut is_wrapped = line.last_cell_was_wrapped();
                if is_wrapped {
                    let character = Self::last_character(line);
                    if is_end && (row + 1 == count || row >= cursor_row) {
                        Self::clear_wrap(line);
                        is_wrapped = false;
                    } else if let (true, Some((start, end))) = (is_rest_blank, character) {
                        if end > start + 1 {
                            let mark = Hyperlink::new_implicit(links.len().to_string());
                            let attrs = line.cells_mut_for_attr_changes_only()[start].attrs_mut();
                            links.push(attrs.hyperlink().cloned());
                            attrs.set_hyperlink(Some(Arc::new(mark)));
                        }
                    }
                }
                is_rest_blank = is_blank && (!is_wrapped || is_rest_blank);
                is_end &= is_blank;
            }
            links
        }

        /// The index that `prepare_rewrap` gave to a character with ATTRS.
        fn end_of_text(attrs: &CellAttributes) -> Option<usize> {
            let link = attrs.hyperlink().filter(|link| link.is_implicit())?;
            link.uri().parse().ok()
        }

        fn clear_wrap(line: &mut wezterm_term::Line) {
            for cell in line.cells_mut_for_attr_changes_only().iter_mut().rev().take(2) {
                cell.attrs_mut().set_wrapped(false);
            }
        }

        /// Take the marks off the characters in LINE that no longer end a row, or that
        /// `prepare_rewrap` found to end their text. LINKS is what it returned.
        fn clear_old_wraps(line: &mut wezterm_term::Line, links: &[Option<Arc<Hyperlink>>]) {
            let mut last = None;
            let mut has_old = false;
            for cell in line.visible_cells() {
                has_old |= last.is_some_and(|(_, is_wrapped)| is_wrapped)
                    || Self::end_of_text(cell.attrs()).is_some();
                last = Some((cell.cell_index(), cell.attrs().wrapped()));
            }
            let (true, Some((last, _))) = (has_old, last) else {
                return;
            };
            for (column, cell) in line.cells_mut_for_attr_changes_only().iter_mut().enumerate() {
                let end_of_text = Self::end_of_text(cell.attrs());
                if end_of_text.is_some() || (column < last && cell.attrs().wrapped()) {
                    cell.attrs_mut().set_wrapped(false);
                }
                if let Some(index) = end_of_text {
                    let link = links.get(index).cloned().flatten();
                    cell.attrs_mut().set_hyperlink(link);
                }
            }
        }

        /// Call FUNCTION while the main screen is the active one, which is the only one
        /// that can be reached. Return false if a sequence that is not complete prevents it.
        fn on_main_screen(
            &self,
            terminal: &mut wezterm_term::Terminal,
            function: impl FnOnce(&mut wezterm_term::Terminal),
        ) -> bool {
            if !terminal.is_alt_screen_active() {
                function(terminal);
                return true;
            }
            if !self.query_scanner.is_ground() {
                return false;
            }
            // These erase nothing and leave the cursors alone, but not the attributes.
            let pen = Self::pen_sequence(&terminal.pen());
            terminal.advance_bytes("\x1b[?47l");
            function(terminal);
            terminal.advance_bytes("\x1b[?47h");
            terminal.advance_bytes(pen);
            true
        }

        /// What sets the attributes of new text to ATTRS, if they are the default ones.
        fn pen_sequence(attrs: &CellAttributes) -> Vec<u8> {
            use wezterm_term::{Blink, Intensity};
            let mut sgr = String::from("\x1b[0");
            let mut add = |is_set: bool, code: &str| {
                if is_set {
                    sgr.push(';');
                    sgr.push_str(code);
                }
            };
            add(attrs.intensity() == Intensity::Bold, "1");
            add(attrs.intensity() == Intensity::Half, "2");
            add(attrs.italic(), "3");
            add(attrs.blink() == Blink::Slow, "5");
            add(attrs.blink() == Blink::Rapid, "6");
            add(attrs.reverse(), "7");
            add(attrs.invisible(), "8");
            add(attrs.strikethrough(), "9");
            add(attrs.overline(), "53");
            match attrs.underline() {
                Underline::None => {}
                Underline::Single => add(true, "4"),
                Underline::Double => add(true, "21"),
                Underline::Curly => add(true, "4:3"),
                Underline::Dotted => add(true, "4:4"),
                Underline::Dashed => add(true, "4:5"),
            }
            for (code, color) in [
                (38, attrs.foreground()),
                (48, attrs.background()),
                (58, attrs.underline_color()),
            ] {
                match Self::convert_color(color) {
                    Color::Default => {}
                    Color::Indexed(index) => add(true, &format!("{code}:5:{index}")),
                    Color::Rgb(r, g, b) => add(true, &format!("{code}:2::{r}:{g}:{b}")),
                }
            }
            sgr.push('m');
            let mut sequence = sgr.into_bytes();
            if attrs.semantic_type() == wezterm_term::SemanticType::Input {
                sequence.extend_from_slice(MARK_WRITTEN);
            }
            if let Some(link) = attrs.hyperlink() {
                let params: Vec<_> = link.params().iter().map(|(k, v)| format!("{k}={v}")).collect();
                let params = params.join(":");
                sequence.extend_from_slice(format!("\x1b]8;{params};{}\x1b\\", link.uri()).as_bytes());
            }
            sequence
        }

        /// Repair what the library leaves behind when it wraps rows for a new width. Blank
        /// rows keep their old length, so that the wrap of text written there later is not
        /// found. Wide characters keep the marks of wraps when rows are joined again,
        /// though a row only wraps if another wide character does not fit.
        /// LINKS is what `prepare_rewrap` returned.
        fn repair_rewrapped_rows(
            &self,
            terminal: &mut wezterm_term::Terminal,
            links: &[Option<Arc<Hyperlink>>],
        ) {
            let count = terminal.screen().scrollback_rows();
            let cols = usize::from(self.cols);
            let seqno = terminal.current_seqno();
            let screen = terminal.screen_mut();
            for row in 0..count {
                let line = screen.line_mut(row);
                if line.len() > cols && line.is_whitespace() {
                    line.resize(cols, seqno);
                }
                Self::clear_old_wraps(line, links);
                // The cells of other rows are not touched, as that makes them take more memory.
                if Self::last_character(line).is_some_and(|(start, end)| end > start + 1) {
                    Self::repair_wrap(line);
                }
                let is_short = Self::last_character(line).is_some_and(|(_, end)| end + 1 < cols);
                if is_short && line.last_cell_was_wrapped() {
                    Self::clear_wrap(line);
                }
            }
        }

        /// The columns where the last character of LINE starts and ends.
        fn last_character(line: &wezterm_term::Line) -> Option<(usize, usize)> {
            let cell = line.visible_cells().last()?;
            Some((cell.cell_index(), cell.cell_index() + cell.width()))
        }

        fn cursor_row(terminal: &wezterm_term::Terminal) -> usize {
            terminal.screen().phys_row(terminal.cursor_pos().y)
        }

        /// Blank the wide characters in the row of the cursor that MOVED would cut in half.
        fn blank_cut_characters(terminal: &mut wezterm_term::Terminal, moved: MovedCells, columns: usize) {
            let cursor = terminal.cursor_pos();
            let seqno = terminal.current_seqno();
            let edges = moved.edges(cursor.x.min(columns.saturating_sub(1)), columns);
            let row = Self::cursor_row(terminal);
            let cut: Vec<_> = terminal
                .screen_mut()
                .line_mut(row)
                .visible_cells()
                .filter(|cell| cell.width() == 2 && edges.contains(&Some(cell.cell_index() + 1)))
                .map(|cell| (cell.cell_index(), cell.attrs().clone()))
                .collect();
            for (column, attrs) in cut {
                for column in [column, column + 1] {
                    terminal.screen_mut().set_cell_grapheme(column, cursor.y, " ", 1, attrs.clone(), seqno);
                }
            }
        }

        /// Insert COUNT blank cells at the cursor. The library only does so in the rows of
        /// the scrolling region.
        fn insert_cells(terminal: &mut wezterm_term::Terminal, count: usize, columns: usize) {
            terminal.increment_seqno();
            let cursor = terminal.cursor_pos();
            let seqno = terminal.current_seqno();
            for _ in 0..count {
                terminal.screen_mut().insert_cell(cursor.x, cursor.y, columns, seqno);
            }
            // As for erased cells, only the color of the background counts.
            let background = terminal.pen().background();
            if background != ColorAttribute::Default {
                let mut attrs = CellAttributes::default();
                attrs.set_background(background);
                for column in cursor.x..cursor.x + count {
                    terminal.screen_mut().set_cell_grapheme(column, cursor.y, " ", 1, attrs.clone(), seqno);
                }
            }
        }

        /// The column, width, text and attributes of the character before the cursor.
        fn character_before_cursor(
            &self,
            terminal: &mut wezterm_term::Terminal,
        ) -> Option<(usize, usize, String, wezterm_term::CellAttributes)> {
            let cursor = terminal.cursor_pos();
            let row = Self::cursor_row(terminal);
            let cols = self.cols as usize;
            let ends_row = Self::last_character(terminal.screen_mut().line_mut(row))
                .is_some_and(|(start, end)| end >= cols && cursor.x >= start);
            let pending = ends_row && self.is_wrap_pending(terminal);
            let line = terminal.screen_mut().line_mut(row);
            let character = line
                .visible_cells()
                .find(|cell| {
                    let end = cell.cell_index() + cell.width();
                    if pending { end >= cols } else { end == cursor.x }
                })
                .map(|cell| (cell.cell_index(), cell.width(), cell.str().to_string(), cell.attrs().clone()));
            character
        }

        /// Write the character before the cursor COUNT times, for REP. The library copies
        /// cells instead, so that nothing wraps, moves in insert mode, or can be wide.
        fn repeat_character(&self, terminal: &mut wezterm_term::Terminal, count: usize) {
            let Some((_, width, text, _)) = self.character_before_cursor(terminal) else {
                return;
            };
            // More than this only fills the screen again.
            let mut left = count.min(usize::from(self.rows) * usize::from(self.cols));
            // Wide characters wrap once at most in each step, so that the row is still there.
            let step = match width {
                0 | 1 => left,
                _ => (usize::from(self.cols).saturating_sub(1) / width).max(1),
            };
            while left > 0 {
                let seqno = terminal.current_seqno();
                terminal.advance_bytes(text.repeat(step.min(left)));
                if width > 1 {
                    self.repair_wraps(terminal, seqno);
                }
                left -= step.min(left);
            }
        }

        /// Repair the wraps of rows on the screen that changed since SEQNO. Rows lose the
        /// mark of their wrap when they leave the screen.
        fn repair_wraps(&self, terminal: &mut wezterm_term::Terminal, seqno: usize) {
            let screen = terminal.screen_mut();
            for row in 0..self.rows {
                let phys = screen.scrollback_or_visible_row(row.into());
                let line = screen.line_mut(phys);
                // A look into the cells is slow, and shorter rows do not wrap.
                if line.len() >= usize::from(self.cols) && line.changed_since(seqno) {
                    Self::repair_wrap(line);
                }
            }
        }

        /// Add the start of BYTES that continues the character before the cursor to
        /// that, and return its length. wezterm knows such characters only within
        /// one piece of text, and drops marks that come alone.
        fn continue_character(&self, terminal: &mut wezterm_term::Terminal, bytes: &[u8]) -> usize {
            // Nothing before U+0300 continues a character, but the joiner can come before any.
            let valid = match std::str::from_utf8(bytes) {
                Ok(text) => text,
                Err(e) => std::str::from_utf8(&bytes[..e.valid_up_to()]).unwrap_or_default(),
            };
            let Some(first) = valid.chars().next().filter(|c| !c.is_control()) else {
                return 0;
            };
            let cursor = terminal.cursor_pos();
            let is_mark = !continuation(valid, false).is_empty();
            if !is_mark && first.is_ascii() {
                return 0;
            }
            let Some((column, width, text, attrs)) = self.character_before_cursor(terminal) else {
                return if is_mark { continuation(valid, false).len() } else { 0 };
            };
            let added = continuation(valid, text.ends_with('\u{200d}'));
            // A character with countless marks must not grow without a limit.
            if !added.is_empty() && text.len() + added.len() <= MAX_CHARACTER_BYTES {
                use unicode_normalization::UnicodeNormalization;
                let joined: String = text.chars().chain(added.chars()).nfc().collect();
                terminal.increment_seqno();
                let seqno = terminal.current_seqno();
                let y = cursor.y;
                terminal.screen_mut().set_cell_grapheme(column, y, &joined, width, attrs, seqno);
            }
            added.len()
        }

        /// Whether the next character wraps. wezterm does not tell; but erasing the
        /// rest of the row spares the cell of the cursor then.
        fn is_wrap_pending(&self, terminal: &mut wezterm_term::Terminal) -> bool {
            let row = Self::cursor_row(terminal);
            let cursor = terminal.cursor_pos();
            let line = terminal.screen_mut().line_mut(row).clone();
            let cols = usize::from(self.cols);
            // Rows that were not drawn yet do not have the blanks at their end.
            let at_end = cursor.x + 1 >= cols
                || Self::last_character(&line)
                    .is_some_and(|(start, end)| end >= cols && cursor.x >= start);
            if !at_end {
                return false;
            }
            let seqno = terminal.current_seqno();
            let attrs = CellAttributes::default();
            let screen = terminal.screen_mut();
            screen.set_cell_grapheme(cursor.x, cursor.y, "x", 1, attrs, seqno);
            terminal.advance_bytes("\x1b[K");
            let screen = terminal.screen_mut();
            let is_spared = screen
                .get_cell(cursor.x, cursor.y)
                .is_some_and(|cell| cell.str() == "x");
            *screen.line_mut(row) = line;
            is_spared
        }

        fn text_cursor(&self, terminal: &mut wezterm_term::Terminal) -> Option<TextCursor> {
            let col = if self.is_wrap_pending(terminal) {
                self.cols as usize
            } else {
                terminal.cursor_pos().x
            };
            let row = Self::cursor_row(terminal);
            let count = terminal.screen().scrollback_rows();
            let screen = terminal.screen_mut();
            TextCursor::locate(|row| Self::text_row(screen.line_mut(row)), count, row, col)
        }

        /// wezterm drops a pending wrap when it is resized, and can leave the
        /// cursor outside of the screen.
        fn place_text_cursor(&self, terminal: &mut wezterm_term::Terminal, cursor: &TextCursor) {
            let count = terminal.screen().scrollback_rows();
            let cols = self.cols as usize;
            let screen = terminal.screen_mut();
            let place = cursor.place(|row| Self::text_row(screen.line_mut(row)), count, cols);
            let Some((row, col)) = place else {
                return;
            };
            let Some(y) = (row + self.rows as usize).checked_sub(count) else {
                return;
            };
            if row >= count {
                return;
            }
            terminal.advance_bytes(format!("\x1b[{};{}H", y + 1, col.min(cols - 1) + 1));
            if col == cols {
                self.make_wrap_pending(terminal);
            }
        }

        /// Make the next character wrap after the full row of the cursor.
        fn make_wrap_pending(&self, terminal: &mut wezterm_term::Terminal) {
            // Only writing the last column does that. The width must be that of the
            // text, because the wrap is noted in its cell.
            let row = Self::cursor_row(terminal);
            let line = terminal.screen_mut().line_mut(row).clone();
            let is_wide = Self::last_character(&line).is_some_and(|(start, end)| end > start + 1);
            terminal.advance_bytes(if is_wide {
                format!("\x1b[{}G한", self.cols - 1)
            } else {
                format!("\x1b[{}Gx", self.cols)
            });
            *terminal.screen_mut().line_mut(row) = line;
        }

        fn capture_scrollback_locked(
            &mut self,
            terminal: &mut wezterm_term::Terminal,
            from_resize: bool,
        ) {
            let is_alt = terminal.is_alt_screen_active();
            if is_alt != self.prev_alt_screen {
                self.prev_alt_screen = is_alt;
                self.damage = DamageRegion {
                    start_row: 0,
                    end_row: self.rows,
                    is_full_redraw: true,
                };
                self.is_invalidated = true;
                if let Some(ref tx) = self.event_tx {
                    let _ = tx.send(TermEvent::AltScreenChanged(is_alt));
                }
            }
            if is_alt {
                if from_resize {
                    self.resized_in_alt_screen = true;
                }
                return;
            }
            // Consume any alt-screen resize marker unconditionally on the first
            // primary-screen capture so it cannot linger and misclassify a later
            // RIS (`\x1bc`) clear as a resize pop.
            let had_alt_resize = std::mem::take(&mut self.resized_in_alt_screen);
            // A new width reflows the history: replace the lines sent before.
            if std::mem::replace(&mut self.captured_cols, self.cols) != self.cols {
                let sent = std::mem::take(&mut self.prev_scrollback_len);
                if let Some(ref tx) = self.event_tx {
                    let _ = tx.send(TermEvent::ScrollbackPop(sent));
                }
            }

            let current_scrollback = terminal.screen().scrollback_rows();
            let visible_rows = terminal.get_size().rows;
            let actual_scrollback = current_scrollback.saturating_sub(visible_rows);

            if actual_scrollback > self.prev_scrollback_len {
                if self.config.0.read().scrollback_size == 0 {
                    self.damage = DamageRegion {
                        start_row: 0,
                        end_row: self.rows,
                        is_full_redraw: true,
                    };
                    self.is_invalidated = true;
                    terminal.erase_scrollback();
                    self.prev_scrollback_len = 0;
                    return;
                }

                if let Some(ref tx) = self.event_tx {
                    let delta = actual_scrollback - self.prev_scrollback_len;
                    let cols = self.cols as usize;
                    let mut lines_to_send = Vec::with_capacity(delta);

                    {
                        let screen = terminal.screen_mut();
                        for i in (0..delta).rev() {
                            let row_index = -(i as i32 + 1);
                            let phys_row = screen.scrollback_or_visible_row(row_index);
                            let line = screen.line_mut(phys_row);
                            let wrapped = line.last_cell_was_wrapped();
                            let cells = Self::convert_wez_line_cells(line, cols);
                            lines_to_send.push(ScrollbackLine { cells, wrapped });
                        }
                    }

                    if lines_to_send.len() == 1 {
                        let _ = tx.send(TermEvent::ScrollbackPush(
                            lines_to_send.into_iter().next().unwrap(),
                        ));
                    } else if !lines_to_send.is_empty() {
                        let _ = tx.send(TermEvent::ScrollbackPushBatch(lines_to_send));
                    }
                }

                self.damage = DamageRegion {
                    start_row: 0,
                    end_row: self.rows,
                    is_full_redraw: true,
                };
                self.is_invalidated = true;

                self.prev_scrollback_len = actual_scrollback;

                if actual_scrollback >= HISTORY_FLUSH_THRESHOLD {
                    terminal.erase_scrollback();
                    self.prev_scrollback_len = 0;
                }
            } else if actual_scrollback < self.prev_scrollback_len {
                let delta = self.prev_scrollback_len - actual_scrollback;
                self.prev_scrollback_len = actual_scrollback;
                self.damage = DamageRegion {
                    start_row: 0,
                    end_row: self.rows,
                    is_full_redraw: true,
                };
                self.is_invalidated = true;
                let effective_from_resize = from_resize || had_alt_resize;
                if effective_from_resize {
                    // Expanding the window pulls lines back from history; emit Pop
                    // instead of Clear so shared RingScrollback history is preserved.
                    if let Some(ref tx) = self.event_tx {
                        let _ = tx.send(TermEvent::ScrollbackPop(delta));
                    }
                } else if actual_scrollback == 0 && delta > 0 {
                    if let Some(ref tx) = self.event_tx {
                        let _ = tx.send(TermEvent::ScrollbackClear);
                    }
                }
            }
        }

        fn map_mods(mods: Modifiers) -> KeyModifiers {
            let mut out = KeyModifiers::NONE;
            if mods.contains(Modifiers::SHIFT) {
                out |= KeyModifiers::SHIFT;
            }
            if mods.contains(Modifiers::ALT) {
                out |= KeyModifiers::ALT;
            }
            if mods.contains(Modifiers::CTRL) {
                out |= KeyModifiers::CTRL;
            }
            out
        }

        fn map_key(key: TermKey) -> Option<KeyCode> {
            Some(match key {
                TermKey::Enter => KeyCode::Char('\r'),
                TermKey::Tab => KeyCode::Tab,
                TermKey::Backspace => KeyCode::Backspace,
                TermKey::Escape => KeyCode::Escape,
                TermKey::Up => KeyCode::UpArrow,
                TermKey::Down => KeyCode::DownArrow,
                TermKey::Left => KeyCode::LeftArrow,
                TermKey::Right => KeyCode::RightArrow,
                TermKey::Insert => KeyCode::Insert,
                TermKey::Delete => KeyCode::Delete,
                TermKey::Home => KeyCode::Home,
                TermKey::End => KeyCode::End,
                TermKey::PageUp => KeyCode::PageUp,
                TermKey::PageDown => KeyCode::PageDown,
                TermKey::Function(n) => KeyCode::Function(n),
                TermKey::Keypad(0) => KeyCode::Numpad0,
                TermKey::Keypad(1) => KeyCode::Numpad1,
                TermKey::Keypad(2) => KeyCode::Numpad2,
                TermKey::Keypad(3) => KeyCode::Numpad3,
                TermKey::Keypad(4) => KeyCode::Numpad4,
                TermKey::Keypad(5) => KeyCode::Numpad5,
                TermKey::Keypad(6) => KeyCode::Numpad6,
                TermKey::Keypad(7) => KeyCode::Numpad7,
                TermKey::Keypad(8) => KeyCode::Numpad8,
                TermKey::Keypad(9) => KeyCode::Numpad9,
                TermKey::Keypad(_) => return None,
                TermKey::KeypadMult => KeyCode::Multiply,
                TermKey::KeypadPlus => KeyCode::Add,
                TermKey::KeypadComma => KeyCode::Separator,
                TermKey::KeypadMinus => KeyCode::Subtract,
                TermKey::KeypadPeriod => KeyCode::Decimal,
                TermKey::KeypadDivide => KeyCode::Divide,
                TermKey::KeypadEnter => KeyCode::Char('\r'),
                TermKey::KeypadEqual => KeyCode::Char('='),
            })
        }
    }

    impl VtBackend for WeztermBackend {
        fn new(rows: u16, cols: u16) -> Result<Self> {
            let safe_rows = rows.max(1);
            let safe_cols = cols.max(1);
            let size = wezterm_term::TerminalSize {
                rows: safe_rows as usize,
                cols: safe_cols as usize,
                pixel_width: (safe_cols as usize) * 8,
                pixel_height: (safe_rows as usize) * 16,
                dpi: 96,
            };

            let config = Arc::new(SharedConfig(RwLock::new(WeztermConfig {
                scrollback_size: 10000,
                custom_fg: None,
                custom_bg: None,
            })));

            let output = Arc::new((
                Mutex::new(SharedWriterState {
                    buf: std::collections::VecDeque::with_capacity(256),
                    flush_gen: 0,
                    synced: 0,
                }),
                Condvar::new(),
            ));
            let writer = Box::new(SharedWriter(output.clone()));

            let terminal =
                wezterm_term::Terminal::new(size, config.clone(), "vtermrs", "1.0", writer);
            let initial_title = terminal.get_title().to_string();
            let initial_seqno = terminal.current_seqno();

            Ok(Self {
                terminal: Arc::new(Mutex::new(terminal)),
                config,
                rows: safe_rows,
                cols: safe_cols,
                output,
                pending_async_write: false,
                syncs: 0,
                cut_off: Vec::new(),
                query_scanner: WeztermQueryScanner::default(),
                damage: DamageRegion {
                    start_row: 0,
                    end_row: safe_rows,
                    is_full_redraw: true,
                },
                last_render_seqno: initial_seqno,
                is_invalidated: true,
                event_tx: None,
                prev_scrollback_len: 0,
                captured_cols: safe_cols,
                prev_alt_screen: false,
                pending_clear_scrollback_on_primary: false,
                hidden_cursor: None,
                is_narrowed: false,
                side_margins: false,
                resized_in_alt_screen: false,
                has_unrepaired_rows: false,
                initial_title,
            })
        }

        fn process_input(&mut self, data: &[u8]) -> Result<()> {
            // A character that is cut off waits for its rest.
            let mut whole = std::mem::take(&mut self.cut_off);
            let data = if whole.is_empty() {
                data
            } else {
                whole.extend_from_slice(data);
                &whole
            };
            let (data, rest) = data.split_at(data.len() - cut_off(data));
            self.cut_off = rest.to_vec();
            let data = &*without_c1(data);
            let term_arc = self.terminal.clone();
            let mut terminal = term_arc.lock();

            // Bound each chunk both by explicit newlines AND by soft-wrapped line capacity
            // (`cols * MAX_NEWLINES_PER_CHUNK`) so narrow terminals receiving long LF-free
            // bursts never saturate WezTerm's internal 4096-line staging buffer.
            let max_chunk_bytes = INPUT_CHUNK_BYTES
                .min((self.cols as usize).saturating_mul(MAX_NEWLINES_PER_CHUNK).max(256));
            if self.pending_clear_scrollback_on_primary && !terminal.is_alt_screen_active() {
                terminal.erase_scrollback();
                self.pending_clear_scrollback_on_primary = false;
                self.prev_scrollback_len = 0;
            }

            let cursor_before = terminal.cursor_pos();
            // Wide characters start with one of these in UTF-8.
            let has_wide = data.iter().any(|&byte| byte >= 0xE1);
            // The next sequence that moves cells. It is a piece of its own.
            let mut next_moved = moved_cells_sequence(data);
            // Pieces end where reverse video can start, so that the mark follows at once.
            let mut next_reverse = if self.query_scanner.is_ground() {
                reverse_sequence_end(data)
            } else {
                // The rest of a sequence that was cut.
                let rest = data.iter().take_while(|b| matches!(b, b'[' | b'0'..=b';')).count();
                (data.get(rest) == Some(&b'm'))
                    .then_some(rest + 1)
                    .or_else(|| reverse_sequence_end(data))
            };
            // In a narrowed screen, the cursor may need to move after these.
            let mut next_restore = self.is_narrowed.then(|| restore_sequence_end(data)).flatten();
            // The next REP, also a piece of its own.
            let mut next_repeat = repeat_sequence(data);
            // Pieces can end within a sequence, so that margins are looked for in DATA.
            let mut margins_from = 0;
            let mut offset = 0;
            while offset < data.len() {
                // Only marks and what comes after a joiner start with these.
                if data[offset] >= 0xCC && self.query_scanner.is_ground() {
                    offset += self.continue_character(&mut terminal, &data[offset..]);
                    if offset == data.len() {
                        break;
                    }
                }
                if next_moved.is_some_and(|(start, ..)| start < offset) {
                    next_moved = moved_cells_sequence(&data[offset..])
                        .map(|(start, len, moved)| (offset + start, len, moved));
                }
                if next_reverse.is_some_and(|end| end <= offset) {
                    next_reverse = reverse_sequence_end(&data[offset..]).map(|end| offset + end);
                }
                if next_repeat.is_some_and(|(start, ..)| start < offset) {
                    next_repeat = repeat_sequence(&data[offset..])
                        .map(|(start, end, count)| (offset + start, offset + end, count));
                }
                if next_restore.is_some_and(|end| end <= offset) {
                    next_restore = restore_sequence_end(&data[offset..]).map(|end| offset + end);
                }
                let mut max_end = (offset + max_chunk_bytes).min(data.len());
                let mut inserted = None;
                match next_moved {
                    Some((start, len, moved)) if start == offset => {
                        max_end = offset + len;
                        self.side_margins =
                            side_margins_after(&data[margins_from..offset], self.side_margins);
                        margins_from = offset;
                        // The library only sees to some of the wide characters that it cuts.
                        if self.query_scanner.is_ground() && !self.side_margins {
                            let columns = usize::from(self.cols);
                            Self::blank_cut_characters(&mut terminal, moved, columns);
                            inserted = moved.inserted(terminal.cursor_pos().x, columns);
                        }
                    }
                    Some((start, ..)) => max_end = max_end.min(start),
                    None => {}
                }
                let repeat = next_repeat.filter(|&(start, ..)| start == offset);
                if let Some((start, end, _)) = next_repeat {
                    max_end = if start == offset { end } else { max_end.min(start) };
                }
                for end in [next_reverse, next_restore].into_iter().flatten() {
                    max_end = max_end.min(end);
                }
                // A sequence that is a piece of its own must stay whole.
                let is_sequence =
                    repeat.is_some() || next_moved.is_some_and(|(start, ..)| start == offset);
                let max_end = if has_wide && !is_sequence {
                    offset + piece_with_visible_rows(&data[offset..max_end], self.rows, self.cols)
                } else {
                    max_end
                };
                let mut end = max_end;
                if self.pending_clear_scrollback_on_primary && terminal.is_alt_screen_active() {
                    // The alternate screen can end here.
                    end = memchr::memchr2(b'l', b'c', &data[offset..end])
                        .map_or(end, |i| offset + i + 1);
                }
                end = memchr::memchr_iter(b'\n', &data[offset..end])
                    .nth(MAX_NEWLINES_PER_CHUNK - 1)
                    .map_or(end, |i| offset + i + 1);
                let mut letter = None;
                match letter_without_width(&data[offset..end]) {
                    Some(0) if self.query_scanner.is_ground() => {
                        end = offset + 3;
                        letter = std::str::from_utf8(&data[offset..end]).ok();
                    }
                    Some(0) | None => {}
                    Some(len) => end = offset + len,
                }
                if self.query_scanner.feed(&data[offset..end]) {
                    self.pending_async_write = true;
                }
                let seqno = terminal.current_seqno();
                if let Some(letter) = letter {
                    // Another letter makes the cell for it.
                    terminal.advance_bytes(b"x");
                    if let Some((column, width, _, attrs)) = self.character_before_cursor(&mut terminal) {
                        let y = terminal.cursor_pos().y;
                        let seqno = terminal.current_seqno();
                        terminal.screen_mut().set_cell_grapheme(column, y, letter, width, attrs, seqno);
                    }
                } else if let Some(count) = inserted {
                    Self::insert_cells(&mut terminal, count, usize::from(self.cols));
                } else if let Some((.., count)) = repeat {
                    self.repeat_character(&mut terminal, count);
                } else {
                    terminal.advance_bytes(&data[offset..end]);
                }
                if next_reverse == Some(end) && self.query_scanner.is_ground() && terminal.pen().reverse() {
                    terminal.advance_bytes(MARK_WRITTEN);
                }
                if has_wide {
                    self.repair_wraps(&mut terminal, seqno);
                }
                if terminal.cursor_pos().x >= self.cols as usize {
                    // wezterm restores a cursor to where it was in a wider screen.
                    terminal.advance_bytes(format!("\x1b[{}G", self.cols));
                }
                if self.has_unrepaired_rows && !terminal.is_alt_screen_active() {
                    self.repair_rewrapped_rows(&mut terminal, &[]);
                    self.has_unrepaired_rows = false;
                }
                if self.pending_clear_scrollback_on_primary && !terminal.is_alt_screen_active() {
                    terminal.erase_scrollback();
                    self.pending_clear_scrollback_on_primary = false;
                    self.prev_scrollback_len = 0;
                }
                self.capture_scrollback_locked(&mut terminal, false);
                offset = end;
            }
            self.side_margins = side_margins_after(&data[margins_from..], self.side_margins);
            let cursor_after = terminal.cursor_pos();
            if cursor_before.x != cursor_after.x
                || cursor_before.y != cursor_after.y
                || cursor_before.visibility != cursor_after.visibility
            {
                self.is_invalidated = true;
            }

            // Detect partial dirty rows via wezterm SequenceNo (O(rows) integer compares)
            let prev_seqno = self.last_render_seqno;
            let new_seqno = terminal.current_seqno();
            if new_seqno != prev_seqno {
                let mut min_row = u16::MAX;
                let mut max_row = 0u16;
                let mut any = false;
                {
                    let screen = terminal.screen_mut();
                    for r in 0..self.rows {
                        let phys = screen.scrollback_or_visible_row(r as i32);
                        let line = screen.line_mut(phys);
                        if line.changed_since(prev_seqno) {
                            Self::repair_wrap(line);
                            min_row = min_row.min(r);
                            max_row = max_row.max(r + 1);
                            any = true;
                        }
                    }
                }
                if any {
                    if !self.is_invalidated
                        || (self.damage.start_row == 0 && self.damage.end_row == 0)
                    {
                        self.damage.start_row = min_row;
                        self.damage.end_row = max_row.min(self.rows);
                    } else if !self.damage.is_full_redraw {
                        self.damage.start_row = self.damage.start_row.min(min_row);
                        self.damage.end_row = self.damage.end_row.max(max_row).min(self.rows);
                    }
                    if self.damage.start_row == 0 && self.damage.end_row >= self.rows {
                        self.damage.is_full_redraw = true;
                    }
                    self.is_invalidated = true;
                }
                self.last_render_seqno = new_seqno;
            }
            Ok(())
        }

        fn get_screen_cell(&self, row: u16, col: u16) -> Cell {
            if row >= self.rows || col >= self.cols {
                return Cell::new(' ');
            }
            let terminal_arc = self.terminal.clone();
            let mut terminal = terminal_arc.lock();
            let screen = terminal.screen_mut();
            let phys_row = screen.scrollback_or_visible_row(row as i32);
            let line = screen.line_mut(phys_row);
            let wez_cells = line.cells_mut();
            let col_idx = col as usize;
            if col_idx >= wez_cells.len() {
                return Cell::unwritten();
            }
            // Check if previous column is a wide char whose continuation lands on `col_idx`
            if col_idx > 0 && wez_cells[col_idx - 1].width() > 1 {
                let prev = &wez_cells[col_idx - 1];
                let attrs = prev.attrs();
                return Cell {
                    chars: ['\0'; 6],
                    char_count: 0,
                    width: 0,
                    fg: Self::convert_color(attrs.foreground()),
                    bg: Self::convert_color(attrs.background()),
                    attrs: Self::convert_attrs(attrs),
                    underline_style: Self::convert_underline_style(attrs.underline()),
                    underline_color: match attrs.underline_color() {
                        ColorAttribute::Default => None,
                        other => Some(Self::convert_color(other)),
                    },
                };
            }
            let wez_cell = &wez_cells[col_idx];
            let width = wez_cell.width();
            if width == 0 {
                return Cell {
                    chars: ['\0'; 6],
                    char_count: 0,
                    width: 0,
                    fg: Color::Default,
                    bg: Color::Default,
                    attrs: CellAttrs::empty(),
                    underline_style: UnderlineStyle::None,
                    underline_color: None,
                };
            }
            let mut chars = ['\0'; 6];
            let mut char_count = 0u8;
            for ch in wez_cell.str().chars().take(6) {
                chars[char_count as usize] = ch;
                char_count += 1;
            }
            let attrs = wez_cell.attrs();
            Cell {
                chars,
                char_count,
                width: width as u8,
                fg: Self::convert_color(attrs.foreground()),
                bg: Self::convert_color(attrs.background()),
                attrs: Self::convert_attrs(attrs),
                underline_style: Self::convert_underline_style(attrs.underline()),
                underline_color: match attrs.underline_color() {
                    ColorAttribute::Default => None,
                    other => Some(Self::convert_color(other)),
                },
            }
        }

        fn screen_switching(&mut self) {
            let terminal_arc = self.terminal.clone();
            let mut terminal = terminal_arc.lock();
            if !terminal.is_alt_screen_active() {
                self.hidden_cursor = self.text_cursor(&mut terminal).map(|cursor| (cursor, false));
            }
        }

        fn screen_switched(&mut self) {
            let terminal_arc = self.terminal.clone();
            let mut terminal = terminal_arc.lock();
            if terminal.is_alt_screen_active() {
                return;
            }
            if let Some((cursor, true)) = self.hidden_cursor.take() {
                self.place_text_cursor(&mut terminal, &cursor);
            }
        }

        fn row_links(&self, row: u16) -> Vec<u16> {
            let mut links = vec![0; self.cols as usize];
            if row < self.rows {
                let mut terminal = self.terminal.lock();
                let screen = terminal.screen_mut();
                let phys_row = screen.scrollback_or_visible_row(row as i32);
                for cell in screen.line_mut(phys_row).visible_cells() {
                    if let Some(link) = links.get_mut(cell.cell_index()) {
                        *link = cell.attrs().hyperlink().map_or(0, |link| crate::backend::link_number(link.uri()));
                    }
                }
            }
            links
        }

        fn held_links(&self) -> Vec<u16> {
            // Rows that a smaller screen lacks come back when it grows.
            let mut links = Vec::new();
            self.terminal.lock().screen().for_each_phys_line(|_, line| {
                links.extend(line.visible_cells().filter_map(|cell| {
                    Some(crate::backend::link_number(cell.attrs().hyperlink()?.uri()))
                }));
            });
            links
        }

        fn is_row_wrapped(&self, row: u16) -> bool {
            if row + 1 >= self.rows {
                return false;
            }
            let terminal_arc = self.terminal.clone();
            let mut terminal = terminal_arc.lock();
            let screen = terminal.screen_mut();
            let phys_row = screen.scrollback_or_visible_row(row as i32);
            screen.line_mut(phys_row).last_cell_was_wrapped()
        }

        fn get_screen_line(&self, row: u16) -> Vec<Cell> {
            if row >= self.rows {
                return vec![Cell::new(' '); self.cols as usize];
            }
            let batch = self.get_screen_rows_batch(row, row + 1);
            if batch.is_empty() {
                vec![Cell::new(' '); self.cols as usize]
            } else {
                batch[0].clone()
            }
        }

        fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
            let safe_rows = rows.max(1);
            let safe_cols = cols.max(1);
            let terminal_arc = self.terminal.clone();
            let mut terminal = terminal_arc.lock();
            let size = wezterm_term::TerminalSize {
                rows: safe_rows as usize,
                cols: safe_cols as usize,
                pixel_width: (safe_cols as usize) * 8,
                pixel_height: (safe_rows as usize) * 16,
                dpi: 96,
            };
            let is_alt = terminal.is_alt_screen_active();
            let is_other_width = safe_cols != self.cols;
            let mut links = Vec::new();
            if is_other_width {
                self.on_main_screen(&mut terminal, |terminal| {
                    links = Self::prepare_rewrap(terminal);
                });
            }
            // With another width, the wrap belongs to the text.
            let is_wrap_pending =
                !is_alt && safe_cols == self.cols && self.is_wrap_pending(&mut terminal);
            let text_cursor = (!is_alt && safe_cols != self.cols)
                .then(|| self.text_cursor(&mut terminal))
                .flatten();
            self.is_narrowed |= safe_cols < self.cols;
            terminal.resize(size);
            self.rows = safe_rows;
            self.cols = safe_cols;
            if is_other_width {
                self.has_unrepaired_rows = !self.on_main_screen(&mut terminal, |terminal| {
                    self.repair_rewrapped_rows(terminal, &links)
                });
                if is_alt {
                    // The history has other rows now, also if this width comes back.
                    self.captured_cols = 0;
                }
            }
            if let Some(text_cursor) = text_cursor {
                self.place_text_cursor(&mut terminal, &text_cursor);
            } else if is_wrap_pending {
                self.make_wrap_pending(&mut terminal);
            }
            if let (true, Some((_, is_resized))) = (is_alt, &mut self.hidden_cursor) {
                *is_resized = true;
            }
            if !terminal.is_alt_screen_active() {
                // Capture lines pushed into scrollback by shrinking or popped by expanding (H8).
                self.capture_scrollback_locked(&mut terminal, true);
            } else {
                self.resized_in_alt_screen = true;
            }
            self.last_render_seqno = terminal.current_seqno();
            self.damage = DamageRegion {
                start_row: 0,
                end_row: safe_rows,
                is_full_redraw: true,
            };
            self.is_invalidated = true;
            Ok(())
        }

        fn get_cursor(&self) -> CursorPos {
            let terminal = self.terminal.lock();
            let pos = terminal.cursor_pos();
            CursorPos {
                row: (pos.y.max(0) as u16).min(self.rows.saturating_sub(1)),
                col: (pos.x as u16).min(self.cols.saturating_sub(1)),
            }
        }

        fn is_screen_eol(&self, row: u16, col: u16) -> bool {
            if row >= self.rows || col >= self.cols {
                return true;
            }
            let terminal_arc = self.terminal.clone();
            let mut terminal = terminal_arc.lock();
            let screen = terminal.screen_mut();
            let phys_row = screen.scrollback_or_visible_row(row as i32);
            let line = screen.line_mut(phys_row);
            let cells = line.cells_mut();
            for cell in cells.iter().skip(col as usize).take((self.cols - col) as usize) {
                let s = cell.str();
                if !s.is_empty() && s != " " {
                    return false;
                }
                let attrs = cell.attrs();
                if attrs.background() != ColorAttribute::Default
                    || Self::is_reverse(attrs)
                    || attrs.strikethrough()
                    || attrs.overline()
                    || attrs.underline() != Underline::None
                {
                    return false;
                }
            }
            true
        }

        fn is_alt_screen(&self) -> bool {
            self.terminal.lock().is_alt_screen_active()
        }

        fn get_title(&self) -> Option<String> {
            let terminal = self.terminal.lock();
            let t = terminal.get_title();
            if t.is_empty() || t == self.initial_title {
                None
            } else {
                Some(t.to_string())
            }
        }

        fn get_directory(&self) -> Option<String> {
            let terminal = self.terminal.lock();
            terminal.get_current_dir().map(|url| url.path().to_string())
        }

        fn get_damage(&self) -> DamageRegion {
            if self.is_invalidated {
                self.damage.clone()
            } else {
                DamageRegion::default()
            }
        }

        fn clear_damage(&mut self) {
            self.damage = DamageRegion::default();
            self.is_invalidated = false;
        }

        fn keyboard_unichar(&mut self, c: char, modifiers: Modifiers) {
            let bytes = encode_unichar(c, modifiers);
            crate::backend::push_bounded_output_deque(&mut self.output.0.lock().buf, &bytes);
        }

        fn keyboard_key(&mut self, key: TermKey, modifiers: Modifiers) {
            if let Some(kc) = Self::map_key(key) {
                let (prev_gen, prev_len) = {
                    let s = self.output.0.lock();
                    (s.flush_gen, s.buf.len())
                };
                {
                    let terminal_arc = self.terminal.clone();
                    let mut terminal = terminal_arc.lock();
                    let _ = terminal.key_down(kc, Self::map_mods(modifiers));
                }
                // Wait for wezterm's ThreadedWriter to flush the encoded key,
                // even when prior unread bytes (e.g. a query reply) are already queued.
                let mut state = self.output.0.lock();
                let deadline = std::time::Instant::now() + Duration::from_millis(50);
                while state.flush_gen == prev_gen && state.buf.len() <= prev_len {
                    if self.output.1.wait_until(&mut state, deadline).timed_out() {
                        break;
                    }
                }
                if state.buf.len() <= prev_len {
                    self.pending_async_write = true;
                }
            }
        }

        fn keyboard_start_paste(&mut self) {
            if self.terminal.lock().bracketed_paste_enabled() {
                crate::backend::push_bounded_output_deque(&mut self.output.0.lock().buf, b"\x1b[200~");
            }
        }

        fn keyboard_end_paste(&mut self) {
            if self.terminal.lock().bracketed_paste_enabled() {
                crate::backend::push_bounded_output_deque(&mut self.output.0.lock().buf, b"\x1b[201~");
            }
        }

        fn keyboard_string(&mut self, s: &str) {
            crate::backend::push_bounded_output_deque(&mut self.output.0.lock().buf, s.as_bytes());
        }

        fn output_read(&mut self, buf: &mut [u8]) -> usize {
            let pending = std::mem::take(&mut self.pending_async_write)
                && self.terminal.lock().send_paste(SYNC_MARK).is_ok();
            let mut state = self.output.0.lock();
            if pending {
                self.syncs += 1;
                let deadline = std::time::Instant::now() + SYNC_TIMEOUT;
                while state.synced < self.syncs {
                    if self.output.1.wait_until(&mut state, deadline).timed_out() {
                        break;
                    }
                }
            }
            let len = state.buf.len().min(buf.len());
            if len > 0 {
                let (front, back) = state.buf.as_slices();
                let first = len.min(front.len());
                buf[..first].copy_from_slice(&front[..first]);
                if first < len {
                    buf[first..len].copy_from_slice(&back[..(len - first)]);
                }
                state.buf.drain(..len);
                crate::backend::maybe_shrink_output_deque(&mut state.buf);
            }
            len
        }

        fn get_rows(&self) -> u16 {
            self.rows
        }

        fn get_cols(&self) -> u16 {
            self.cols
        }

        fn clear_scrollback(&mut self) {
            let terminal_arc = self.terminal.clone();
            let mut terminal = terminal_arc.lock();
            if terminal.is_alt_screen_active() {
                // WezTerm's erase_scrollback() targets the active (alt) screen, leaving
                // primary history intact. Defer clearing until alt-screen exits.
                self.pending_clear_scrollback_on_primary = true;
                self.hidden_cursor = None;
            } else {
                terminal.erase_scrollback();
                self.pending_clear_scrollback_on_primary = false;
            }
            self.prev_scrollback_len = 0;
            self.resized_in_alt_screen = false;
        }

        fn set_max_scrollback(&mut self, max: usize) {
            // Keep WezTerm's internal staging buffer large enough (> HISTORY_FLUSH_THRESHOLD)
            // whenever scrollback is enabled so it never saturates before capture_scrollback_locked
            // flushes lines into RingScrollback (which enforces the user's exact max_scrollback).
            let internal_cap = if max == 0 {
                0
            } else {
                INTERNAL_SCROLLBACK_BUFFER
            };
            self.config.0.write().scrollback_size = internal_cap;
            if internal_cap == 0 {
                let terminal_arc = self.terminal.clone();
                let mut terminal = terminal_arc.lock();
                if terminal.is_alt_screen_active() {
                    self.pending_clear_scrollback_on_primary = true;
                } else {
                    terminal.erase_scrollback();
                    self.pending_clear_scrollback_on_primary = false;
                }
                self.prev_scrollback_len = 0;
            }
        }

        fn get_screen_rows_batch(&self, start_row: u16, end_row: u16) -> Vec<Vec<Cell>> {
            let clamped_start = start_row.min(self.rows);
            let clamped_end = end_row.min(self.rows);
            if clamped_start >= clamped_end {
                return Vec::new();
            }

            let cols = self.cols as usize;
            let terminal_arc = self.terminal.clone();
            let mut terminal = terminal_arc.lock();
            let screen = terminal.screen_mut();

            (clamped_start..clamped_end)
                .map(|row| {
                    let phys_row = screen.scrollback_or_visible_row(row as i32);
                    let line = screen.line_mut(phys_row);
                    Self::convert_wez_line_cells(line, cols)
                })
                .collect()
        }
    }
}

#[cfg(feature = "backend-wezterm")]
pub use imp::WeztermBackend;

#[cfg(not(feature = "backend-wezterm"))]
pub struct WeztermBackend {
    rows: u16,
    cols: u16,
}

#[cfg(not(feature = "backend-wezterm"))]
impl WeztermBackend {
    pub fn set_event_sender(&mut self, _tx: EventSender) {}
    pub fn is_invalidated(&self) -> bool {
        false
    }
    pub fn clear_invalidated(&mut self) {}
    pub fn set_default_colors(&mut self, _fg: (u8, u8, u8), _bg: (u8, u8, u8)) {}
}

#[cfg(not(feature = "backend-wezterm"))]
impl VtBackend for WeztermBackend {
    fn new(rows: u16, cols: u16) -> Result<Self> {
        Ok(Self { rows, cols })
    }
    fn process_input(&mut self, _data: &[u8]) -> Result<()> {
        Ok(())
    }
    fn get_screen_cell(&self, _row: u16, _col: u16) -> Cell {
        Cell::new(' ')
    }
    fn get_screen_line(&self, _row: u16) -> Vec<Cell> {
        vec![Cell::new(' '); self.cols as usize]
    }
    fn get_screen_rows_batch(&self, start_row: u16, end_row: u16) -> Vec<Vec<Cell>> {
        let count = end_row.saturating_sub(start_row) as usize;
        vec![vec![Cell::new(' '); self.cols as usize]; count]
    }
    fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
        self.rows = rows;
        self.cols = cols;
        Ok(())
    }
    fn get_cursor(&self) -> CursorPos {
        CursorPos { row: 0, col: 0 }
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

#[cfg(all(test, feature = "backend-wezterm"))]
mod tests {
    use super::*;
    use crate::event::{EventChannel, TermEvent};

    #[test]
    fn restore_sequence_end_finds_the_first_one() {
        use super::imp::restore_sequence_end;
        assert_eq!(restore_sequence_end(b"ab\x1b[1mc\x1b8\x1bc"), Some(9));
        assert_eq!(restore_sequence_end(b"\x1b7\x1b[ux"), Some(5));
        assert_eq!(restore_sequence_end(b"a\x1bcb"), Some(3));
        assert_eq!(restore_sequence_end(b"8cu\x1b[1u\x1b[8m\x1b"), None);
    }

    #[test]
    fn test_wezterm_b01_sgr_output_does_not_stall_output_read() {
        let mut backend = WeztermBackend::new(24, 80).expect("wezterm backend");
        backend
            .process_input(b"\x1b[32mcolored text\x1b[0m\x1b[1;1H\x1b[5 q\x1b]2;title\x07")
            .expect("process_input");
        let start = std::time::Instant::now();
        let mut buf = [0u8; 64];
        let n = backend.output_read(&mut buf);
        let elapsed = start.elapsed();
        assert_eq!(n, 0);
        assert!(
            elapsed < std::time::Duration::from_millis(25),
            "output_read stalled for {:?} on non-query ANSI SGR output",
            elapsed
        );
    }

    #[test]
    fn test_wezterm_b02_large_burst_with_small_max_scrollback_no_saturation() {
        let ch = EventChannel::new();
        let mut backend = WeztermBackend::new(10, 80).expect("wezterm backend");
        backend.set_event_sender(ch.sender());
        backend.set_max_scrollback(200);

        let mut payload = String::new();
        for i in 0..1200 {
            payload.push_str(&format!("line-{:04}\r\n", i));
        }
        backend
            .process_input(payload.as_bytes())
            .expect("process_input");

        let mut pushed = 0usize;
        for ev in ch.drain() {
            match ev {
                TermEvent::ScrollbackPush(_) => pushed += 1,
                TermEvent::ScrollbackPushBatch(batch) => pushed += batch.len(),
                _ => {}
            }
        }
        assert!(
            pushed >= 1150,
            "expected >=1150 scrollback lines emitted without saturation, got {}",
            pushed
        );
    }

    #[test]
    fn wezterm_keeps_marks_that_come_alone() {
        let row = |backend: &WeztermBackend| -> String {
            backend.get_screen_rows_batch(0, 1).concat().iter().flat_map(|cell| cell.chars[..cell.char_count as usize].to_vec())
                .collect::<String>().trim_end().to_string()
        };
        for text in [
            "e\u{301}le\u{300}", "ที่นี่", "हिन्दी", "مَرْحَ", "👨\u{200d}👩\u{200d}👧", "❤\u{fe0f}", "မြန်မာ",
        ] {
            use unicode_normalization::UnicodeNormalization;
            let want: String = text.nfc().chain("|".chars()).collect();
            let mut by_char = WeztermBackend::new(4, 40).expect("backend");
            for c in text.chars().chain(['|']) {
                by_char.process_input(c.to_string().as_bytes()).expect("input");
            }
            assert_eq!(row(&by_char), want, "by characters");
            let mut by_byte = WeztermBackend::new(4, 40).expect("backend");
            for b in text.bytes().chain([b'|']) {
                by_byte.process_input(&[b]).expect("input");
            }
            assert_eq!(row(&by_byte), want, "by bytes");
            // The mark of a character at the end of the row does not wrap.
            let mut narrow = WeztermBackend::new(4, 3).expect("backend");
            // The end of a line stays in the scrollback.
            let mut short = WeztermBackend::new(2, 40).expect("backend");
            let channel = crate::event::EventChannel::new();
            short.set_event_sender(channel.sender());
            short.process_input(format!("{text}|\r\n1\r\n2\r\n").as_bytes()).expect("input");
            let history: String = channel.drain().into_iter().flat_map(|event| match event {
                TermEvent::ScrollbackPush(line) => vec![line],
                TermEvent::ScrollbackPushBatch(lines) => lines,
                _ => vec![],
            }).take(1).flat_map(|line| line.cells.to_vec())
                .flat_map(|cell| cell.chars[..cell.char_count as usize].to_vec()).collect();
            assert_eq!(history.trim_end().nfc().collect::<String>(), want, "in the scrollback");
            narrow.process_input("abe".as_bytes()).expect("input");
            narrow.process_input("\u{301}".as_bytes()).expect("input");
            narrow.process_input(b"x").expect("input");
            assert_eq!(row(&narrow), "abé");
        }
        // Not within a sequence, nor without a character before.
        let mut backend = WeztermBackend::new(4, 40).expect("backend");
        backend.process_input("\u{301}ab\x1b]0;".as_bytes()).expect("input");
        backend.process_input("\u{301}t\x07c".as_bytes()).expect("input");
        assert_eq!(row(&backend), "abc");
    }

    #[test]
    fn wezterm_replies_to_several_queries_come_together() {
        let mut backend = WeztermBackend::new(24, 80).expect("backend");
        let mut buf = [0u8; 256];
        for bracketed in ["\x1b[?2004l", "\x1b[?2004h"] {
            for _ in 0..200 {
                let input = format!("{bracketed}\x1b[H\x1b[6n\x1b[5n\x1b[2;3H\x1b[6n");
                backend.process_input(input.as_bytes()).expect("input");
                let n = backend.output_read(&mut buf);
                assert_eq!(String::from_utf8_lossy(&buf[..n]), "\x1b[1;1R\x1b[0n\x1b[2;3R");
                assert_eq!(backend.output_read(&mut buf), 0);
            }
        }
    }

    #[test]
    fn wezterm_split_query_receives_async_reply() {
        let mut backend = WeztermBackend::new(24, 80).expect("backend");
        let mut buf = [0u8; 64];

        // Chunk 1: incomplete CSI prefix must not stall or consume the query flag prematurely
        backend.process_input(b"\x1b[").expect("chunk 1");
        assert_eq!(backend.output_read(&mut buf), 0);

        // Chunk 2: completes DSR CPR (`6n`) -> stateful scanner sets pending_async_write and gets reply
        backend.process_input(b"6n").expect("chunk 2");
        let n = backend.output_read(&mut buf);
        let reply = String::from_utf8_lossy(&buf[..n]);
        assert!(
            reply.starts_with("\x1b[") && reply.ends_with('R'),
            "expected CPR reply after split CSI 6n, got: {:?}",
            reply
        );

        // Interrupted OSC followed immediately by CSI 6n must re-dispatch '[' from Esc
        let mut scanner = imp::WeztermQueryScanner::default();
        assert!(!scanner.feed(b"\x1b]0;unterminated\x1b["));
        assert!(scanner.feed(b"6n"));
        assert!(!scanner.feed(b"\x1b]0;unterminated\x1baZ"));
    }

    #[test]
    fn pieces_do_not_split_characters() {
        let pieces = |text: &str, rows, cols| {
            let mut rest = text.as_bytes();
            let mut pieces = Vec::new();
            while !rest.is_empty() {
                let (piece, next) = rest.split_at(super::imp::piece_with_visible_rows(rest, rows, cols));
                pieces.push(std::str::from_utf8(piece).unwrap().to_string());
                rest = next;
            }
            pieces
        };
        assert_eq!(pieces("한글한글", 3, 7), ["한글", "한글"]);
        assert_eq!(pieces("a\nb\nc\nd", 4, 10), ["a\nb", "\nc", "\nd"]);
        // Families of emoji and Hangul from single letters stay whole.
        assert_eq!(pieces("👨‍👩‍👧x", 1, 2), ["👨‍👩‍👧", "x"]);
        assert_eq!(pieces("\u{1112}\u{1161}\u{11ab}가", 1, 2), ["\u{1112}\u{1161}\u{11ab}", "가"]);
    }

    #[test]
    fn test_v0160_wezterm_zero_max_scrollback_emits_no_scrollback_push() {
        let mut backend = WeztermBackend::new(4, 20).expect("backend");
        let ch = EventChannel::new();
        backend.set_event_sender(ch.sender());
        backend.set_max_scrollback(0);

        for i in 0..8 {
            backend
                .process_input(format!("line-{}\r\n", i).as_bytes())
                .unwrap();
        }
        let events = ch.drain();
        assert!(
            !events.iter().any(|e| matches!(
                e,
                TermEvent::ScrollbackPush(_) | TermEvent::ScrollbackPushBatch(_)
            )),
            "max_scrollback == 0 must not emit ScrollbackPush/Batch, got: {:?}",
            events
        );
    }
}
