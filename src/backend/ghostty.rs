//! Ghostty VT Backend using the official `ghostty-vt` crate (`libghostty-vt` 1.0 C ABI).

use super::{Cell, CellAttrs, Color, CursorPos, DamageRegion, Modifiers, TermKey, UnderlineStyle, VtBackend};
use crate::event::EventSender;
use anyhow::Result;

#[cfg(feature = "backend-ghostty")]
mod imp {
    use super::*;
    use crate::event::TermEvent;
    use crate::scrollback::ScrollbackLine;
    use anyhow::anyhow;
    use ghostty_vt::key::{Action as KeyAction, Encoder as KeyEncoder, Event as KeyEvent, Key as GhosttyKey, Mods as GhosttyMods};
    use ghostty_vt::render::{CellIterator, Dirty, RenderState, RowIterator};
    use ghostty_vt::screen::{Cell as RawCell, CellContentTag, CellWide, Screen, TrackedGridRef};
    use ghostty_vt::style::{RgbColor, Style, StyleColor, Underline};
    use ghostty_vt::terminal::{ConformanceLevel, DeviceAttributeFeature, DeviceAttributes, Event as GhosttyEvent, Mode, Options as TerminalOptions, Point, PointCoordinate, PointSpace, PrimaryDeviceAttributes, Terminal};
    use parking_lot::Mutex;
    use std::collections::BTreeSet;

    /// Default delta scrollback budget (4 MiB — 60% smaller than 10 MiB default
    /// while safely holding >5,000 lines per 16 KiB chunk without evicting `last_sb_ref`).
    const DEFAULT_MAX_SCROLLBACK_BYTES: usize = 4 * 1024 * 1024;
    /// Chunk size for `vt_write` so bursts are captured before history eviction.
    const INPUT_CHUNK_BYTES: usize = 16384;
    /// Maximum lines emitted when a pinned `last_sb_ref` is evicted by a massive burst.
    const MAX_EVICTION_FALLBACK_LINES: u32 = 256;

    struct GhosttyInner {
        terminal: Terminal,
        render_state: RenderState,
        row_iter: RowIterator,
        cell_iter: CellIterator,
        key_encoder: KeyEncoder,
        rows: u16,
        cols: u16,
        output_buffer: Vec<u8>,
        event_tx: Option<EventSender>,
        dirty_rows: BTreeSet<u16>,
        full_redraw: bool,
        cache_dirty_rows: BTreeSet<u16>,
        cache_full_rebuild: bool,
        is_invalidated: bool,
        cached_rows: Vec<Vec<Cell>>,
        cache_valid: bool,
        last_sb_ref: Option<TrackedGridRef>,
        /// Columns of the lines counted by `prev_sb_len`.
        captured_cols: u16,
        prev_sb_len: usize,
        resized_in_alt_screen: bool,
        pending_clear_scrollback_on_primary: bool,
        /// The last character before the main screen's cursor, how far that is
        /// from it, when the alternate screen was shown, and whether the size
        /// changed since.
        hidden_cursor: Option<(TrackedGridRef, u16, bool)>,
        max_scrollback: usize,
        was_alt_screen: bool,
        title: Option<String>,
        directory: Option<String>,
    }

    /// Ghostty VT backend backed by `libghostty-vt` (`ghostty-vt` crate).
    ///
    /// All access to the underlying `!Send + !Sync` `libghostty-vt` handles is
    /// serialized through `parking_lot::Mutex`.
    pub struct GhosttyBackend {
        inner: Mutex<GhosttyInner>,
    }

    // SAFETY: `GhosttyInner` is exclusively owned behind a `parking_lot::Mutex`,
    // guaranteeing that `libghostty-vt` handles are never accessed concurrently.
    unsafe impl Send for GhosttyBackend {}
    unsafe impl Sync for GhosttyBackend {}

    #[inline]
    fn convert_style_color(c: StyleColor) -> Color {
        match c {
            StyleColor::None => Color::Default,
            StyleColor::Palette(idx) => Color::Indexed(idx.0),
            StyleColor::Rgb(rgb) => Color::Rgb(rgb.r, rgb.g, rgb.b),
        }
    }

    #[inline]
    fn convert_underline(u: Underline) -> UnderlineStyle {
        match u {
            Underline::None => UnderlineStyle::None,
            Underline::Single => UnderlineStyle::Single,
            Underline::Double => UnderlineStyle::Double,
            Underline::Curly => UnderlineStyle::Curly,
            Underline::Dotted => UnderlineStyle::Dotted,
            Underline::Dashed => UnderlineStyle::Dashed,
            _ => UnderlineStyle::Single,
        }
    }

    #[inline]
    fn build_cell_fast(
        raw_cell: RawCell,
        style: Option<Style>,
        graphemes: &[char],
    ) -> Cell {
        let wide = raw_cell.wide().unwrap_or(CellWide::Narrow);
        let (width, is_spacer_head): (u8, bool) = match wide {
            CellWide::Narrow => (1, false),
            CellWide::Wide => (2, false),
            CellWide::SpacerTail => (0, false),
            CellWide::SpacerHead => (1, true),
        };

        let mut chars = ['\0'; 6];
        let mut char_count: u8 = 0;

        // A spacer head is a column left free before a wide character.
        if width > 0 && !is_spacer_head {
            if !graphemes.is_empty() {
                for &ch in graphemes.iter().take(6) {
                    if ch != '\0' {
                        chars[char_count as usize] = ch;
                        char_count += 1;
                    }
                }
            } else if raw_cell.has_text().unwrap_or(false) {
                if let Ok(cp) = raw_cell.codepoint() {
                    if cp != 0 {
                        if let Some(ch) = char::from_u32(cp) {
                            chars[0] = ch;
                            char_count = 1;
                        }
                    }
                }
            }
        }

        let Some(style) = style else {
            let bg = match raw_cell.content_tag().unwrap_or(CellContentTag::Codepoint) {
                CellContentTag::BgColorPalette => raw_cell
                    .bg_color_palette()
                    .map(|p| Color::Indexed(p.0))
                    .unwrap_or(Color::Default),
                CellContentTag::BgColorRgb => raw_cell
                    .bg_color_rgb()
                    .map(|rgb| Color::Rgb(rgb.r, rgb.g, rgb.b))
                    .unwrap_or(Color::Default),
                _ => Color::Default,
            };
            return Cell {
                chars,
                char_count,
                width,
                fg: Color::Default,
                bg,
                attrs: CellAttrs::empty(),
                underline_style: UnderlineStyle::None,
                underline_color: None,
            };
        };

        let fg = convert_style_color(style.fg_color);
        let bg = match style.bg_color {
            StyleColor::None => match raw_cell.content_tag().unwrap_or(CellContentTag::Codepoint) {
                CellContentTag::BgColorPalette => raw_cell
                    .bg_color_palette()
                    .map(|p| Color::Indexed(p.0))
                    .unwrap_or(Color::Default),
                CellContentTag::BgColorRgb => raw_cell
                    .bg_color_rgb()
                    .map(|rgb| Color::Rgb(rgb.r, rgb.g, rgb.b))
                    .unwrap_or(Color::Default),
                _ => Color::Default,
            },
            other => convert_style_color(other),
        };

        let underline_style = convert_underline(style.underline);
        let underline_color = match style.underline_color {
            StyleColor::None => None,
            other => Some(convert_style_color(other)),
        };

        let mut attrs = CellAttrs::empty();
        if style.bold {
            attrs.insert(CellAttrs::BOLD);
        }
        if style.faint {
            attrs.insert(CellAttrs::DIM);
        }
        if style.italic {
            attrs.insert(CellAttrs::ITALIC);
        }
        if underline_style != UnderlineStyle::None {
            attrs.insert(CellAttrs::UNDERLINE);
        }
        if style.blink {
            attrs.insert(CellAttrs::BLINK);
        }
        if style.inverse {
            attrs.insert(CellAttrs::REVERSE);
        }
        if style.strikethrough {
            attrs.insert(CellAttrs::STRIKE);
        }
        if style.overline {
            attrs.insert(CellAttrs::OVERLINE);
        }
        if style.invisible {
            attrs.insert(CellAttrs::CONCEAL);
        }

        Cell {
            chars,
            char_count,
            width,
            fg,
            bg,
            attrs,
            underline_style,
            underline_color,
        }
    }

