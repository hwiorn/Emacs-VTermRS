//! Alacritty VT Backend (`alacritty_terminal` 0.26).

use super::{
    encode_unichar, encode_xterm_key, Cell, CellAttrs, Color, CursorPos, DamageRegion, Modifiers,
    TermKey, UnderlineStyle, VtBackend,
};
#[cfg(feature = "backend-alacritty")]
use super::{TextCursor, TextRow};
use crate::event::EventSender;
use anyhow::Result;

#[cfg(feature = "backend-alacritty")]
mod imp {
    use super::*;
    use crate::backend::MovedCells;
    use crate::event::TermEvent;
    use crate::scrollback::ScrollbackLine;
    use alacritty_terminal::event::{Event as AlacrittyEvent, EventListener};
    use alacritty_terminal::grid::{Dimensions, Grid};
    use alacritty_terminal::index::{Column, Line, Point};
    use alacritty_terminal::term::cell::{Cell as AlacrittyCell, Flags};
    use alacritty_terminal::term::{Config, Term, TermDamage, TermMode};
    use alacritty_terminal::vte::ansi::{Color as AnsiColor, NamedColor, Processor};
    use parking_lot::{Mutex, RwLock};
    use std::sync::Arc;

    /// Chunk size for `process_input` so even huge single bursts never overflow `scrolling_history`.
    /// Maximum input bytes fed to `vte::ansi::Processor` per chunk before
    /// capturing scrollback. 4 KiB holds at most 4,096 newlines, strictly below
    /// `alacritty_terminal`'s 10,000-line history cap so short lines never overflow.
    const INPUT_CHUNK_BYTES: usize = 4096;
    /// Internal history clear threshold (5120 + 4096 max chunk < 10,000 `scrolling_history`).
    const HISTORY_FLUSH_THRESHOLD: usize = 5120;

    /// Alacritty can leave one half of a wide character behind when the other
    /// half is deleted or shifted. Show a blank there, as other terminals do.
    fn blank_half_characters(cells: &mut [Cell]) {
        for i in 0..cells.len() {
            let lost_right = cells[i].width > 1 && cells.get(i + 1).map_or(true, |c| c.width != 0);
            let lost_left = cells[i].width == 0 && (i == 0 || cells[i - 1].width < 2);
            if lost_right || lost_left {
                let mut blank = Cell::new(' ');
                blank.bg = cells[i].bg.clone();
                cells[i] = blank;
            }
        }
    }

    struct TermSize {
        cols: usize,
        lines: usize,
    }

    impl Dimensions for TermSize {
        fn total_lines(&self) -> usize {
            self.lines
        }

        fn screen_lines(&self) -> usize {
            self.lines
        }

        fn columns(&self) -> usize {
            self.cols
        }
    }

    #[derive(Clone)]
    struct AlacrittyEventProxy {
        output_buffer: Arc<Mutex<std::collections::VecDeque<u8>>>,
        title: Arc<RwLock<Option<String>>>,
        event_tx: Arc<RwLock<Option<EventSender>>>,
    }

    impl EventListener for AlacrittyEventProxy {
        fn send_event(&self, event: AlacrittyEvent) {
            match event {
                AlacrittyEvent::PtyWrite(text) => {
                    // The attributes of alacritty leave out sixel, which the interceptor shows.
                    let text = if text == "\x1b[?6c" { "\x1b[?6;4c".to_string() } else { text };
                    crate::backend::push_bounded_output_deque(
                        &mut self.output_buffer.lock(),
                        text.as_bytes(),
                    );
                }
                AlacrittyEvent::Title(title) => {
                    *self.title.write() = if title.is_empty() {
                        None
                    } else {
                        Some(title.clone())
                    };
                    if let Some(ref tx) = *self.event_tx.read() {
                        let _ = tx.send(TermEvent::TitleChanged(title));
                    }
                }
                AlacrittyEvent::ResetTitle => {
                    *self.title.write() = None;
                }
                AlacrittyEvent::Bell => {
                    if let Some(ref tx) = *self.event_tx.read() {
                        let _ = tx.send(TermEvent::Bell);
                    }
                }
                _ => {}
            }
        }
    }

    /// Zero-allocation streaming CSI detector for `CSI ? ... 1049 ... l`
    /// (Alacritty / vte 0.15 alt-screen exit mode). Matches VTE's C0 execute
    /// handling inside CSI, 32-parameter limit, leading zeros (`?01049l`), and
    /// arbitrary chunk splits.
    #[derive(Default)]
    struct AltExitCsiDetector {
        state: u8, // 0=Ground, 1=Esc, 2=CsiStart, 3=CsiPrivateParams
        cur_param: u32,
        param_idx: u8,
        has_digit: bool,
        saw_1049: bool,
    }

    /// Sequences that alacritty_terminal ignores or treats differently.
    enum Replacement {
        /// ED 1, or ED 2 if `all`.
        Erase { all: bool },
        /// Modes 47 and 1047, which alacritty does not know.
        AltScreen(bool),
        /// DECSTR, which leaves application cursor keys on.
        SoftReset,
        /// SGR, where 21 is a double underline and not the end of bold.
        Sgr(Vec<u8>),
        /// Cells move, and cut no wide character. The library only repairs some of them.
        MovedCells(MovedCells),
        /// ECH with that many cells, or EL 1, which ends with the cell of the cursor. The
        /// library leaves the second half of a wide character behind the last cell, and
        /// what is written there later is not shown.
        EraseCells(usize),
    }

    /// The SGR parameters at the start of BODY, which follows `ESC [`, with 4:2 in
    /// place of 21, if there is one, and the length of the sequence.
    fn sgr_with_double_underline(body: &[u8]) -> Option<(Vec<u8>, usize)> {
        let end = body.iter().position(|b| !matches!(b, b'0'..=b';'))?;
        let params = &body[..end];
        if body[end] != b'm' || memchr::memmem::find(params, b"21").is_none() {
            return None;
        }
        let mut out = b"\x1b[".to_vec();
        let mut found = false;
        // Parameters of a color, whose values are no attributes.
        let mut color_params = 0;
        let mut color_starts = false;
        for (i, param) in params.split(|&b| b == b';').enumerate() {
            if i > 0 {
                out.push(b';');
            }
            let zeros = param.iter().take_while(|&&b| b == b'0').count();
            let value = &param[zeros..];
            if color_starts {
                color_starts = false;
                color_params = match value {
                    b"5" => 1,
                    b"2" => 3,
                    _ => 0,
                };
            } else if color_params > 0 {
                color_params -= 1;
            } else if value == b"21" {
                out.extend_from_slice(b"4:2");
                found = true;
                continue;
            } else {
                color_starts = matches!(value, b"38" | b"48" | b"58");
            }
            out.extend_from_slice(param);
        }
        out.push(b'm');
        found.then_some((out, end + 1))
    }