    #[inline]
    fn build_cell(raw_cell: RawCell, style: Style, graphemes: &[char]) -> Cell {
        build_cell_fast(raw_cell, Some(style), graphemes)
    }

    fn read_history_line(terminal: &Terminal, y: u32, cols: u16) -> Option<ScrollbackLine> {
        let mut cells = Vec::with_capacity(cols as usize);
        let mut wrapped = false;
        let mut grapheme_buf = ['\0'; 32];

        for x in 0..cols {
            let gref = match terminal.grid_ref(Point::History(PointCoordinate { x, y })) {
                Ok(g) => g,
                Err(_) => return None,
            };
            if x == 0 {
                wrapped = gref.row().and_then(|r| r.is_wrapped()).unwrap_or(false);
            }
            let raw_cell = gref.cell().ok()?;
            let style = gref.style().unwrap_or_default();
            let g_len = gref
                .graphemes(&mut grapheme_buf)
                .unwrap_or(0)
                .min(grapheme_buf.len());
            cells.push(build_cell(raw_cell, style, &grapheme_buf[..g_len]));
        }

        Some(ScrollbackLine { cells, wrapped })
    }

    fn map_mods(mods: Modifiers) -> GhosttyMods {
        let mut out = GhosttyMods::empty();
        if mods.contains(Modifiers::SHIFT) {
            out |= GhosttyMods::SHIFT;
        }
        if mods.contains(Modifiers::ALT) {
            out |= GhosttyMods::ALT;
        }
        if mods.contains(Modifiers::CTRL) {
            out |= GhosttyMods::CTRL;
        }
        out
    }

    fn map_key(key: TermKey) -> Option<GhosttyKey> {
        Some(match key {
            TermKey::Enter => GhosttyKey::Enter,
            TermKey::Tab => GhosttyKey::Tab,
            TermKey::Backspace => GhosttyKey::Backspace,
            TermKey::Escape => GhosttyKey::Escape,
            TermKey::Up => GhosttyKey::ArrowUp,
            TermKey::Down => GhosttyKey::ArrowDown,
            TermKey::Left => GhosttyKey::ArrowLeft,
            TermKey::Right => GhosttyKey::ArrowRight,
            TermKey::Insert => GhosttyKey::Insert,
            TermKey::Delete => GhosttyKey::Delete,
            TermKey::Home => GhosttyKey::Home,
            TermKey::End => GhosttyKey::End,
            TermKey::PageUp => GhosttyKey::PageUp,
            TermKey::PageDown => GhosttyKey::PageDown,
            TermKey::Function(1) => GhosttyKey::F1,
            TermKey::Function(2) => GhosttyKey::F2,
            TermKey::Function(3) => GhosttyKey::F3,
            TermKey::Function(4) => GhosttyKey::F4,
            TermKey::Function(5) => GhosttyKey::F5,
            TermKey::Function(6) => GhosttyKey::F6,
            TermKey::Function(7) => GhosttyKey::F7,
            TermKey::Function(8) => GhosttyKey::F8,
            TermKey::Function(9) => GhosttyKey::F9,
            TermKey::Function(10) => GhosttyKey::F10,
            TermKey::Function(11) => GhosttyKey::F11,
            TermKey::Function(12) => GhosttyKey::F12,
            TermKey::Function(_) => return None,
            TermKey::Keypad(0) => GhosttyKey::Numpad0,
            TermKey::Keypad(1) => GhosttyKey::Numpad1,
            TermKey::Keypad(2) => GhosttyKey::Numpad2,
            TermKey::Keypad(3) => GhosttyKey::Numpad3,
            TermKey::Keypad(4) => GhosttyKey::Numpad4,
            TermKey::Keypad(5) => GhosttyKey::Numpad5,
            TermKey::Keypad(6) => GhosttyKey::Numpad6,
            TermKey::Keypad(7) => GhosttyKey::Numpad7,
            TermKey::Keypad(8) => GhosttyKey::Numpad8,
            TermKey::Keypad(9) => GhosttyKey::Numpad9,
            TermKey::Keypad(_) => return None,
            TermKey::KeypadMult => GhosttyKey::NumpadMultiply,
            TermKey::KeypadPlus => GhosttyKey::NumpadAdd,
            TermKey::KeypadComma => GhosttyKey::NumpadComma,
            TermKey::KeypadMinus => GhosttyKey::NumpadSubtract,
            TermKey::KeypadPeriod => GhosttyKey::NumpadDecimal,
            TermKey::KeypadDivide => GhosttyKey::NumpadDivide,
            TermKey::KeypadEnter => GhosttyKey::NumpadEnter,
            TermKey::KeypadEqual => GhosttyKey::NumpadEqual,
        })
    }

    fn vt_write_without_del(terminal: &mut Terminal, mut slice: &[u8]) {
        // The library shows DEL, which is no character.
        while let Some(i) = memchr::memchr(0x7F, slice) {
            terminal.vt_write(&slice[..i]);
            slice = &slice[i + 1..];
        }
        terminal.vt_write(slice);
    }

    impl GhosttyInner {
        fn flush_pending_clear_scrollback(&mut self) {
            if self.pending_clear_scrollback_on_primary
                && !matches!(self.terminal.active_screen(), Ok(Screen::Alternate))
            {
                self.terminal.vt_write(b"\x1b[3J");
                self.pending_clear_scrollback_on_primary = false;
                self.last_sb_ref = None;
                self.prev_sb_len = 0;
                self.captured_cols = self.cols;
                self.resized_in_alt_screen = false;
            }
        }