    impl Replacement {
        /// The replacement for the CSI with the given BODY, which follows
        /// `ESC [`, and the length of that sequence in BODY.
        fn for_csi(body: &[u8]) -> Option<(Self, usize)> {
            if let Some((moved, len)) = MovedCells::parse(body) {
                return Some((Self::MovedCells(moved), len));
            }
            let digits = body.iter().take_while(|b| b.is_ascii_digit()).count();
            if body.get(digits) == Some(&b'X') {
                let count = body[..digits].iter().fold(0usize, |count, digit| {
                    count.saturating_mul(10).saturating_add(usize::from(digit - b'0'))
                });
                return Some((Self::EraseCells(count.max(1)), digits + 1));
            }
            if let Some((sgr, len)) = sgr_with_double_underline(body) {
                return Some((Self::Sgr(sgr), len));
            }
            let zeros = body.iter().take_while(|&&b| b == b'0').count();
            let body = &body[zeros..];
            [
                (&b"1J"[..], Self::Erase { all: false }),
                (b"2J", Self::Erase { all: true }),
                (b"1K", Self::EraseCells(1)),
                (b"?47h", Self::AltScreen(true)),
                (b"?47l", Self::AltScreen(false)),
                (b"?1047h", Self::AltScreen(true)),
                (b"?1047l", Self::AltScreen(false)),
                (b"!p", Self::SoftReset),
            ]
            .into_iter()
            .find(|(sequence, _)| body.starts_with(sequence))
            .map(|(sequence, replacement)| (replacement, zeros + sequence.len()))
        }
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum AltExitKind {
        None,
        Csi,
        Ris,
    }

    impl AltExitCsiDetector {
        const VTE_MAX_PARAMS: u8 = 32;

        fn reset(&mut self) {
            self.state = 0;
            self.cur_param = 0;
            self.param_idx = 0;
            self.has_digit = false;
            self.saw_1049 = false;
        }

        fn feed(&mut self, b: u8) -> AltExitKind {
            // VTE executes C0 controls (0x00..=0x17, 0x19, 0x1c..=0x1f) in-place
            // without disturbing ESC/CSI parser state; CAN (0x18) / SUB (0x1a) cancel.
            match b {
                0x00..=0x17 | 0x19 | 0x1c..=0x1f => return AltExitKind::None,
                0x18 | 0x1a => {
                    self.reset();
                    return AltExitKind::None;
                }
                _ => {}
            }
            match self.state {
                0 => {
                    if b == 0x1b {
                        self.state = 1;
                    }
                    AltExitKind::None
                }
                1 => {
                    if b == b'[' {
                        self.state = 2;
                    } else if b == b'c' {
                        // RIS (`ESC c`) exits alt screen and resets terminal state.
                        self.state = 0;
                        return AltExitKind::Ris;
                    } else if b != 0x1b {
                        self.state = 0;
                    }
                    AltExitKind::None
                }
                2 => {
                    if b == b'?' {
                        self.state = 3;
                        self.cur_param = 0;
                        self.param_idx = 0;
                        self.has_digit = false;
                        self.saw_1049 = false;
                    } else if b == 0x1b {
                        self.state = 1;
                    } else {
                        self.state = 0;
                    }
                    AltExitKind::None
                }
                _ => match b {
                    b'0'..=b'9' => {
                        if self.param_idx < Self::VTE_MAX_PARAMS {
                            self.cur_param = self
                                .cur_param
                                .saturating_mul(10)
                                .saturating_add((b - b'0') as u32);
                            self.has_digit = true;
                        }
                        AltExitKind::None
                    }
                    b';' => {
                        if self.param_idx < Self::VTE_MAX_PARAMS {
                            if self.has_digit
                                && matches!(self.cur_param, 1049 | 1047 | 47)
                            {
                                self.saw_1049 = true;
                            }
                            self.param_idx += 1;
                        }
                        self.cur_param = 0;
                        self.has_digit = false;
                        AltExitKind::None
                    }
                    b'l' => {
                        let matched = self.saw_1049
                            || (self.param_idx < Self::VTE_MAX_PARAMS
                                && self.has_digit
                                && matches!(self.cur_param, 1049 | 1047 | 47));
                        self.reset();
                        if matched {
                            AltExitKind::Csi
                        } else {
                            AltExitKind::None
                        }
                    }
                    0x1b => {
                        self.reset();
                        self.state = 1;
                        AltExitKind::None
                    }
                    _ => {
                        self.reset();
                        AltExitKind::None
                    }
                },
            }
        }
    }

    pub struct AlacrittyBackend {
        term: Arc<RwLock<Term<AlacrittyEventProxy>>>,
        parser: parking_lot::Mutex<Processor>,
        rows: u16,
        cols: u16,
        output_buffer: Arc<Mutex<std::collections::VecDeque<u8>>>,
        title: Arc<RwLock<Option<String>>>,
        event_tx: Arc<RwLock<Option<EventSender>>>,
        damage: DamageRegion,
        /// The rows that `damage` spans, unless it is a full redraw.
        damaged_rows: std::collections::BTreeSet<u16>,
        is_invalidated: bool,
        sync_flushed_pending: std::sync::atomic::AtomicBool,
        prev_scrollback_len: std::sync::atomic::AtomicUsize,
        /// Columns of the lines counted by `prev_scrollback_len`.
        captured_cols: std::sync::atomic::AtomicU16,
        max_scrollback: usize,
        was_alt_screen: std::sync::atomic::AtomicBool,
        resized_in_alt_screen: std::sync::atomic::AtomicBool,
        pending_clear_scrollback_on_primary: std::sync::atomic::AtomicBool,
        alt_exit_detector: AltExitCsiDetector,
        /// The main screen's cursor when the alternate screen was shown, and
        /// whether the size changed since.
        hidden_cursor: Option<(TextCursor, bool)>,
    }

    impl AlacrittyBackend {
        pub fn set_event_sender(&mut self, tx: EventSender) {
            *self.event_tx.write() = Some(tx);
        }

        /// Flush expired DEC 2026 synchronized output before render gating or frame reads.
        fn flush_expired_sync(&self) -> bool {
            let mut parser = self.parser.lock();
            if parser
                .sync_timeout()
                .sync_timeout()
                .is_some_and(|deadline| std::time::Instant::now() >= deadline)
            {
                self.flush_sync(&mut parser);
                return true;
            }
            false
        }

        /// Process the output that PARSER buffered for a synchronized update.
        fn flush_sync(&self, parser: &mut Processor) {
            let mut term = self.term.write();
            parser.stop_sync(&mut *term);
            if !term.mode().contains(TermMode::ALT_SCREEN)
                && self
                    .pending_clear_scrollback_on_primary
                    .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                term.grid_mut().clear_history();
                self.prev_scrollback_len
                    .store(0, std::sync::atomic::Ordering::Release);
            }
            self.capture_scrollback_shared(&mut term, false);
            self.sync_flushed_pending
                .store(true, std::sync::atomic::Ordering::Release);
        }

        pub fn is_invalidated(&self) -> bool {
            self.flush_expired_sync()
                || self
                    .sync_flushed_pending
                    .load(std::sync::atomic::Ordering::Acquire)
                || self.is_invalidated
        }

        pub fn clear_invalidated(&mut self) {
            self.is_invalidated = false;
        }

        pub fn set_default_colors(&mut self, _fg: (u8, u8, u8), _bg: (u8, u8, u8)) {}

        #[inline]
        fn convert_color(color: AnsiColor) -> Color {
            match color {
                AnsiColor::Named(named) => match named {
                    NamedColor::Black | NamedColor::DimBlack => Color::Indexed(0),
                    NamedColor::Red | NamedColor::DimRed => Color::Indexed(1),
                    NamedColor::Green | NamedColor::DimGreen => Color::Indexed(2),
                    NamedColor::Yellow | NamedColor::DimYellow => Color::Indexed(3),
                    NamedColor::Blue | NamedColor::DimBlue => Color::Indexed(4),
                    NamedColor::Magenta | NamedColor::DimMagenta => Color::Indexed(5),
                    NamedColor::Cyan | NamedColor::DimCyan => Color::Indexed(6),
                    NamedColor::White | NamedColor::DimWhite => Color::Indexed(7),
                    NamedColor::BrightBlack => Color::Indexed(8),
                    NamedColor::BrightRed => Color::Indexed(9),
                    NamedColor::BrightGreen => Color::Indexed(10),
                    NamedColor::BrightYellow => Color::Indexed(11),
                    NamedColor::BrightBlue => Color::Indexed(12),
                    NamedColor::BrightMagenta => Color::Indexed(13),
                    NamedColor::BrightCyan => Color::Indexed(14),
                    NamedColor::BrightWhite => Color::Indexed(15),
                    NamedColor::Foreground
                    | NamedColor::BrightForeground
                    | NamedColor::DimForeground
                    | NamedColor::Background
                    | NamedColor::Cursor => Color::Default,
                },
                AnsiColor::Spec(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
                AnsiColor::Indexed(idx) => Color::Indexed(idx),
            }
        }

        #[inline]
        fn convert_attrs(flags: Flags) -> (CellAttrs, UnderlineStyle) {
            let mut attrs = CellAttrs::empty();
            if flags.contains(Flags::BOLD) {
                attrs.insert(CellAttrs::BOLD);
            }
            if flags.contains(Flags::DIM) {
                attrs.insert(CellAttrs::DIM);
            }
            if flags.contains(Flags::ITALIC) {
                attrs.insert(CellAttrs::ITALIC);
            }
            if flags.contains(Flags::INVERSE) {
                attrs.insert(CellAttrs::REVERSE);
            }
            if flags.contains(Flags::STRIKEOUT) {
                attrs.insert(CellAttrs::STRIKE);
            }
            if flags.contains(Flags::HIDDEN) {
                attrs.insert(CellAttrs::CONCEAL);
            }

            let underline_style = if flags.contains(Flags::UNDERCURL) {
                attrs.insert(CellAttrs::UNDERLINE);
                UnderlineStyle::Curly
            } else if flags.contains(Flags::DOUBLE_UNDERLINE) {
                attrs.insert(CellAttrs::UNDERLINE);
                UnderlineStyle::Double
            } else if flags.contains(Flags::DOTTED_UNDERLINE) {
                attrs.insert(CellAttrs::UNDERLINE);
                UnderlineStyle::Dotted
            } else if flags.contains(Flags::DASHED_UNDERLINE) {
                attrs.insert(CellAttrs::UNDERLINE);
                UnderlineStyle::Dashed
            } else if flags.contains(Flags::UNDERLINE) {
                attrs.insert(CellAttrs::UNDERLINE);
                UnderlineStyle::Single
            } else {
                UnderlineStyle::None
            };

            (attrs, underline_style)
        }

        #[inline]
        fn cell_from_alacritty(cell: &AlacrittyCell) -> Cell {
            let flags = cell.flags;
            if flags.is_empty() && cell.zerowidth().is_none() {
                let mut chars = ['\0'; 6];
                let char_count = if cell.c != '\0' {
                    chars[0] = if cell.c == '\t' { ' ' } else { cell.c };
                    1
                } else {
                    0
                };
                return Cell {
                    chars,
                    char_count,
                    width: 1,
                    fg: Self::convert_color(cell.fg),
                    bg: Self::convert_color(cell.bg),
                    attrs: CellAttrs::empty(),
                    underline_style: UnderlineStyle::None,
                    underline_color: None,
                };
            }

            let mut chars = ['\0'; 6];
            let mut char_count = 0u8;

            let (width, is_leading_spacer) = if flags.contains(Flags::WIDE_CHAR) {
                (2, false)
            } else if flags.contains(Flags::WIDE_CHAR_SPACER) {
                (0, false)
            } else if flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
                (1, true)
            } else {
                (1, false)
            };

            // A leading spacer is a column left free before a wide character.
            if width > 0 && !is_leading_spacer {
                let c = if cell.c == '\t' { ' ' } else { cell.c };
                if c != '\0' {
                    chars[0] = c;
                    char_count = 1;
                }
                if let Some(zerowidth) = cell.zerowidth() {
                    for &zw in zerowidth.iter().take(5) {
                        if (char_count as usize) < 6 {
                            chars[char_count as usize] = zw;
                            char_count += 1;
                        }
                    }
                }
            }

            let (attrs, underline_style) = Self::convert_attrs(flags);
            let underline_color = cell.underline_color().map(Self::convert_color);

            Cell {
                chars,
                char_count,
                width,
                fg: Self::convert_color(cell.fg),
                bg: Self::convert_color(cell.bg),
                attrs,
                underline_style,
                underline_color,
            }
        }

        /// Blank the wide characters in the row of the cursor that are across one of the
        /// EDGES, which are for the column of the cursor and the number of columns.
        /// Return these two.
        fn blank_characters_across(
            &mut self,
            edges: impl Fn(usize, usize) -> [Option<usize>; 2],
        ) -> (usize, usize) {
            let mut parser = self.parser.lock();
            if parser.sync_timeout().sync_timeout().is_some() {
                self.flush_sync(&mut parser);
            }
            let mut term = self.term.write();
            let point = term.grid().cursor.point;
            let (column, columns) = (point.column.0, term.columns());
            let row = &mut term.grid_mut()[point.line];
            for edge in edges(column, columns).into_iter().flatten() {
                if (1..columns).contains(&edge)
                    && row[Column(edge - 1)].flags.contains(Flags::WIDE_CHAR)
                {
                    for column in [edge - 1, edge] {
                        let cell = &mut row[Column(column)];
                        cell.clear_wide();
                        cell.c = ' ';
                        cell.flags.remove(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER);
                    }
                }
            }
            (column, columns)
        }