        fn capture_scrollback(&mut self) {
            let is_alt = matches!(self.terminal.active_screen(), Ok(Screen::Alternate));
            if is_alt {
                return;
            }
            self.flush_pending_clear_scrollback();

            let sb_len = self.terminal.scrollback_rows().unwrap_or(0);
            let was_resized_in_alt = self.resized_in_alt_screen;
            self.resized_in_alt_screen = false;
            // A new width reflows the history: replace the lines sent before.
            if std::mem::replace(&mut self.captured_cols, self.cols) != self.cols {
                let sent = std::mem::take(&mut self.prev_sb_len);
                self.last_sb_ref = None;
                if let (Some(tx), true) = (&self.event_tx, self.max_scrollback > 0 && sent > 0) {
                    let _ = tx.send(TermEvent::ScrollbackPop(sent));
                }
            }
            if sb_len == 0 {
                let pinned_moved_to_active = self
                    .last_sb_ref
                    .as_ref()
                    .is_some_and(|tracked| matches!(tracked.point(PointSpace::Active), Ok(Some(_))));
                let had_ref = self.last_sb_ref.take().is_some();
                let prev = self.prev_sb_len;
                self.prev_sb_len = 0;
                if self.max_scrollback == 0 {
                    return;
                }
                if (was_resized_in_alt || pinned_moved_to_active) && prev > 0 {
                    if let Some(ref tx) = self.event_tx {
                        let _ = tx.send(TermEvent::ScrollbackPop(prev));
                    }
                } else if had_ref {
                    if let Some(ref tx) = self.event_tx {
                        let _ = tx.send(TermEvent::ScrollbackClear);
                    }
                }
                return;
            }

            if self.max_scrollback == 0 {
                self.prev_sb_len = sb_len;
                self.last_sb_ref = self
                    .terminal
                    .track_grid_ref(Point::History(PointCoordinate {
                        x: 0,
                        y: (sb_len - 1) as u32,
                    }))
                    .ok();
                return;
            }

            let pinned_moved_to_active = self
                .last_sb_ref
                .as_ref()
                .is_some_and(|tracked| matches!(tracked.point(PointSpace::Active), Ok(Some(_))));
            if (was_resized_in_alt || pinned_moved_to_active) && sb_len < self.prev_sb_len {
                let popped = self.prev_sb_len - sb_len;
                if let Some(ref tx) = self.event_tx {
                    let _ = tx.send(TermEvent::ScrollbackPop(popped));
                }
                self.prev_sb_len = sb_len;
                self.last_sb_ref = self
                    .terminal
                    .track_grid_ref(Point::History(PointCoordinate {
                        x: 0,
                        y: (sb_len - 1) as u32,
                    }))
                    .ok();
                return;
            }

            let end_y = sb_len as u32;
            let start_y: u32 = match &self.last_sb_ref {
                Some(tracked) => match tracked.point(PointSpace::History) {
                    Ok(Some(coord)) => coord.y.saturating_add(1),
                    // Pinned line was evicted during a massive burst: cap fallback window
                    // instead of re-emitting the entire Ghostty history as duplicates.
                    _ => end_y.saturating_sub(MAX_EVICTION_FALLBACK_LINES),
                },
                None => 0,
            };

            if start_y < end_y {
                if let Some(ref tx) = self.event_tx {
                    let mut batch = Vec::with_capacity((end_y - start_y) as usize);
                    for y in start_y..end_y {
                        if let Some(line) = read_history_line(&self.terminal, y, self.cols) {
                            batch.push(line);
                        }
                    }
                    if !batch.is_empty() {
                        if batch.len() == 1 {
                            let _ = tx.send(TermEvent::ScrollbackPush(batch.into_iter().next().unwrap()));
                        } else {
                            let _ = tx.send(TermEvent::ScrollbackPushBatch(batch));
                        }
                    }
                }
            }

            // Pin to the newest scrollback row so future captures remain exact even after eviction.
            self.prev_sb_len = sb_len;
            self.last_sb_ref = self
                .terminal
                .track_grid_ref(Point::History(PointCoordinate { x: 0, y: end_y - 1 }))
                .ok();
        }

        fn update_damage_from_render_state(&mut self) {
            let GhosttyInner {
                ref terminal,
                ref mut render_state,
                ref mut row_iter,
                ref mut dirty_rows,
                ref mut full_redraw,
                ref mut cache_dirty_rows,
                ref mut cache_full_rebuild,
                ref mut is_invalidated,
                rows,
                ..
            } = *self;

            if let Ok(snapshot) = render_state.update(terminal) {
                match snapshot.dirty().unwrap_or(Dirty::Full) {
                    Dirty::Clean => {}
                    Dirty::Full => {
                        *full_redraw = true;
                        *cache_full_rebuild = true;
                        *is_invalidated = true;
                        for r in 0..rows {
                            dirty_rows.insert(r);
                            cache_dirty_rows.insert(r);
                        }
                    }
                    Dirty::Partial => {
                        *is_invalidated = true;
                        if let Ok(mut rows_view) = row_iter.update(&snapshot) {
                            while let Some((y, _row)) = rows_view.next_dirty() {
                                if y < rows {
                                    dirty_rows.insert(y);
                                    cache_dirty_rows.insert(y);
                                }
                            }
                        }
                    }
                }
                let _ = snapshot.clean();
            } else {
                *full_redraw = true;
                *cache_full_rebuild = true;
                *is_invalidated = true;
            }
        }
    }

    impl GhosttyBackend {
        pub fn set_event_sender(&self, tx: EventSender) {
            self.inner.lock().event_tx = Some(tx);
        }

        pub fn is_invalidated(&self) -> bool {
            self.inner.lock().is_invalidated
        }

        pub fn clear_invalidated(&self) {
            self.inner.lock().is_invalidated = false;
        }

        pub fn set_default_colors(&mut self, fg: (u8, u8, u8), bg: (u8, u8, u8)) {
            let mut inner = self.inner.lock();
            let _ = inner.terminal.set_default_fg_color(Some(RgbColor {
                r: fg.0,
                g: fg.1,
                b: fg.2,
            }));
            let _ = inner.terminal.set_default_bg_color(Some(RgbColor {
                r: bg.0,
                g: bg.1,
                b: bg.2,
            }));
        }
    }

    impl VtBackend for GhosttyBackend {
        fn new(rows: u16, cols: u16) -> Result<Self> {
            let safe_rows = rows.max(1);
            let safe_cols = cols.max(1);
            let mut terminal = Terminal::new(TerminalOptions {
                cols: safe_cols,
                rows: safe_rows,
                max_scrollback: DEFAULT_MAX_SCROLLBACK_BYTES,
            })
            .map_err(|e| anyhow!("Failed to create ghostty-vt terminal: {:?}", e))?;
            // Those of ghostty, and sixel, which the interceptor shows.
            terminal.set_device_attributes(Some(DeviceAttributes {
                primary: PrimaryDeviceAttributes::new(
                    ConformanceLevel::LEVEL_2,
                    &[DeviceAttributeFeature::SIXEL, DeviceAttributeFeature::ANSI_COLOR],
                ),
                ..DeviceAttributes::default()
            }));

            let render_state = RenderState::new()
                .map_err(|e| anyhow!("Failed to create ghostty-vt render state: {:?}", e))?;
            let row_iter = RowIterator::new()
                .map_err(|e| anyhow!("Failed to create ghostty-vt row iterator: {:?}", e))?;
            let cell_iter = CellIterator::new()
                .map_err(|e| anyhow!("Failed to create ghostty-vt cell iterator: {:?}", e))?;
            let key_encoder = KeyEncoder::new()
                .map_err(|e| anyhow!("Failed to create ghostty-vt key encoder: {:?}", e))?;

            Ok(Self {
                inner: Mutex::new(GhosttyInner {
                    terminal,
                    render_state,
                    row_iter,
                    cell_iter,
                    key_encoder,
                    rows: safe_rows,
                    cols: safe_cols,
                    output_buffer: Vec::new(),
                    event_tx: None,
                    dirty_rows: BTreeSet::new(),
                    full_redraw: true,
                    cache_dirty_rows: BTreeSet::new(),
                    cache_full_rebuild: true,
                    is_invalidated: true,
                    cached_rows: Vec::new(),
                    cache_valid: false,
                    last_sb_ref: None,
                    captured_cols: safe_cols,
                    prev_sb_len: 0,
                    resized_in_alt_screen: false,
                    pending_clear_scrollback_on_primary: false,
                    hidden_cursor: None,
                    max_scrollback: 1000,
                    was_alt_screen: false,
                    title: None,
                    directory: None,
                }),
            })
        }

        fn process_input(&mut self, data: &[u8]) -> Result<()> {
            let mut inner = self.inner.lock();
            inner.flush_pending_clear_scrollback();
            let mut offset = 0;
            while offset < data.len() {
                let mut end = (offset + INPUT_CHUNK_BYTES).min(data.len());
                if inner.pending_clear_scrollback_on_primary
                    && matches!(inner.terminal.active_screen(), Ok(Screen::Alternate))
                {
                    // Stop right after `l` (CSI ? 1049/1047/47 l), `c` (ESC c), or `r`
                    // (XTRESTORE CSI ? 1049/1047/47 r) so a deferred CSI 3 J clears
                    // primary history before new primary output scrolls.
                    if let Some(pos) = memchr::memchr3(b'l', b'c', b'r', &data[offset..end]) {
                        end = offset + pos + 1;
                    }
                }
                vt_write_without_del(&mut inner.terminal, &data[offset..end]);
                offset = end;

                // Drain terminal events (PTY query responses, title, pwd, bell).
                let events: Vec<GhosttyEvent> = inner.terminal.events().collect();
                for ev in events {
                    match ev {
                        GhosttyEvent::PtyWrite(bytes) => {
                            crate::backend::push_bounded_output_vec(&mut inner.output_buffer, &bytes);
                        }
                        GhosttyEvent::TitleChanged(t) => {
                            inner.title = if t.is_empty() { None } else { Some(t.clone()) };
                            if let Some(ref tx) = inner.event_tx {
                                let _ = tx.send(TermEvent::TitleChanged(t));
                            }
                        }
                        GhosttyEvent::PwdChanged(d) => {
                            inner.directory = if d.is_empty() { None } else { Some(d.clone()) };
                            if let Some(ref tx) = inner.event_tx {
                                let _ = tx.send(TermEvent::DirectoryChanged(d));
                            }
                        }
                        GhosttyEvent::Bell => {
                            if let Some(ref tx) = inner.event_tx {
                                let _ = tx.send(TermEvent::Bell);
                            }
                        }
                        _ => {}
                    }
                }

                // Detect alt-screen transition.
                let is_alt = matches!(inner.terminal.active_screen(), Ok(Screen::Alternate));
                if is_alt != inner.was_alt_screen {
                    inner.was_alt_screen = is_alt;
                    inner.full_redraw = true;
                    inner.cache_full_rebuild = true;
                    inner.is_invalidated = true;
                    if let Some(ref tx) = inner.event_tx {
                        let _ = tx.send(TermEvent::AltScreenChanged(is_alt));
                    }
                }

                if !is_alt {
                    inner.flush_pending_clear_scrollback();
                }

                // Capture newly scrolled lines per chunk (primary screen only).
                inner.capture_scrollback();
            }

            // Union dirty rows into accumulated damage.
            inner.update_damage_from_render_state();
            inner.cache_valid = false;
            inner.is_invalidated = true;

            Ok(())
        }

        fn get_screen_cell(&self, row: u16, col: u16) -> Cell {
            let inner = self.inner.lock();
            if row >= inner.rows || col >= inner.cols {
                return Cell::new(' ');
            }
            let gref = match inner.terminal.grid_ref(Point::Active(PointCoordinate {
                x: col,
                y: row as u32,
            })) {
                Ok(g) => g,
                Err(_) => return Cell::new(' '),
            };
            let raw_cell = match gref.cell() {
                Ok(c) => c,
                Err(_) => return Cell::new(' '),
            };
            let style = if raw_cell.has_styling().unwrap_or(false) {
                gref.style().ok()
            } else {
                None
            };
            let mut grapheme_buf = ['\0'; 32];
            let g_len = if matches!(raw_cell.content_tag(), Ok(CellContentTag::CodepointGrapheme)) {
                gref.graphemes(&mut grapheme_buf)
                    .unwrap_or(0)
                    .min(grapheme_buf.len())
            } else {
                0
            };
            build_cell_fast(raw_cell, style, &grapheme_buf[..g_len])
        }

        fn screen_switching(&mut self) {
            let row = self.get_cursor().row;
            let line = self.get_screen_line(row);
            let mut inner = self.inner.lock();
            if matches!(inner.terminal.active_screen(), Ok(Screen::Alternate)) {
                return;
            }
            let pending = inner.terminal.is_cursor_pending_wrap().unwrap_or(false);
            let col = inner.terminal.cursor_x().unwrap_or(0) + u16::from(pending);
            // Only cells with text move along when it is wrapped again.
            let character = line
                .iter()
                .take(col.into())
                .rposition(|cell| cell.char_count > 0)
                .unwrap_or(0) as u16;
            let point = Point::Active(PointCoordinate {
                x: character,
                y: row.into(),
            });
            inner.hidden_cursor = inner
                .terminal
                .track_grid_ref(point)
                .ok()
                .map(|cell| (cell, col - character, false));
        }