        /// ED 1, or ED 2 if ALL. Alacritty moves the screen to the history on
        /// ED 2, so programs that redraw in a loop would push the real history
        /// out, and its ED 1 forgets the first row when the cursor is on the second.
        fn erase_screen(&mut self, all: bool) -> Result<()> {
            // The cursor row is known only once buffered output is processed. The
            // interceptor keeps holding back redraws until the update ends.
            {
                let mut parser = self.parser.lock();
                if parser.sync_timeout().sync_timeout().is_some() {
                    self.flush_sync(&mut parser);
                }
                let mut term = self.term.write();
                if term.grid().cursor.point.line == Line(1) {
                    term.grid_mut().reset_region(..Line(1));
                }
            }
            self.process_plain_input(b"\x1b[1J")?;
            if all {
                self.process_plain_input(b"\x1b[J")?;
            }
            Ok(())
        }

        fn process_plain_input(&mut self, data: &[u8]) -> Result<()> {
            let term_arc = self.term.clone();
            let mut term = term_arc.write();

            let mut rest = data;
            if self
                .pending_clear_scrollback_on_primary
                .load(std::sync::atomic::Ordering::Acquire)
                && term.mode().contains(TermMode::ALT_SCREEN)
            {
                // Advance up to each potential CSI mode-reset (`l`) or RIS (`c`) terminator so
                // primary history is cleared at the exact byte boundary of ?1049l/?1047l/?47l/ESC c
                // BEFORE any subsequent primary-screen output in the same chunk can scroll.
                while !rest.is_empty()
                    && self
                        .pending_clear_scrollback_on_primary
                        .load(std::sync::atomic::Ordering::Acquire)
                {
                    let split = memchr::memchr2(b'l', b'c', rest).map_or(rest.len(), |i| i + 1);
                    let chunk = &rest[..split];
                    let mut exit_kind = AltExitKind::None;
                    for &b in chunk {
                        let k = self.alt_exit_detector.feed(b);
                        if k != AltExitKind::None {
                            exit_kind = k;
                        }
                    }
                    self.parser.lock().advance(&mut *term, chunk);
                    rest = &rest[split..];
                    // If CSI ?...1049...l or RIS arrived inside an active DEC 2026 synchronized
                    // update block, alacritty_terminal buffers it until ?2026l. Only resume
                    // ?2026h if flushing ?2026l exited ALT_SCREEN via CSI (never after RIS,
                    // which performs a full terminal reset and clears DEC 2026).
                    let mut exited_via_sync_flush = false;
                    if exit_kind != AltExitKind::None && term.mode().contains(TermMode::ALT_SCREEN) {
                        self.parser.lock().advance(&mut *term, b"\x1b[?2026l");
                        exited_via_sync_flush = !term.mode().contains(TermMode::ALT_SCREEN);
                    }
                    if !term.mode().contains(TermMode::ALT_SCREEN) {
                        term.grid_mut().clear_history();
                        self.prev_scrollback_len.store(0, std::sync::atomic::Ordering::Release);
                        self.pending_clear_scrollback_on_primary
                            .store(false, std::sync::atomic::Ordering::Release);
                        self.alt_exit_detector.reset();
                        self.capture_scrollback_locked(&mut term, false);
                    }
                    if exited_via_sync_flush && exit_kind != AltExitKind::Ris {
                        self.parser.lock().advance(&mut *term, b"\x1b[?2026h");
                    }
                }
            }
            if !rest.is_empty() {
                if term.mode().contains(TermMode::ALT_SCREEN) {
                    for &b in rest {
                        let _ = self.alt_exit_detector.feed(b);
                    }
                } else {
                    self.alt_exit_detector.reset();
                }
                if rest.len() <= INPUT_CHUNK_BYTES {
                    self.parser.lock().advance(&mut *term, rest);
                    if !term.mode().contains(TermMode::ALT_SCREEN)
                        && self
                            .pending_clear_scrollback_on_primary
                            .swap(false, std::sync::atomic::Ordering::AcqRel)
                    {
                        term.grid_mut().clear_history();
                        self.prev_scrollback_len.store(0, std::sync::atomic::Ordering::Release);
                    }
                    self.capture_scrollback_locked(&mut term, false);
                } else {
                    for chunk in rest.chunks(INPUT_CHUNK_BYTES) {
                        self.parser.lock().advance(&mut *term, chunk);
                        if !term.mode().contains(TermMode::ALT_SCREEN)
                            && self
                                .pending_clear_scrollback_on_primary
                                .swap(false, std::sync::atomic::Ordering::AcqRel)
                        {
                            term.grid_mut().clear_history();
                            self.prev_scrollback_len.store(0, std::sync::atomic::Ordering::Release);
                        }
                        self.capture_scrollback_locked(&mut term, false);
                    }
                }
            }

            // Flush alacritty_terminal's internal DEC 2026 sync buffer if its
            // deadline expired so a missing ?2026l can never freeze rendering (H7).
            let expired = {
                let mut parser = self.parser.lock();
                if parser
                    .sync_timeout()
                    .sync_timeout()
                    .is_some_and(|deadline| std::time::Instant::now() >= deadline)
                {
                    parser.stop_sync(&mut *term);
                    true
                } else {
                    false
                }
            };
            if expired {
                if !term.mode().contains(TermMode::ALT_SCREEN)
                    && self
                        .pending_clear_scrollback_on_primary
                        .swap(false, std::sync::atomic::Ordering::AcqRel)
                {
                    term.grid_mut().clear_history();
                    self.prev_scrollback_len.store(0, std::sync::atomic::Ordering::Release);
                }
                self.capture_scrollback_locked(&mut term, false);
            }

            // Collect real partial row damage from alacritty_terminal and union into self.damage
            match term.damage() {
                TermDamage::Full => {
                    self.damage = DamageRegion {
                        start_row: 0,
                        end_row: self.rows,
                        is_full_redraw: true,
                    };
                    self.is_invalidated = true;
                }
                TermDamage::Partial(lines) => {
                    let last_row = self.rows.saturating_sub(1);
                    self.damaged_rows
                        .extend(lines.map(|bounds| (bounds.line as u16).min(last_row)));
                    if let (Some(&first), Some(&last)) =
                        (self.damaged_rows.first(), self.damaged_rows.last())
                    {
                        if !self.damage.is_full_redraw {
                            self.damage = DamageRegion {
                                start_row: first,
                                end_row: last + 1,
                                is_full_redraw: self.damaged_rows.len() >= self.rows as usize,
                            };
                        }
                        self.is_invalidated = true;
                    }
                }
            }
            term.reset_damage();
            Ok(())
        }