        fn screen_switched(&mut self) {
            let mut inner = self.inner.lock();
            if matches!(inner.terminal.active_screen(), Ok(Screen::Alternate)) {
                return;
            }
            let Some((character, distance, true)) = inner.hidden_cursor.take() else {
                return;
            };
            let Ok(Some(PointCoordinate { mut x, mut y })) = character.point(PointSpace::Active)
            else {
                return;
            };
            let is_free = |x, y| {
                let cell = inner.terminal.grid_ref(Point::Active(PointCoordinate { x, y }));
                let wide = cell.and_then(|cell| cell.cell()).and_then(|cell| cell.wide());
                matches!(wide, Ok(CellWide::SpacerHead))
            };
            if is_free(x, y) {
                // The wide character did not fit there and went to the next row.
                (x, y) = (0, y + 1);
            }
            let to = |col: u16| format!("\x1b[{};{}H", y + 1, col + 1);
            let col = x + distance;
            let mut sequence = to(col.min(inner.cols - 1));
            if col == inner.cols {
                drop(inner);
                // Only writing the last character makes the next one wrap.
                let cell = self.get_screen_cell(y as u16, x);
                sequence = to(x);
                sequence.extend(&cell.chars[..cell.char_count as usize]);
                inner = self.inner.lock();
            }
            inner.terminal.vt_write(sequence.as_bytes());
        }

        fn row_links(&self, row: u16) -> Vec<u16> {
            let inner = self.inner.lock();
            let link = |x| {
                let point = Point::Active(PointCoordinate { x, y: row as u32 });
                let cell = inner.terminal.grid_ref(point).ok()?;
                let mut uri = [0; 32];
                let len = cell.hyperlink_uri(&mut uri).ok()?;
                std::str::from_utf8(uri.get(..len)?).ok().map(crate::backend::link_number)
            };
            (0..inner.cols).map(|x| link(x).unwrap_or(0)).collect()
        }

        fn is_row_wrapped(&self, row: u16) -> bool {
            let inner = self.inner.lock();
            if row + 1 >= inner.rows {
                return false;
            }
            let point = Point::Active(PointCoordinate { x: 0, y: row as u32 });
            inner
                .terminal
                .grid_ref(point)
                .and_then(|gref| gref.row())
                .and_then(|r| r.is_wrapped())
                .unwrap_or(false)
        }

        fn get_screen_line(&self, row: u16) -> Vec<Cell> {
            let inner = self.inner.lock();
            let cols = inner.cols;
            if row >= inner.rows || cols == 0 {
                return vec![Cell::new(' '); cols as usize];
            }
            let mut cells = Vec::with_capacity(cols as usize);
            let mut grapheme_buf = ['\0'; 32];
            for col in 0..cols {
                if let Ok(gref) = inner.terminal.grid_ref(Point::Active(PointCoordinate {
                    x: col,
                    y: row as u32,
                })) {
                    if let Ok(raw_cell) = gref.cell() {
                        let style = gref.style().unwrap_or_default();
                        let g_len = gref
                            .graphemes(&mut grapheme_buf)
                            .unwrap_or(0)
                            .min(grapheme_buf.len());
                        cells.push(build_cell(raw_cell, style, &grapheme_buf[..g_len]));
                        continue;
                    }
                }
                cells.push(Cell::new(' '));
            }
            cells
        }

        fn get_screen_rows_batch(&self, start_row: u16, end_row: u16) -> Vec<Vec<Cell>> {
            let mut inner = self.inner.lock();
            let rows = inner.rows;
            let cols = inner.cols;
            let clamped_start = start_row.min(rows);
            let clamped_end = end_row.min(rows);
            if clamped_start >= clamped_end || cols == 0 {
                return Vec::new();
            }

            // Fast path: if no input/resize occurred since last sync, return cached rows
            // with ZERO C FFI calls!
            if inner.cache_valid && inner.cached_rows.len() == rows as usize {
                return inner.cached_rows[clamped_start as usize..clamped_end as usize].to_vec();
            }

            // Reuse cached RenderState + RowIterator + CellIterator with row/cell fast paths.
            let GhosttyInner {
                ref terminal,
                ref mut render_state,
                ref mut row_iter,
                ref mut cell_iter,
                ref mut cached_rows,
                ref mut cache_valid,
                ref dirty_rows,
                full_redraw,
                ref mut cache_dirty_rows,
                ref mut cache_full_rebuild,
                ..
            } = *inner;

            if let Ok(snapshot) = render_state.update(terminal) {
                let full_rebuild = full_redraw
                    || *cache_full_rebuild
                    || cached_rows.len() != rows as usize;
                if full_rebuild {
                    cached_rows.resize_with(rows as usize, || vec![Cell::new(' '); cols as usize]);
                }

                if let Ok(mut rows_view) = row_iter.update(&snapshot) {
                    let mut grapheme_buf = ['\0'; 32];
                    let mut current_row: u16 = 0;
                    let mut snapshot_failed = false;

                    while let Some(row) = rows_view.next() {
                        if current_row >= rows {
                            break;
                        }
                        let row_needs_read = full_rebuild
                            || dirty_rows.contains(&current_row)
                            || cache_dirty_rows.contains(&current_row)
                            || row.dirty().unwrap_or(false);
                        if row_needs_read {
                            let raw_row = row.raw_row().ok();
                            let row_styled = raw_row
                                .and_then(|r| r.is_styled().ok())
                                .unwrap_or(true);
                            let row_has_graphemes = raw_row
                                .and_then(|r| r.has_grapheme_cluster().ok())
                                .unwrap_or(true);

                            let mut row_cells = Vec::with_capacity(cols as usize);
                            if let Ok(mut cells_view) = cell_iter.update(row) {
                                while let Some(cell_handle) = cells_view.next() {
                                    if let Ok(raw_cell) = cell_handle.raw_cell() {
                                        let style = if row_styled
                                            && raw_cell.has_styling().unwrap_or(false)
                                        {
                                            cell_handle.style().ok()
                                        } else {
                                            None
                                        };
                                        let g_len = if row_has_graphemes
                                            && matches!(
                                                raw_cell.content_tag(),
                                                Ok(CellContentTag::CodepointGrapheme)
                                            ) {
                                            let n = cell_handle
                                                .graphemes_len()
                                                .unwrap_or(0)
                                                .min(grapheme_buf.len());
                                            if n > 0
                                                && cell_handle
                                                    .graphemes_buf(&mut grapheme_buf[..n])
                                                    .is_ok()
                                            {
                                                n
                                            } else {
                                                0
                                            }
                                        } else {
                                            0
                                        };
                                        row_cells.push(build_cell_fast(
                                            raw_cell,
                                            style,
                                            &grapheme_buf[..g_len],
                                        ));
                                    } else {
                                        row_cells.push(Cell::new(' '));
                                    }
                                }
                            } else {
                                snapshot_failed = true;
                                break;
                            }
                            while row_cells.len() < cols as usize {
                                row_cells.push(Cell::new(' '));
                            }
                            row_cells.truncate(cols as usize);
                            cached_rows[current_row as usize] = row_cells;
                        }
                        current_row = current_row.saturating_add(1);
                    }
                    if !snapshot_failed {
                        let _ = snapshot.clean();
                        cache_dirty_rows.clear();
                        *cache_full_rebuild = false;
                        *cache_valid = true;
                        return cached_rows[clamped_start as usize..clamped_end as usize].to_vec();
                    }
                    // Discard partial snapshot and fall through to GridRef fallback.
                    *cache_valid = false;
                    *cache_full_rebuild = true;
                }
            }

            // Fallback to GridRef per-cell read.
            let mut result = Vec::with_capacity((clamped_end - clamped_start) as usize);
            let mut grapheme_buf = ['\0'; 32];
            for row in clamped_start..clamped_end {
                let mut row_cells = Vec::with_capacity(cols as usize);
                for col in 0..cols {
                    if let Ok(gref) = terminal.grid_ref(Point::Active(PointCoordinate {
                        x: col,
                        y: row as u32,
                    })) {
                        if let Ok(raw_cell) = gref.cell() {
                            let style = gref.style().unwrap_or_default();
                            let g_len = gref
                                .graphemes(&mut grapheme_buf)
                                .unwrap_or(0)
                                .min(grapheme_buf.len());
                            row_cells.push(build_cell(raw_cell, style, &grapheme_buf[..g_len]));
                            continue;
                        }
                    }
                    row_cells.push(Cell::new(' '));
                }
                result.push(row_cells);
            }
            result
        }

        fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
            let safe_rows = rows.max(1);
            let safe_cols = cols.max(1);
            let mut inner = self.inner.lock();
            let is_alt = matches!(inner.terminal.active_screen(), Ok(Screen::Alternate));
            if !is_alt {
                inner.flush_pending_clear_scrollback();
            }
            let sb_before = if is_alt {
                0
            } else {
                inner.terminal.scrollback_rows().unwrap_or(0)
            };
            inner
                .terminal
                .resize(safe_cols, safe_rows, 0, 0)
                .map_err(|e| anyhow!("ghostty-vt resize failed: {:?}", e))?;
            if is_alt && inner.cols != safe_cols {
                // The history has other rows now, also if this width comes back.
                inner.captured_cols = 0;
            }
            inner.rows = safe_rows;
            inner.cols = safe_cols;
            inner.cached_rows.clear();
            inner.cache_valid = false;
            inner.full_redraw = true;
            inner.cache_full_rebuild = true;
            inner.is_invalidated = true;
            inner.dirty_rows.clear();
            for r in 0..safe_rows {
                inner.dirty_rows.insert(r);
            }

            // Synchronize shared scrollback after resize:
            // - If growing pulled history back onto the visible screen, emit ScrollbackPop
            //   for the restored lines and re-pin last_sb_ref so remaining history isn't duplicated.
            // - Otherwise capture any lines pushed into scrollback by shrinking/reflow.
            if is_alt {
                inner.resized_in_alt_screen = true;
                if let Some((_, _, is_resized)) = &mut inner.hidden_cursor {
                    *is_resized = true;
                }
            } else {
                let sb_after = inner.terminal.scrollback_rows().unwrap_or(0);
                if inner.captured_cols == safe_cols && sb_before > sb_after {
                    if inner.max_scrollback > 0 {
                        if let Some(ref tx) = inner.event_tx {
                            let _ = tx.send(TermEvent::ScrollbackPop(sb_before - sb_after));
                        }
                    }
                } else {
                    inner.capture_scrollback();
                }
                let sb_len = inner.terminal.scrollback_rows().unwrap_or(0);
                inner.prev_sb_len = sb_len;
                inner.last_sb_ref = if sb_len > 0 {
                    inner
                        .terminal
                        .track_grid_ref(Point::History(PointCoordinate {
                            x: 0,
                            y: (sb_len - 1) as u32,
                        }))
                        .ok()
                } else {
                    None
                };
            }

            Ok(())
        }

        fn get_cursor(&self) -> CursorPos {
            let inner = self.inner.lock();
            let row = inner
                .terminal
                .cursor_y()
                .unwrap_or(0)
                .min(inner.rows.saturating_sub(1));
            let col = inner
                .terminal
                .cursor_x()
                .unwrap_or(0)
                .min(inner.cols.saturating_sub(1));
            CursorPos { row, col }
        }

        fn is_screen_eol(&self, row: u16, col: u16) -> bool {
            let inner = self.inner.lock();
            if row >= inner.rows || col >= inner.cols {
                return true;
            }
            for c in col..inner.cols {
                if let Ok(gref) = inner.terminal.grid_ref(Point::Active(PointCoordinate {
                    x: c,
                    y: row as u32,
                })) {
                    if let Ok(cell) = gref.cell() {
                        if cell.has_text().unwrap_or(false) {
                            let cp = cell.codepoint().unwrap_or(0);
                            if cp != 0 && cp != b' ' as u32 {
                                return false;
                            }
                        }
                        if matches!(
                            cell.content_tag(),
                            Ok(CellContentTag::BgColorPalette | CellContentTag::BgColorRgb)
                        ) {
                            return false;
                        }
                        if cell.has_styling().unwrap_or(false) {
                            if let Ok(style) = gref.style() {
                                if !matches!(style.bg_color, StyleColor::None)
                                    || style.inverse
                                    || style.strikethrough
                                    || style.overline
                                    || !matches!(style.underline, Underline::None)
                                {
                                    return false;
                                }
                            }
                        }
                    }
                }
            }
            true
        }

        fn is_alt_screen(&self) -> bool {
            let inner = self.inner.lock();
            matches!(inner.terminal.active_screen(), Ok(Screen::Alternate))
        }

        fn get_title(&self) -> Option<String> {
            let inner = self.inner.lock();
            if let Ok(t) = inner.terminal.title() {
                if !t.is_empty() {
                    return Some(t.to_string());
                }
            }
            inner.title.clone()
        }

        fn get_directory(&self) -> Option<String> {
            let inner = self.inner.lock();
            if let Ok(d) = inner.terminal.pwd() {
                if !d.is_empty() {
                    return Some(d.to_string());
                }
            }
            inner.directory.clone()
        }

        fn get_damage(&self) -> DamageRegion {
            let inner = self.inner.lock();
            if inner.full_redraw {
                return DamageRegion {
                    start_row: 0,
                    end_row: inner.rows,
                    is_full_redraw: true,
                };
            }
            if let (Some(&first), Some(&last)) =
                (inner.dirty_rows.iter().next(), inner.dirty_rows.iter().next_back())
            {
                DamageRegion {
                    start_row: first,
                    end_row: (last + 1).min(inner.rows),
                    is_full_redraw: inner.dirty_rows.len() >= inner.rows as usize,
                }
            } else {
                DamageRegion::default()
            }
        }