        fn capture_scrollback_shared(
            &self,
            term: &mut Term<AlacrittyEventProxy>,
            from_resize: bool,
        ) -> bool {
            let is_alt = term.mode().contains(TermMode::ALT_SCREEN);
            let prev_alt = self
                .was_alt_screen
                .swap(is_alt, std::sync::atomic::Ordering::AcqRel);
            let alt_changed = is_alt != prev_alt;
            if alt_changed {
                if let Some(ref tx) = *self.event_tx.read() {
                    let _ = tx.send(TermEvent::AltScreenChanged(is_alt));
                }
            }
            if is_alt {
                if from_resize {
                    self.resized_in_alt_screen
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                return alt_changed;
            }
            // Consume any alt-screen resize marker unconditionally on the first
            // primary-screen capture so it cannot linger and misclassify a later
            // RIS (`\x1bc`) clear as a resize pop.
            let had_alt_resize = self
                .resized_in_alt_screen
                .swap(false, std::sync::atomic::Ordering::AcqRel);

            // A new width reflows the history: replace the lines sent before.
            let captured_cols = self
                .captured_cols
                .swap(self.cols, std::sync::atomic::Ordering::AcqRel);
            if captured_cols != self.cols {
                let sent = self
                    .prev_scrollback_len
                    .swap(0, std::sync::atomic::Ordering::AcqRel);
                if let Some(ref tx) = *self.event_tx.read() {
                    let _ = tx.send(TermEvent::ScrollbackPop(sent));
                }
            }

            let history_size = term.grid().history_size();
            let prev_sb = self
                .prev_scrollback_len
                .load(std::sync::atomic::Ordering::Acquire);
            if history_size > prev_sb {
                if self.max_scrollback == 0 {
                    term.grid_mut().clear_history();
                    self.prev_scrollback_len
                        .store(0, std::sync::atomic::Ordering::Release);
                    return alt_changed;
                }
                let delta = history_size - prev_sb;
                let tx_guard = self.event_tx.read();
                if let Some(ref tx) = *tx_guard {
                    let cols = self.cols as usize;
                    let mut lines_to_send = Vec::with_capacity(delta);

                    // Push oldest-first: Line(-delta) ..= Line(-1)
                    for i in (0..delta).rev() {
                        let line_idx = Line(-(i as i32 + 1));
                        let row = &term.grid()[line_idx];
                        let mut cells = Vec::with_capacity(cols);
                        for col in 0..cols {
                            cells.push(Self::cell_from_alacritty(&row[Column(col)]));
                        }
                        let wrapped =
                            cols > 0 && row[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
                        lines_to_send.push(ScrollbackLine { cells, wrapped });
                    }

                    if lines_to_send.len() == 1 {
                        let _ = tx.send(TermEvent::ScrollbackPush(
                            lines_to_send.into_iter().next().unwrap(),
                        ));
                    } else if !lines_to_send.is_empty() {
                        let _ = tx.send(TermEvent::ScrollbackPushBatch(lines_to_send));
                    }
                }
                drop(tx_guard);

                self.prev_scrollback_len
                    .store(history_size, std::sync::atomic::Ordering::Release);

                // Prevent hitting the internal scrolling_history cap (10,000) so scrollback never stops.
                if history_size >= HISTORY_FLUSH_THRESHOLD {
                    term.grid_mut().clear_history();
                    self.prev_scrollback_len
                        .store(0, std::sync::atomic::Ordering::Release);
                }
            } else if history_size < prev_sb {
                let delta = prev_sb - history_size;
                self.prev_scrollback_len
                    .store(history_size, std::sync::atomic::Ordering::Release);
                let effective_from_resize = from_resize || had_alt_resize;
                if effective_from_resize {
                    // Expanding the window pulls lines back from history; emit Pop
                    // instead of Clear so shared RingScrollback history is preserved.
                    if let Some(ref tx) = *self.event_tx.read() {
                        let _ = tx.send(TermEvent::ScrollbackPop(delta));
                    }
                } else if history_size == 0 && delta > 0 {
                    if let Some(ref tx) = *self.event_tx.read() {
                        let _ = tx.send(TermEvent::ScrollbackClear);
                    }
                }
            }
            alt_changed
        }

        /// The row of GRID with INDEX, which counts from the oldest line.
        fn text_row(grid: &Grid<AlacrittyCell>, index: usize) -> TextRow {
            let row = &grid[Line(index as i32 - grid.history_size() as i32)];
            let last = &row[Column(grid.columns() - 1)];
            let wrapped = last.flags.contains(Flags::WRAPLINE);
            let is_free = if wrapped {
                last.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER)
            } else {
                last.c == ' ' && !last.flags.contains(Flags::WIDE_CHAR_SPACER)
            };
            TextRow {
                len: grid.columns() - usize::from(is_free),
                wrapped,
                blank: (0..grid.columns()).all(|col| {
                    let cell = &row[Column(col)];
                    cell.c == ' ' && !cell.flags.contains(Flags::WIDE_CHAR_SPACER)
                }),
            }
        }

        fn text_cursor(term: &Term<AlacrittyEventProxy>) -> Option<TextCursor> {
            let grid = term.grid();
            let row = grid.cursor.point.line.0 + grid.history_size() as i32;
            let col = grid.cursor.point.column.0 + usize::from(grid.cursor.input_needs_wrap);
            let row_at = |index| Self::text_row(grid, index);
            TextCursor::locate(row_at, grid.total_lines(), row.max(0) as usize, col)
        }

        /// alacritty can leave a blank row in a line that it joins around the cursor,
        /// so have that at the end of the text meanwhile.
        fn move_to_text_end(grid: &mut Grid<AlacrittyCell>) {
            let is_text = |cell: &AlacrittyCell| {
                cell.c != ' ' || cell.flags.contains(Flags::WIDE_CHAR_SPACER)
            };
            let end = (0..grid.screen_lines() as i32).rev().find_map(|line| {
                let row = &grid[Line(line)];
                let col = (0..grid.columns()).rev().find(|&col| is_text(&row[Column(col)]))?;
                Some(Point::new(Line(line), Column(col)))
            });
            if let Some(end) = end {
                grid.cursor.point = end;
                grid.cursor.input_needs_wrap = false;
            }
        }

        /// alacritty does not count the columns that wrapping leaves free before
        /// wide characters when it moves the cursor, and moves rows to the history
        /// even if there are blank ones below the text. HISTORY is how many rows
        /// that had before, if known.
        fn place_text_cursor(
            term: &mut Term<AlacrittyEventProxy>,
            cursor: &TextCursor,
            history: Option<usize>,
        ) {
            let grid = term.grid_mut();
            let (lines, cols) = (grid.screen_lines(), grid.columns());
            let total = grid.total_lines();
            let Some((row, col)) = cursor.place(|index| Self::text_row(grid, index), total, cols)
            else {
                return;
            };
            let mut line = row as i32 - grid.history_size() as i32;
            let text_end = (0..total)
                .rev()
                .find(|&index| !Self::text_row(grid, index).blank)
                .unwrap_or(0);
            let last_used = row.max(text_end);
            if last_used >= total {
                let missing = last_used + 1 - total;
                grid.scroll_up(&(Line(0)..Line(lines as i32)), missing);
                line -= missing as i32;
            } else {
                let moved = history.map_or(0, |before| grid.history_size().saturating_sub(before));
                let wanted = moved.max((-line).max(0) as usize);
                let missing = wanted.min(total - 1 - last_used);
                if missing > 0 {
                    // A taller screen gets rows back; the blank ones are cut again.
                    grid.resize(false, lines + missing, cols);
                    line += missing as i32;
                    grid.cursor.point.line = Line(line.max(0));
                    grid.resize(false, lines, cols);
                }
            }
            grid.cursor.point = Point::new(Line(line.max(0)), Column(col.min(cols - 1)));
            grid.cursor.input_needs_wrap = col == cols;
        }

        fn capture_scrollback_locked(
            &mut self,
            term: &mut Term<AlacrittyEventProxy>,
            from_resize: bool,
        ) {
            if self.capture_scrollback_shared(term, from_resize) {
                self.damage = DamageRegion {
                    start_row: 0,
                    end_row: self.rows,
                    is_full_redraw: true,
                };
                self.is_invalidated = true;
            }
        }
    }