        fn get_damaged_regions(&self) -> Vec<DamageRegion> {
            let damage = self.get_damage();
            if damage.is_full_redraw {
                return vec![damage];
            }
            DamageRegion::from_rows(self.inner.lock().dirty_rows.iter().copied())
        }

        fn clear_damage(&mut self) {
            let mut inner = self.inner.lock();
            inner.dirty_rows.clear();
            inner.full_redraw = false;
            inner.is_invalidated = false;
        }

        fn clear_scrollback(&mut self) {
            let mut inner = self.inner.lock();
            if matches!(inner.terminal.active_screen(), Ok(Screen::Alternate)) {
                inner.pending_clear_scrollback_on_primary = true;
            } else {
                inner.terminal.vt_write(b"\x1b[3J");
                inner.pending_clear_scrollback_on_primary = false;
            }
            inner.last_sb_ref = None;
            inner.prev_sb_len = 0;
            inner.resized_in_alt_screen = false;
        }

        fn set_max_scrollback(&mut self, max: usize) {
            let mut inner = self.inner.lock();
            inner.max_scrollback = max;
            if max == 0 {
                if matches!(inner.terminal.active_screen(), Ok(Screen::Alternate)) {
                    inner.pending_clear_scrollback_on_primary = true;
                } else {
                    inner.terminal.vt_write(b"\x1b[3J");
                    inner.pending_clear_scrollback_on_primary = false;
                }
                inner.last_sb_ref = None;
                inner.prev_sb_len = 0;
                inner.resized_in_alt_screen = false;
            }
        }

        fn keyboard_unichar(&mut self, c: char, mods: Modifiers) {
            let mut inner = self.inner.lock();
            if mods.contains(Modifiers::CTRL) {
                let ctrl_byte = match c {
                    '@' | ' ' => Some(0x00),
                    'a'..='z' => Some((c as u8) - b'a' + 1),
                    'A'..='Z' => Some((c as u8) - b'A' + 1),
                    '[' => Some(0x1b),
                    '\\' => Some(0x1c),
                    ']' => Some(0x1d),
                    '^' => Some(0x1e),
                    '_' | '/' => Some(0x1f),
                    '?' => Some(0x7f),
                    _ => None,
                };
                if let Some(b) = ctrl_byte {
                    if mods.contains(Modifiers::ALT) {
                        crate::backend::push_bounded_output_vec(&mut inner.output_buffer, &[0x1b, b]);
                    } else {
                        crate::backend::push_bounded_output_vec(&mut inner.output_buffer, &[b]);
                    }
                    return;
                }
            }

            if mods.contains(Modifiers::ALT) {
                crate::backend::push_bounded_output_vec(&mut inner.output_buffer, &[0x1b]);
            }
            let mut buf = [0u8; 4];
            let s = c.encode_utf8(&mut buf);
            crate::backend::push_bounded_output_vec(&mut inner.output_buffer, s.as_bytes());
        }

        fn keyboard_key(&mut self, key: TermKey, mods: Modifiers) {
            let mut inner = self.inner.lock();
            let Some(gkey) = map_key(key) else {
                return;
            };
            let GhosttyInner {
                ref terminal,
                ref mut key_encoder,
                ref mut output_buffer,
                ..
            } = *inner;

            key_encoder.set_options_from_terminal(terminal);
            if let Ok(mut event) = KeyEvent::new() {
                event
                    .set_action(KeyAction::Press)
                    .set_key(gkey)
                    .set_mods(map_mods(mods));
                let mut encoded = Vec::with_capacity(16);
                let _ = key_encoder.encode_to_vec(&event, &mut encoded);
                crate::backend::push_bounded_output_vec(output_buffer, &encoded);
            }
        }

        fn keyboard_start_paste(&mut self) {
            let mut inner = self.inner.lock();
            if inner.terminal.mode(Mode::BRACKETED_PASTE).unwrap_or(false) {
                crate::backend::push_bounded_output_vec(&mut inner.output_buffer, b"\x1b[200~");
            }
        }

        fn keyboard_end_paste(&mut self) {
            let mut inner = self.inner.lock();
            if inner.terminal.mode(Mode::BRACKETED_PASTE).unwrap_or(false) {
                crate::backend::push_bounded_output_vec(&mut inner.output_buffer, b"\x1b[201~");
            }
        }

        fn output_read(&mut self, buf: &mut [u8]) -> usize {
            let mut inner = self.inner.lock();
            let len = inner.output_buffer.len().min(buf.len());
            if len > 0 {
                buf[..len].copy_from_slice(&inner.output_buffer[..len]);
                inner.output_buffer.drain(..len);
                crate::backend::maybe_shrink_output_vec(&mut inner.output_buffer);
            }
            len
        }

        fn get_rows(&self) -> u16 {
            self.inner.lock().rows
        }

        fn get_cols(&self) -> u16 {
            self.inner.lock().cols
        }
    }
}

#[cfg(feature = "backend-ghostty")]
pub use imp::GhosttyBackend;

#[cfg(not(feature = "backend-ghostty"))]
pub struct GhosttyBackend {
    rows: u16,
    cols: u16,
}

#[cfg(not(feature = "backend-ghostty"))]
impl GhosttyBackend {
    pub fn set_event_sender(&self, _tx: EventSender) {}
    pub fn is_invalidated(&self) -> bool {
        false
    }
    pub fn clear_invalidated(&self) {}
    pub fn set_default_colors(&mut self, _fg: (u8, u8, u8), _bg: (u8, u8, u8)) {}
}

#[cfg(not(feature = "backend-ghostty"))]
impl VtBackend for GhosttyBackend {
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
    fn keyboard_unichar(&mut self, _c: char, _mods: Modifiers) {}
    fn keyboard_key(&mut self, _key: TermKey, _mods: Modifiers) {}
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

#[cfg(all(test, feature = "backend-ghostty"))]
mod tests {
    use super::*;
    use crate::event::{EventChannel, TermEvent};