    impl VtBackend for AlacrittyBackend {
        fn new(rows: u16, cols: u16) -> Result<Self> {
            let safe_rows = rows.max(1);
            // alacritty_terminal requires at least 2 columns for wide (CJK) characters
            let safe_cols = cols.max(2);
            let size = TermSize {
                cols: safe_cols as usize,
                lines: safe_rows as usize,
            };
            let config = Config::default();
            let output_buffer = Arc::new(Mutex::new(std::collections::VecDeque::with_capacity(256)));
            let title = Arc::new(RwLock::new(None));
            let event_tx = Arc::new(RwLock::new(None));
            let proxy = AlacrittyEventProxy {
                output_buffer: output_buffer.clone(),
                title: title.clone(),
                event_tx: event_tx.clone(),
            };
            let term = Term::new(config, &size, proxy);

            Ok(Self {
                term: Arc::new(RwLock::new(term)),
                parser: parking_lot::Mutex::new(Processor::new()),
                rows: safe_rows,
                cols: safe_cols,
                output_buffer,
                title,
                event_tx,
                damage: DamageRegion {
                    start_row: 0,
                    end_row: safe_rows,
                    is_full_redraw: true,
                },
                damaged_rows: Default::default(),
                is_invalidated: true,
                sync_flushed_pending: std::sync::atomic::AtomicBool::new(false),
                prev_scrollback_len: std::sync::atomic::AtomicUsize::new(0),
                captured_cols: std::sync::atomic::AtomicU16::new(safe_cols),
                max_scrollback: 1000,
                was_alt_screen: std::sync::atomic::AtomicBool::new(false),
                resized_in_alt_screen: std::sync::atomic::AtomicBool::new(false),
                pending_clear_scrollback_on_primary: std::sync::atomic::AtomicBool::new(false),
                alt_exit_detector: AltExitCsiDetector::default(),
                hidden_cursor: None,
            })
        }

        fn process_input(&mut self, data: &[u8]) -> Result<()> {
            let mut data = data;
            while let Some((pos, replacement, len)) = memchr::memmem::find_iter(data, b"\x1b[")
                .find_map(|pos| {
                    let (replacement, len) = Replacement::for_csi(&data[pos + 2..])?;
                    Some((pos, replacement, len))
                })
            {
                self.process_plain_input(&data[..pos])?;
                match replacement {
                    Replacement::Erase { all } => {
                        self.blank_characters_across(|column, _| [Some(column + 1), None]);
                        self.erase_screen(all)?;
                    }
                    Replacement::AltScreen(true) => self.process_plain_input(b"\x1b[?1049h")?,
                    Replacement::AltScreen(false) => self.process_plain_input(b"\x1b[?1049l")?,
                    Replacement::SoftReset => self.process_plain_input(b"\x1b[!p\x1b[?1l")?,
                    Replacement::Sgr(sgr) => self.process_plain_input(&sgr)?,
                    Replacement::MovedCells(moved) => {
                        let (column, columns) =
                            self.blank_characters_across(|column, columns| moved.edges(column, columns));
                        self.process_plain_input(moved.sequence(column, columns).as_bytes())?;
                    }
                    Replacement::EraseCells(count) => {
                        self.blank_characters_across(|column, _| [column.checked_add(count), None]);
                        self.process_plain_input(&data[pos..pos + 2 + len])?;
                    }
                }
                data = &data[pos + 2 + len..];
            }
            self.process_plain_input(data)
        }

        fn get_screen_cell(&self, row: u16, col: u16) -> Cell {
            if row >= self.rows || col >= self.cols {
                return Cell::new(' ');
            }
            let term = self.term.read();
            let grid = term.grid();
            let point = Point::new(Line(row as i32), Column(col as usize));
            Self::cell_from_alacritty(&grid[point])
        }

        fn screen_switching(&mut self) {
            let term = self.term.read();
            if !term.mode().contains(TermMode::ALT_SCREEN) {
                self.hidden_cursor = Self::text_cursor(&term).map(|cursor| (cursor, false));
            }
        }

        fn screen_switched(&mut self) {
            let term_arc = self.term.clone();
            let mut term = term_arc.write();
            if term.mode().contains(TermMode::ALT_SCREEN) {
                return;
            }
            if let Some((cursor, true)) = self.hidden_cursor.take() {
                Self::place_text_cursor(&mut term, &cursor, None);
                // Some programs restore the cursor after leaving.
                term.grid_mut().saved_cursor = term.grid().cursor.clone();
                self.capture_scrollback_locked(&mut term, true);
            }
        }

        fn row_links(&self, row: u16) -> Vec<u16> {
            if row >= self.rows {
                return Vec::new();
            }
            let term = self.term.read();
            let cells = &term.grid()[Line(row as i32)];
            (0..self.cols as usize)
                .map(|col| cells[Column(col)].hyperlink())
                .map(|link| link.map_or(0, |link| crate::backend::link_number(link.uri())))
                .collect()
        }

        fn is_row_wrapped(&self, row: u16) -> bool {
            if row + 1 >= self.rows || self.cols == 0 {
                return false;
            }
            let term = self.term.read();
            term.grid()[Line(row as i32)][Column(self.cols as usize - 1)]
                .flags
                .contains(Flags::WRAPLINE)
        }