    #[test]
    fn test_v0158_ghostty_alt_grow_empties_scrollback_emits_pop_and_zero_max_no_clear() {
        // 1. Alt-screen grow-resize that pulls all scrollback into active emits ScrollbackPop, not ScrollbackClear
        let mut backend = GhosttyBackend::new(4, 40).expect("ghostty backend");
        let ch = EventChannel::new();
        backend.set_event_sender(ch.sender());
        for i in 0..6 {
            backend
                .process_input(format!("line-{}\r\n", i).as_bytes())
                .unwrap();
        }
        let _ = ch.drain();
        backend.process_input(b"\x1b[?1049h").unwrap();
        backend.resize(12, 40).unwrap();
        backend.process_input(b"\x1b[?1049l").unwrap();
        let events = ch.drain();
        let pop_count = events
            .iter()
            .filter(|e| matches!(e, TermEvent::ScrollbackPop(_)))
            .count();
        let clear_count = events
            .iter()
            .filter(|e| matches!(e, TermEvent::ScrollbackClear))
            .count();
        assert!(
            pop_count > 0 && clear_count == 0,
            "alt-screen grow emptying scrollback must emit ScrollbackPop (not ScrollbackClear), got pops={}, clears={}",
            pop_count,
            clear_count
        );

        // 2. max_scrollback == 0 must not emit spurious ScrollbackClear
        let mut backend2 = GhosttyBackend::new(4, 40).expect("ghostty backend");
        let ch2 = EventChannel::new();
        backend2.set_event_sender(ch2.sender());
        backend2.set_max_scrollback(0);
        for i in 0..6 {
            backend2
                .process_input(format!("line-{}\r\n", i).as_bytes())
                .unwrap();
        }
        let _ = ch2.drain();
        backend2.process_input(b"\x1b[3J").unwrap();
        let events2 = ch2.drain();
        assert!(
            !events2.iter().any(|e| matches!(e, TermEvent::ScrollbackClear)),
            "max_scrollback == 0 must not emit spurious ScrollbackClear, got: {:?}",
            events2
        );
    }

    #[test]
    fn test_v0161_ghostty_zero_max_scrollback_resize_emits_no_pop() {
        let mut backend = GhosttyBackend::new(5, 20).expect("ghostty backend");
        let ch = EventChannel::new();
        backend.set_event_sender(ch.sender());
        backend.set_max_scrollback(0);
        for i in 0..15 {
            backend
                .process_input(format!("line-{}\r\n", i).as_bytes())
                .unwrap();
        }
        let _ = ch.drain();
        backend.resize(10, 20).unwrap();
        let events = ch.drain();
        assert!(
            !events.iter().any(|e| matches!(e, TermEvent::ScrollbackPop(_))),
            "max_scrollback == 0 resize must not emit spurious ScrollbackPop, got: {:?}",
            events
        );
    }

    #[test]
    fn ghostty_alt_screen_csi3j_and_zero_max_defer_clear() {
        // 1. clear_scrollback on alt screen followed by exiting alt screen + new output
        //    in the same process_input chunk must not re-push the old scrollback lines.
        let mut backend = GhosttyBackend::new(4, 20).expect("ghostty backend");
        let ch = EventChannel::new();
        backend.set_event_sender(ch.sender());
        backend
            .process_input(b"old1\r\nold2\r\nold3\r\nold4\r\nold5\r\n")
            .unwrap();
        let _ = ch.drain();

        backend.process_input(b"\x1b[?1049h").unwrap();
        backend.clear_scrollback();
        let _ = ch.drain();

        // Exit alt screen and immediately scroll a new line in the same chunk.
        backend
            .process_input(b"\x1b[?1049l\r\nnew1\r\nnew2\r\nnew3\r\nnew4\r\n")
            .unwrap();
        let events = ch.drain();
        let pushed: Vec<String> = events
            .iter()
            .flat_map(|ev| match ev {
                TermEvent::ScrollbackPush(l) => vec![l.clone()],
                TermEvent::ScrollbackPushBatch(ls) => ls.clone(),
                _ => Vec::new(),
            })
            .map(|l| {
                l.cells
                    .iter()
                    .filter(|c| c.width > 0)
                    .map(|c| if c.char_count > 0 { c.chars[0] } else { ' ' })
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        assert!(
            !pushed.iter().any(|s| s == "old1" || s == "old2"),
            "cleared primary scrollback must not be re-pushed after alt-screen exit: {pushed:?}"
        );

        // 2. set_max_scrollback(0) on alt screen, then re-enabling after returning must not
        //    re-push scrollback that was cleared while on alt screen.
        let mut backend2 = GhosttyBackend::new(4, 20).expect("ghostty backend");
        let ch2 = EventChannel::new();
        backend2.set_event_sender(ch2.sender());
        backend2
            .process_input(b"oldA\r\noldB\r\noldC\r\noldD\r\noldE\r\n")
            .unwrap();
        let _ = ch2.drain();
        backend2.process_input(b"\x1b[?1049h").unwrap();
        backend2.set_max_scrollback(0);
        backend2.set_max_scrollback(100);
        let _ = ch2.drain();
        backend2.process_input(b"\x1b[?1049l").unwrap();
        let events2 = ch2.drain();
        let has_push = events2
            .iter()
            .any(|ev| matches!(ev, TermEvent::ScrollbackPush(_) | TermEvent::ScrollbackPushBatch(_)));
        assert!(
            !has_push,
            "deferred clear from set_max_scrollback(0) on alt screen must not re-push old lines: {events2:?}"
        );

        // 3. XTRESTORE (`CSI ? 1049 r`) exiting alt screen followed by new primary output
        //    in the same chunk must clear old history before the new lines scroll.
        let mut backend3 = GhosttyBackend::new(4, 20).expect("ghostty backend");
        let ch3 = EventChannel::new();
        backend3.set_event_sender(ch3.sender());
        backend3
            .process_input(b"old0\r\nold1\r\nold2\r\nold3\r\nold4\r\nold5\r\n")
            .unwrap();
        let _ = ch3.drain();
        backend3.process_input(b"\x1b[?1049s\x1b[?1049h").unwrap();
        backend3.clear_scrollback();
        let _ = ch3.drain();
        backend3
            .process_input(b"\x1b[?1049rNEW0\r\nNEW1\r\nNEW2\r\nNEW3\r\nNEW4\r\nNEW5\r\n")
            .unwrap();
        let events3 = ch3.drain();
        let pushed3: Vec<String> = events3
            .iter()
            .flat_map(|ev| match ev {
                TermEvent::ScrollbackPush(l) => vec![l.clone()],
                TermEvent::ScrollbackPushBatch(ls) => ls.clone(),
                _ => Vec::new(),
            })
            .map(|l| {
                l.cells
                    .iter()
                    .filter(|c| c.width > 0)
                    .map(|c| if c.char_count > 0 { c.chars[0] } else { ' ' })
                    .collect::<String>()
                    .trim_end()
                    .to_string()
            })
            .collect();
        assert!(
            !pushed3.iter().any(|s| matches!(s.as_str(), "old0" | "old1" | "old2")),
            "XTRESTORE alt-screen exit must not resurrect cleared scrollback: {pushed3:?}"
        );
        assert!(
            pushed3.iter().any(|s| s == "NEW0") && pushed3.iter().any(|s| s == "NEW2"),
            "XTRESTORE alt-screen exit must preserve new primary scrollback in same chunk: {pushed3:?}"
        );
    }
}