        fn get_screen_line(&self, row: u16) -> Vec<Cell> {
            if row >= self.rows {
                return vec![Cell::new(' '); self.cols as usize];
            }
            let term = self.term.read();
            let grid = term.grid();
            let grid_row = &grid[Line(row as i32)];
            let cols = self.cols as usize;
            let mut cells = Vec::with_capacity(cols);
            for col in 0..cols {
                cells.push(Self::cell_from_alacritty(&grid_row[Column(col)]));
            }
            blank_half_characters(&mut cells);
            cells
        }

        fn get_screen_rows_batch(&self, start_row: u16, end_row: u16) -> Vec<Vec<Cell>> {
            self.flush_expired_sync();
            let clamped_start = start_row.min(self.rows);
            let clamped_end = end_row.min(self.rows);
            if clamped_start >= clamped_end {
                return Vec::new();
            }

            let term = self.term.read();
            let grid = term.grid();
            let cols = self.cols as usize;

            (clamped_start..clamped_end)
                .map(|row| {
                    let grid_row = &grid[Line(row as i32)];
                    let mut cells = Vec::with_capacity(cols);
                    for col in 0..cols {
                        cells.push(Self::cell_from_alacritty(&grid_row[Column(col)]));
                    }
                    blank_half_characters(&mut cells);
                    cells
                })
                .collect()
        }

        fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
            let safe_rows = rows.max(1);
            // alacritty_terminal requires at least 2 columns for wide (CJK) characters
            let safe_cols = cols.max(2);
            if safe_rows == self.rows && safe_cols == self.cols {
                self.damage = DamageRegion {
                    start_row: 0,
                    end_row: self.rows,
                    is_full_redraw: true,
                };
                self.is_invalidated = true;
                return Ok(());
            }
            let size = TermSize {
                cols: safe_cols as usize,
                lines: safe_rows as usize,
            };
            let term_arc = self.term.clone();
            let mut term = term_arc.write();
            let text_cursor = (safe_cols != self.cols
                && !term.mode().contains(TermMode::ALT_SCREEN))
            .then(|| Self::text_cursor(&term))
            .flatten();
            let history = term.grid().history_size();
            if text_cursor.is_some() {
                Self::move_to_text_end(term.grid_mut());
            }
            term.resize(size);
            if let Some(text_cursor) = text_cursor {
                Self::place_text_cursor(&mut term, &text_cursor, Some(history));
            }
            term.reset_damage();
            self.rows = safe_rows;
            self.cols = safe_cols;
            if !term.mode().contains(TermMode::ALT_SCREEN) {
                // Capture any lines pushed into history by shrinking or popped by expanding (H8).
                self.capture_scrollback_locked(&mut term, true);
            } else {
                self.resized_in_alt_screen
                    .store(true, std::sync::atomic::Ordering::Release);
                if let Some((_, is_resized)) = &mut self.hidden_cursor {
                    *is_resized = true;
                }
            }
            self.damage = DamageRegion {
                start_row: 0,
                end_row: safe_rows,
                is_full_redraw: true,
            };
            self.is_invalidated = true;
            Ok(())
        }

        fn get_cursor(&self) -> CursorPos {
            self.flush_expired_sync();
            let term = self.term.read();
            let cursor = term.grid().cursor.point;
            CursorPos {
                row: (cursor.line.0.max(0) as u16).min(self.rows.saturating_sub(1)),
                col: (cursor.column.0 as u16).min(self.cols.saturating_sub(1)),
            }
        }

        fn is_screen_eol(&self, row: u16, col: u16) -> bool {
            if row >= self.rows || col >= self.cols {
                return true;
            }
            let term = self.term.read();
            let grid = term.grid();
            let grid_row = &grid[Line(row as i32)];
            for c in (col as usize)..(self.cols as usize) {
                let cell = &grid_row[Column(c)];
                if (cell.c != ' ' && cell.c != '\0')
                    || cell.bg != AnsiColor::Named(NamedColor::Background)
                {
                    return false;
                }
            }
            true
        }

        fn is_alt_screen(&self) -> bool {
            self.term.read().mode().contains(TermMode::ALT_SCREEN)
        }

        fn get_title(&self) -> Option<String> {
            self.title.read().clone()
        }

        fn get_directory(&self) -> Option<String> {
            None
        }

        fn get_damage(&self) -> DamageRegion {
            // Also check DEC 2026 sync expiry on redraw poll even when no further
            // PTY input arrives so an unclosed ?2026h never freezes the final screen.
            // Use non-destructive load here; `clear_damage` resets `sync_flushed_pending`
            // so multiple server clients (JSON + Binary) all observe the full-redraw damage.
            if self.flush_expired_sync()
                || self
                    .sync_flushed_pending
                    .load(std::sync::atomic::Ordering::Acquire)
            {
                return DamageRegion {
                    start_row: 0,
                    end_row: self.rows,
                    is_full_redraw: true,
                };
            }
            if self.is_invalidated {
                self.damage.clone()
            } else {
                DamageRegion::default()
            }
        }

        fn get_damaged_regions(&self) -> Vec<DamageRegion> {
            let damage = self.get_damage();
            if damage.is_full_redraw || !self.is_invalidated {
                return vec![damage];
            }
            DamageRegion::from_rows(self.damaged_rows.iter().copied())
        }

        fn clear_damage(&mut self) {
            self.damage = DamageRegion::default();
            self.damaged_rows.clear();
            self.is_invalidated = false;
            self.sync_flushed_pending
                .store(false, std::sync::atomic::Ordering::Release);
        }

        fn keyboard_unichar(&mut self, c: char, modifiers: Modifiers) {
            let bytes = encode_unichar(c, modifiers);
            crate::backend::push_bounded_output_deque(&mut self.output_buffer.lock(), &bytes);
        }

        fn keyboard_key(&mut self, key: TermKey, modifiers: Modifiers) {
            let (app_cursor, app_keypad) = {
                let term = self.term.read();
                let mode = term.mode();
                (
                    mode.contains(TermMode::APP_CURSOR),
                    mode.contains(TermMode::APP_KEYPAD),
                )
            };
            let bytes = encode_xterm_key(key, modifiers, app_cursor, app_keypad);
            crate::backend::push_bounded_output_deque(&mut self.output_buffer.lock(), &bytes);
        }

        fn keyboard_start_paste(&mut self) {
            if self.term.read().mode().contains(TermMode::BRACKETED_PASTE) {
                crate::backend::push_bounded_output_deque(&mut self.output_buffer.lock(), b"\x1b[200~");
            }
        }

        fn keyboard_end_paste(&mut self) {
            if self.term.read().mode().contains(TermMode::BRACKETED_PASTE) {
                crate::backend::push_bounded_output_deque(&mut self.output_buffer.lock(), b"\x1b[201~");
            }
        }

        fn keyboard_string(&mut self, s: &str) {
            crate::backend::push_bounded_output_deque(&mut self.output_buffer.lock(), s.as_bytes());
        }

        fn output_read(&mut self, buf: &mut [u8]) -> usize {
            let mut out = self.output_buffer.lock();
            let len = out.len().min(buf.len());
            if len > 0 {
                let (front, back) = out.as_slices();
                let first = len.min(front.len());
                buf[..first].copy_from_slice(&front[..first]);
                if first < len {
                    buf[first..len].copy_from_slice(&back[..(len - first)]);
                }
                out.drain(..len);
                crate::backend::maybe_shrink_output_deque(&mut out);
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
            let mut term = self.term.write();
            if term.mode().contains(TermMode::ALT_SCREEN) {
                // Do NOT call swap_alt(): alacritty_terminal::Term::swap_alt() clears the
                // alternate screen when re-entering it. Defer primary history clear until
                // exiting ALT_SCREEN so the active alternate screen is never wiped.
                // Preserve alt_exit_detector state in case clear_scrollback() arrived
                // mid-CSI sequence.
                self.pending_clear_scrollback_on_primary
                    .store(true, std::sync::atomic::Ordering::Release);
                self.hidden_cursor = None;
            } else {
                term.grid_mut().clear_history();
                self.pending_clear_scrollback_on_primary
                    .store(false, std::sync::atomic::Ordering::Release);
                self.alt_exit_detector.reset();
            }
            self.prev_scrollback_len.store(0, std::sync::atomic::Ordering::Release);
            self.resized_in_alt_screen.store(false, std::sync::atomic::Ordering::Release);
        }

        fn set_max_scrollback(&mut self, max: usize) {
            self.max_scrollback = max;
            if max == 0 {
                self.clear_scrollback();
            }
        }
    }
}

#[cfg(feature = "backend-alacritty")]
pub use imp::AlacrittyBackend;

#[cfg(not(feature = "backend-alacritty"))]
pub struct AlacrittyBackend {
    rows: u16,
    cols: u16,
}

#[cfg(not(feature = "backend-alacritty"))]
impl AlacrittyBackend {
    pub fn set_event_sender(&mut self, _tx: EventSender) {}
    pub fn is_invalidated(&self) -> bool {
        false
    }
    pub fn clear_invalidated(&mut self) {}
    pub fn set_default_colors(&mut self, _fg: (u8, u8, u8), _bg: (u8, u8, u8)) {}
}

#[cfg(not(feature = "backend-alacritty"))]
impl VtBackend for AlacrittyBackend {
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

#[cfg(all(test, feature = "backend-alacritty"))]
mod tests {
    use super::*;
    use crate::backend::{CellAttrs, Color, UnderlineStyle};
    use crate::event::{EventChannel, TermEvent};

    #[test]
    fn sgr_21_is_a_double_underline_but_not_in_a_color() {
        let mut backend = AlacrittyBackend::new(2, 20).expect("backend");
        backend
            .process_input(b"\x1b[1;021mA\x1b[0;38;5;21mB\x1b[0;48;2;21;21;21;21mC\x1b[0;38:5:21mD")
            .expect("input");
        let cell = |col| backend.get_screen_cell(0, col);
        assert_eq!(cell(0).underline_style, UnderlineStyle::Double);
        assert!(cell(0).attrs.contains(CellAttrs::BOLD));
        assert_eq!((cell(1).fg, cell(1).underline_style), (Color::Indexed(21), UnderlineStyle::None));
        assert_eq!(
            (cell(2).bg, cell(2).underline_style),
            (Color::Rgb(21, 21, 21), UnderlineStyle::Double)
        );
        assert_eq!((cell(3).fg, cell(3).underline_style), (Color::Indexed(21), UnderlineStyle::None));
    }

    #[test]
    fn test_v0154_deferred_clear_scrollback_honored_on_sync_timeout_flush() {
        let mut backend = AlacrittyBackend::new(4, 20).expect("backend");
        let ch = EventChannel::new();
        backend.set_event_sender(ch.sender());

        // 1. Accumulate primary scrollback lines
        for i in 0..10 {
            backend
                .process_input(format!("primary-line-{}\r\n", i).as_bytes())
                .unwrap();
        }
        // Drain initial scrollback events
        let _ = ch.drain();

        // 2. Enter alt screen, start DEC 2026 sync output, buffer alt-screen exit (?1049l)
        //    without ?2026l so ALT_SCREEN remains active while ?1049l sits in sync buffer.
        backend
            .process_input(b"\x1b[?1049h\x1b[?2026h\x1b[?1049l")
            .unwrap();
        assert!(backend.is_alt_screen());

        // 3. Call clear_scrollback() while in alt screen (defers clear)
        backend.clear_scrollback();
        let _ = ch.drain();

        // 4. Wait past alacritty_terminal's 150ms DEC 2026 sync timeout and poll is_invalidated()
        std::thread::sleep(std::time::Duration::from_millis(200));
        let _ = backend.is_invalidated();
        assert!(!backend.is_alt_screen(), "sync timeout flush should have exited alt screen");

        // 5. Verify no cleared primary scrollback lines were resurrected
        let mut resurrected = Vec::new();
        for ev in ch.drain() {
            if let TermEvent::ScrollbackPushBatch(lines) = ev {
                resurrected.extend(lines);
            }
        }
        assert!(
            resurrected.is_empty(),
            "cleared primary scrollback must not be resurrected on sync-timeout flush, got {} lines",
            resurrected.len()
        );
    }

    #[test]
    fn test_v0155_ris_inside_sync_block_does_not_reenable_dec_2026() {
        let mut backend = AlacrittyBackend::new(4, 20).expect("backend");

        // 1. Accumulate primary scrollback, enter alt screen, defer clear_scrollback
        for i in 0..8 {
            backend
                .process_input(format!("old-{}\r\n", i).as_bytes())
                .unwrap();
        }
        backend.process_input(b"\x1b[?1049h").unwrap();
        assert!(backend.is_alt_screen());
        backend.clear_scrollback();

        // 2. Start DEC 2026 sync block, then RIS (\x1bc) followed immediately by primary output
        backend.process_input(b"\x1b[?2026h\x1bcAFTER_RIS").unwrap();
        assert!(!backend.is_alt_screen());

        // 3. Row 0 must immediately show "AFTER_RIS" (not stuck in a re-enabled DEC 2026 sync buffer)
        let rows = backend.get_screen_rows_batch(0, 1);
        let row0: String = rows[0].iter().map(|c| c.chars[0]).collect();
        assert!(
            row0.starts_with("AFTER_RIS"),
            "output after RIS must render immediately without re-enabling DEC 2026, got: {:?}",
            row0
        );
    }

    #[test]
    fn test_v0160_alacritty_zero_max_scrollback_emits_no_scrollback_push() {
        let mut backend = AlacrittyBackend::new(4, 20).expect("backend");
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
