#![allow(dead_code)]

#[cfg(all(feature = "backend-libvterm", feature = "backend-libvtermrs"))]
compile_error!(
    "Features `backend-libvterm` and `backend-libvtermrs` cannot be enabled simultaneously due to C FFI symbol conflicts. Use `--no-default-features` and enable only one."
);

pub mod alacritty;
pub mod ghostty;
pub mod libvterm;
pub mod libvtermrs;
#[cfg(feature = "backend-libvterm")]
pub mod vterm_ffi;
pub mod wezterm;

use anyhow::Result;
use bitflags::bitflags;
use std::collections::VecDeque;

/// Hard cap on unread backend PTY output buffer bytes (256 KiB) to prevent
/// unbounded heap growth under terminal query floods or stalled readers.
pub const MAX_OUTPUT_BUFFER_BYTES: usize = 256 * 1024;
/// Shrink drained output buffers back to 4 KiB once capacity exceeds 64 KiB.
pub const OUTPUT_BUFFER_SHRINK_THRESHOLD: usize = 64 * 1024;
/// Hard cap on accumulated VT window title bytes (4 KiB).
pub const MAX_TITLE_BYTES: usize = 4096;

#[inline]
pub fn push_bounded_output_deque(buf: &mut VecDeque<u8>, data: &[u8]) {
    if data.is_empty() {
        return;
    }
    if data.len() >= MAX_OUTPUT_BUFFER_BYTES {
        buf.clear();
        buf.extend(&data[data.len() - MAX_OUTPUT_BUFFER_BYTES..]);
        return;
    }
    let overflow = buf
        .len()
        .saturating_add(data.len())
        .saturating_sub(MAX_OUTPUT_BUFFER_BYTES);
    if overflow > 0 {
        buf.drain(..overflow);
    }
    buf.extend(data);
}

#[inline]
pub fn maybe_shrink_output_deque(buf: &mut VecDeque<u8>) {
    if buf.is_empty() && buf.capacity() > OUTPUT_BUFFER_SHRINK_THRESHOLD {
        buf.shrink_to(4096);
    }
}

#[inline]
pub fn push_bounded_output_vec(buf: &mut Vec<u8>, data: &[u8]) {
    if data.is_empty() {
        return;
    }
    if data.len() >= MAX_OUTPUT_BUFFER_BYTES {
        buf.clear();
        buf.extend_from_slice(&data[data.len() - MAX_OUTPUT_BUFFER_BYTES..]);
        return;
    }
    let overflow = buf
        .len()
        .saturating_add(data.len())
        .saturating_sub(MAX_OUTPUT_BUFFER_BYTES);
    if overflow > 0 {
        buf.drain(..overflow);
    }
    buf.extend_from_slice(data);
}

#[inline]
pub fn maybe_shrink_output_vec(buf: &mut Vec<u8>) {
    if buf.is_empty() && buf.capacity() > OUTPUT_BUFFER_SHRINK_THRESHOLD {
        buf.shrink_to(4096);
    }
}

#[inline]
pub fn push_bounded_title(title: &mut String, fragment: &str) {
    let remaining = MAX_TITLE_BYTES.saturating_sub(title.len());
    if remaining == 0 {
        return;
    }
    if fragment.len() <= remaining {
        title.push_str(fragment);
    } else {
        let mut end = remaining;
        while end > 0 && !fragment.is_char_boundary(end) {
            end -= 1;
        }
        title.push_str(&fragment[..end]);
    }
}

/// Links have numbers up to this one.
pub const MAX_LINK: u16 = 2047;

/// How backends that only know URIs keep the number of a link.
const LINK_SCHEME: &str = "vtermrs:";

/// The number in URI, as `VtBackend::set_link` made it.
#[allow(dead_code)]
fn link_number(uri: &str) -> u16 {
    uri.strip_prefix(LINK_SCHEME).and_then(|number| number.parse().ok()).unwrap_or(0)
}

pub trait VtBackend: Send + Sync {
    fn new(rows: u16, cols: u16) -> Result<Self>
    where
        Self: Sized;

    fn process_input(&mut self, data: &[u8]) -> Result<()>;

    fn get_screen_cell(&self, row: u16, col: u16) -> Cell;

    fn get_screen_line(&self, row: u16) -> Vec<Cell> {
        (0..self.get_cols())
            .map(|col| self.get_screen_cell(row, col))
            .collect()
    }

    fn get_screen_rows_batch(&self, start_row: u16, end_row: u16) -> Vec<Vec<Cell>> {
        (start_row..end_row)
            .map(|row| self.get_screen_line(row))
            .collect()
    }

    #[deprecated(note = "Use get_screen_cell instead. This method will be removed.")]
    fn get_cell(&self, row: i32, col: u16) -> Cell {
        if row >= 0 {
            self.get_screen_cell(row as u16, col)
        } else {
            Cell::new(' ')
        }
    }

    #[deprecated(note = "Use get_screen_rows_batch instead. This method will be removed.")]
    fn get_rows_batch(&self, start_row: i32, end_row: i32) -> Vec<Vec<Cell>> {
        let cols = self.get_cols();
        (start_row..end_row)
            .map(|row| {
                if row >= 0 {
                    self.get_screen_line(row as u16)
                } else {
                    vec![Cell::new(' '); cols as usize]
                }
            })
            .collect()
    }

    fn resize(&mut self, rows: u16, cols: u16) -> Result<()>;
    fn get_cursor(&self) -> CursorPos;
    fn is_screen_eol(&self, row: u16, col: u16) -> bool;

    #[deprecated(note = "Use is_screen_eol instead")]
    fn is_eol(&self, row: i32, col: u16) -> bool {
        if row >= 0 {
            self.is_screen_eol(row as u16, col)
        } else {
            true
        }
    }

    fn get_title(&self) -> Option<String>;
    fn get_directory(&self) -> Option<String>;
    fn get_damage(&self) -> DamageRegion;
    /// The damaged rows as separate regions. The rows between two of them may
    /// be unchanged, unlike in `get_damage`, which spans them all.
    fn get_damaged_regions(&self) -> Vec<DamageRegion> {
        vec![self.get_damage()]
    }
    fn clear_damage(&mut self);
    fn is_alt_screen(&self) -> bool {
        false
    }
    /// Whether a new width wraps the text again instead of cutting it.
    fn reflows(&self) -> bool {
        true
    }
    /// Whether the text of ROW goes on in the next row because it did not fit.
    fn is_row_wrapped(&self, _row: u16) -> bool {
        false
    }

    /// Give the text that is written from now on the link LINK, at most `MAX_LINK`,
    /// or none with 0.
    fn set_link(&mut self, link: u16) -> Result<()> {
        // Always ended first: terminals can refuse to start one.
        let mut sequences = String::from("\x1b]8;;\x1b\\");
        if link > 0 {
            sequences.push_str(&format!("\x1b]8;id={link};{LINK_SCHEME}{link}\x1b\\"));
        }
        self.process_input(sequences.as_bytes())
    }
    /// The link of each cell in ROW. The second half of a wide character can lack
    /// that of the first.
    fn row_links(&self, _row: u16) -> Vec<u16> {
        Vec::new()
    }
    /// The links that any cell has which can be on the screen again.
    fn held_links(&self) -> Vec<u16> {
        (0..self.get_rows()).flat_map(|row| self.row_links(row)).collect()
    }

    /// Called before a sequence that can show the other screen.
    fn screen_switching(&mut self) {}
    /// Called after such a sequence. If the width changed behind the alternate
    /// screen, the cursor goes back to where it was in the text.
    fn screen_switched(&mut self) {}

    fn keyboard_unichar(&mut self, c: char, modifiers: Modifiers);
    fn keyboard_key(&mut self, key: TermKey, modifiers: Modifiers);
    fn keyboard_start_paste(&mut self);
    fn keyboard_end_paste(&mut self);
    fn keyboard_string(&mut self, s: &str) {
        for c in s.chars() {
            self.keyboard_unichar(c, Modifiers::empty());
        }
    }

    fn output_read(&mut self, buf: &mut [u8]) -> usize;

    fn get_rows(&self) -> u16;
    fn get_cols(&self) -> u16;

    fn snapshot_screen(&self) -> ScreenSnapshot {
        let rows = self.get_rows();
        let cols = self.get_cols();
        let cursor = self.get_cursor();

        let cells: Vec<Vec<Cell>> = (0..rows).map(|row| self.get_screen_line(row)).collect();

        ScreenSnapshot {
            cells,
            rows,
            cols,
            cursor,
        }
    }

    fn snapshot_damage(&self, damage: &DamageRegion) -> ScreenSnapshot {
        let rows = self.get_rows();
        let cols = self.get_cols();
        let cursor = self.get_cursor();

        let start = damage.start_row.min(rows);
        let end = damage.end_row.min(rows).max(start);

        let cells: Vec<Vec<Cell>> = (start..end).map(|row| self.get_screen_line(row)).collect();

        ScreenSnapshot {
            cells,
            rows: end.saturating_sub(start),
            cols,
            cursor,
        }
    }

    /// Clear any backend-internal scrollback history and reset delta tracking cursors.
    fn clear_scrollback(&mut self) {}

    /// Propagate `vtermrs-max-scrollback` limit to backend-internal history buffers.
    fn set_max_scrollback(&mut self, _max: usize) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorPos {
    pub row: u16,
    pub col: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub chars: [char; 6],
    pub char_count: u8,
    pub width: u8,
    pub fg: Color,
    pub bg: Color,
    pub attrs: CellAttrs,
    pub underline_style: UnderlineStyle,
    pub underline_color: Option<Color>,
}

/// A row of the main screen or its history.
#[cfg(any(feature = "backend-wezterm", feature = "backend-alacritty"))]
pub(crate) struct TextRow {
    /// Columns of the row that are text of its line.
    pub len: usize,
    /// Whether the text goes on in the next row.
    pub wrapped: bool,
    pub blank: bool,
}

/// Where the cursor is in the text, to find it again after a new width wrapped
/// that differently. Lines are counted from the last one with text, because the
/// history can be long, or cleared.
#[cfg(any(feature = "backend-wezterm", feature = "backend-alacritty"))]
#[derive(Clone, Copy)]
pub(crate) struct TextCursor {
    /// How many lines of text the last one is below that of the cursor.
    below: isize,
    /// Columns before the cursor in its line.
    offset: usize,
}

#[cfg(any(feature = "backend-wezterm", feature = "backend-alacritty"))]
impl TextCursor {
    /// ROW_AT gives each of COUNT rows, oldest first. COL is the number of columns
    /// while a wrap is pending. `None` without any text.
    pub(crate) fn locate(
        mut row_at: impl FnMut(usize) -> TextRow,
        count: usize,
        row: usize,
        col: usize,
    ) -> Option<Self> {
        let last_text = (0..count).rev().find(|&row| !row_at(row).blank)?;
        let lines = (row.min(last_text)..row.max(last_text))
            .filter(|&row| !row_at(row).wrapped)
            .count() as isize;
        let mut offset = col;
        let mut start = row;
        while start > 0 {
            let above = row_at(start - 1);
            if !above.wrapped {
                break;
            }
            offset += above.len;
            start -= 1;
        }
        Some(Self {
            below: if row <= last_text { lines } else { -lines },
            offset,
        })
    }

    /// The row and column now, or `None` if the text is gone. The column is COLS
    /// if a wrap is pending. The row can be below the last one.
    pub(crate) fn place(
        &self,
        mut row_at: impl FnMut(usize) -> TextRow,
        count: usize,
        cols: usize,
    ) -> Option<(usize, usize)> {
        let last_text = (0..count).rev().find(|&row| !row_at(row).blank)?;
        if self.below < 0 {
            let mut row = last_text;
            while row + 1 < count && row_at(row).wrapped {
                row += 1;
            }
            return Some((row + self.below.unsigned_abs(), self.offset.min(cols - 1)));
        }
        // Go up to the first row of the line.
        let mut start = last_text;
        let mut lines = self.below;
        loop {
            while start > 0 && row_at(start - 1).wrapped {
                start -= 1;
            }
            if lines == 0 {
                break;
            }
            lines -= 1;
            start = start.checked_sub(1)?;
        }
        let mut offset = self.offset;
        for row in start..count {
            let TextRow { len, wrapped, .. } = row_at(row);
            if !wrapped {
                let after_text = offset == cols && len >= cols;
                return Some((row, if after_text { cols } else { offset.min(cols - 1) }));
            }
            if offset < len {
                return Some((row, offset));
            }
            offset -= len;
        }
        None
    }
}

/// Lift scroll margins set before a resize. Some backends keep them and some
/// drop them, so set the same state everywhere without moving the cursor.
pub fn reset_margins(backend: &mut dyn VtBackend) -> Result<()> {
    let cursor = backend.get_cursor();
    backend.process_input(
        format!("\x1b[r\x1b[{};{}H", cursor.row + 1, cursor.col + 1).as_bytes(),
    )
}

/// Apply a screen operation found in the byte stream by the OSC interceptor.
pub fn apply_screen_mark(
    backend: &mut dyn VtBackend,
    mark: &crate::osc_interceptor::ScreenMark,
) -> Result<()> {
    match mark {
        crate::osc_interceptor::ScreenMark::ScreenSwitching => {
            backend.screen_switching();
            Ok(())
        }
        crate::osc_interceptor::ScreenMark::ScreenSwitched => {
            backend.screen_switched();
            Ok(())
        }
        crate::osc_interceptor::ScreenMark::ClearScrollback => {
            backend.clear_scrollback();
            Ok(())
        }
        crate::osc_interceptor::ScreenMark::MoveScreenToScrollback { region } => {
            if backend.is_alt_screen() {
                // The alternate screen has no scrollback; only the erase applies.
                return backend.process_input(b"\x1b[2J");
            }
            let rows = backend.get_rows();
            let used = backend
                .get_screen_rows_batch(0, rows)
                .iter()
                .rposition(|row| {
                    row.iter()
                        .any(|c| !matches!(c.char(), ' ' | '\0') || c.bg != Color::Default)
                })
                .map_or(0, |last| last + 1);
            if used == 0 {
                return Ok(());
            }
            let cursor = backend.get_cursor();
            // Line feeds on the last row move lines into scrollback, but only
            // without margins. Setting margins or origin mode homes the cursor,
            // so it is placed last, relative to the margin in origin mode.
            let mut seq = Vec::new();
            if region.origin_mode {
                seq.extend_from_slice(b"\x1b[?6l");
            }
            if region.margins.is_some() {
                seq.extend_from_slice(b"\x1b[r");
            }
            seq.extend_from_slice(format!("\x1b[{rows};1H").as_bytes());
            seq.resize(seq.len() + used, b'\n');
            let mut row = cursor.row as u32 + 1;
            if let Some((top, bottom)) = region.margins {
                let bottom = if bottom == 0 { rows as u32 } else { bottom };
                seq.extend_from_slice(format!("\x1b[{top};{bottom}r").as_bytes());
                if region.origin_mode {
                    row = row.saturating_sub(top - 1).max(1);
                }
            }
            if region.origin_mode {
                seq.extend_from_slice(b"\x1b[?6h");
            }
            seq.extend_from_slice(format!("\x1b[{row};{}H", cursor.col + 1).as_bytes());
            backend.process_input(&seq)
        }
        // The other marks only concern links and do not change the screen.
        _ => Ok(()),
    }
}

impl Cell {
    /// A cell that no text was written to.
    pub fn unwritten() -> Self {
        Self {
            chars: ['\0'; 6],
            char_count: 0,
            ..Self::new(' ')
        }
    }

    pub fn new(c: char) -> Self {
        let mut chars = ['\0'; 6];
        chars[0] = c;
        Self {
            chars,
            char_count: 1,
            width: 1,
            fg: Color::Default,
            bg: Color::Default,
            attrs: CellAttrs::empty(),
            underline_style: UnderlineStyle::None,
            underline_color: None,
        }
    }

    pub fn char(&self) -> char {
        self.chars[0]
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Color {
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// Underline style as defined by kitty terminal protocol
/// CSI 4:Xm where X is the style number
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnderlineStyle {
    #[default]
    None,
    Single, // CSI 4:1m or CSI 4m
    Double, // CSI 4:2m
    Curly,  // CSI 4:3m (wavy, for IDE error highlighting)
    Dotted, // CSI 4:4m
    Dashed, // CSI 4:5m
}

impl UnderlineStyle {
    /// Parse from SGR parameter (the X in CSI 4:Xm)
    pub fn from_sgr_param(param: u32) -> Self {
        match param {
            0 => Self::None,
            1 => Self::Single,
            2 => Self::Double,
            3 => Self::Curly,
            4 => Self::Dotted,
            5 => Self::Dashed,
            _ => Self::Single, // Default to single for unknown values
        }
    }

    /// Convert to SGR parameter
    pub fn to_sgr_param(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Single => 1,
            Self::Double => 2,
            Self::Curly => 3,
            Self::Dotted => 4,
            Self::Dashed => 5,
        }
    }

    /// Check if any underline is active
    pub fn is_underlined(self) -> bool {
        !matches!(self, Self::None)
    }
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct CellAttrs: u16 {
        const BOLD      = 0b00000001;
        const ITALIC    = 0b00000010;
        const UNDERLINE = 0b00000100;
        const BLINK     = 0b00001000;
        const REVERSE   = 0b00010000;
        const STRIKE    = 0b00100000;
        const DIM       = 0b01000000;
        const CONCEAL   = 0b10000000;
        const OVERLINE  = 0b1_0000_0000;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamageRegion {
    pub start_row: u16,
    pub end_row: u16,
    pub is_full_redraw: bool,
}

impl DamageRegion {
    /// Group ROWS, in ascending order, into regions of adjacent rows.
    pub fn from_rows(rows: impl IntoIterator<Item = u16>) -> Vec<Self> {
        let mut regions: Vec<Self> = Vec::new();
        for row in rows {
            match regions.last_mut() {
                Some(last) if last.end_row == row => last.end_row = row + 1,
                _ => regions.push(Self {
                    start_row: row,
                    end_row: row + 1,
                    is_full_redraw: false,
                }),
            }
        }
        regions
    }
}

impl Default for DamageRegion {
    fn default() -> Self {
        Self {
            start_row: 0,
            end_row: 0,
            is_full_redraw: false,
        }
    }
}

pub struct ScreenSnapshot {
    pub cells: Vec<Vec<Cell>>,
    pub rows: u16,
    pub cols: u16,
    pub cursor: CursorPos,
}

impl ScreenSnapshot {
    pub fn get_cell(&self, row: i32, col: u16) -> &Cell {
        static EMPTY_CELL: Cell = Cell {
            chars: [' ', '\0', '\0', '\0', '\0', '\0'],
            char_count: 1,
            width: 1,
            fg: Color::Default,
            bg: Color::Default,
            attrs: CellAttrs::empty(),
            underline_style: UnderlineStyle::None,
            underline_color: None,
        };

        if row < 0 {
            return &EMPTY_CELL;
        }

        self.cells
            .get(row as usize)
            .and_then(|r| r.get(col as usize))
            .unwrap_or(&EMPTY_CELL)
    }
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct Modifiers: u8 {
        const SHIFT = 0b001;
        const ALT   = 0b010;
        const CTRL  = 0b100;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermKey {
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Insert,
    Delete,
    Home,
    End,
    PageUp,
    PageDown,
    Function(u8),
    Keypad(u8),
    KeypadPlus,
    KeypadMinus,
    KeypadMult,
    KeypadDivide,
    KeypadEqual,
    KeypadPeriod,
    KeypadComma,
    KeypadEnter,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_underline_style_from_sgr_param() {
        assert_eq!(UnderlineStyle::from_sgr_param(0), UnderlineStyle::None);
        assert_eq!(UnderlineStyle::from_sgr_param(1), UnderlineStyle::Single);
        assert_eq!(UnderlineStyle::from_sgr_param(2), UnderlineStyle::Double);
        assert_eq!(UnderlineStyle::from_sgr_param(3), UnderlineStyle::Curly);
        assert_eq!(UnderlineStyle::from_sgr_param(4), UnderlineStyle::Dotted);
        assert_eq!(UnderlineStyle::from_sgr_param(5), UnderlineStyle::Dashed);
        assert_eq!(UnderlineStyle::from_sgr_param(99), UnderlineStyle::Single);
    }

    #[test]
    fn test_underline_style_to_sgr_param() {
        assert_eq!(UnderlineStyle::None.to_sgr_param(), 0);
        assert_eq!(UnderlineStyle::Single.to_sgr_param(), 1);
        assert_eq!(UnderlineStyle::Double.to_sgr_param(), 2);
        assert_eq!(UnderlineStyle::Curly.to_sgr_param(), 3);
        assert_eq!(UnderlineStyle::Dotted.to_sgr_param(), 4);
        assert_eq!(UnderlineStyle::Dashed.to_sgr_param(), 5);
    }

    #[test]
    fn test_underline_style_is_underlined() {
        assert!(!UnderlineStyle::None.is_underlined());
        assert!(UnderlineStyle::Single.is_underlined());
        assert!(UnderlineStyle::Double.is_underlined());
        assert!(UnderlineStyle::Curly.is_underlined());
        assert!(UnderlineStyle::Dotted.is_underlined());
        assert!(UnderlineStyle::Dashed.is_underlined());
    }

    #[test]
    fn test_underline_style_roundtrip() {
        for i in 0..=5 {
            let style = UnderlineStyle::from_sgr_param(i);
            assert_eq!(style.to_sgr_param(), i);
        }
    }

    #[test]
    fn test_cell_new_has_default_underline() {
        let cell = Cell::new('A');
        assert_eq!(cell.underline_style, UnderlineStyle::None);
        assert_eq!(cell.underline_color, None);
    }

    #[test]
    fn test_underline_style_default() {
        let style: UnderlineStyle = Default::default();
        assert_eq!(style, UnderlineStyle::None);
    }
}

/// Shared xterm-compatible key encoder for backends that don't expose a native key encoder.
pub(crate) fn encode_xterm_key(
    key: TermKey,
    mods: Modifiers,
    app_cursor: bool,
    app_keypad: bool,
) -> Vec<u8> {
    let mut param: u8 = 1;
    if mods.contains(Modifiers::SHIFT) {
        param += 1;
    }
    if mods.contains(Modifiers::ALT) {
        param += 2;
    }
    if mods.contains(Modifiers::CTRL) {
        param += 4;
    }

    let csi_letter = |ch: char, use_ss3_plain: bool| -> Vec<u8> {
        if param == 1 {
            if use_ss3_plain {
                format!("\x1bO{}", ch).into_bytes()
            } else {
                format!("\x1b[{}", ch).into_bytes()
            }
        } else {
            format!("\x1b[1;{}{}", param, ch).into_bytes()
        }
    };

    let csi_tilde = |num: u8| -> Vec<u8> {
        if param == 1 {
            format!("\x1b[{}~", num).into_bytes()
        } else {
            format!("\x1b[{};{}~", num, param).into_bytes()
        }
    };

    match key {
        TermKey::Enter => {
            if mods.contains(Modifiers::ALT) {
                b"\x1b\r".to_vec()
            } else {
                b"\r".to_vec()
            }
        }
        TermKey::Tab => {
            if mods.contains(Modifiers::SHIFT) {
                b"\x1b[Z".to_vec()
            } else if mods.contains(Modifiers::ALT) {
                b"\x1b\t".to_vec()
            } else {
                b"\t".to_vec()
            }
        }
        TermKey::Backspace => {
            if mods.contains(Modifiers::CTRL) {
                if mods.contains(Modifiers::ALT) {
                    b"\x1b\x08".to_vec()
                } else {
                    b"\x08".to_vec()
                }
            } else if mods.contains(Modifiers::ALT) {
                b"\x1b\x7f".to_vec()
            } else {
                b"\x7f".to_vec()
            }
        }
        TermKey::Escape => {
            if mods.contains(Modifiers::ALT) {
                b"\x1b\x1b".to_vec()
            } else {
                b"\x1b".to_vec()
            }
        }
        TermKey::Up => csi_letter('A', app_cursor),
        TermKey::Down => csi_letter('B', app_cursor),
        TermKey::Right => csi_letter('C', app_cursor),
        TermKey::Left => csi_letter('D', app_cursor),
        TermKey::Home => csi_letter('H', app_cursor),
        TermKey::End => csi_letter('F', app_cursor),
        TermKey::Insert => csi_tilde(2),
        TermKey::Delete => csi_tilde(3),
        TermKey::PageUp => csi_tilde(5),
        TermKey::PageDown => csi_tilde(6),
        TermKey::Function(1) => csi_letter('P', true),
        TermKey::Function(2) => csi_letter('Q', true),
        TermKey::Function(3) => csi_letter('R', true),
        TermKey::Function(4) => csi_letter('S', true),
        TermKey::Function(5) => csi_tilde(15),
        TermKey::Function(6) => csi_tilde(17),
        TermKey::Function(7) => csi_tilde(18),
        TermKey::Function(8) => csi_tilde(19),
        TermKey::Function(9) => csi_tilde(20),
        TermKey::Function(10) => csi_tilde(21),
        TermKey::Function(11) => csi_tilde(23),
        TermKey::Function(12) => csi_tilde(24),
        TermKey::Function(_) => Vec::new(),
        TermKey::Keypad(n) if n <= 9 => {
            if app_keypad {
                vec![0x1b, b'O', b'p' + n]
            } else {
                vec![b'0' + n]
            }
        }
        TermKey::Keypad(_) => Vec::new(),
        TermKey::KeypadPlus => {
            if app_keypad { b"\x1bOk".to_vec() } else { b"+".to_vec() }
        }
        TermKey::KeypadMinus => {
            if app_keypad { b"\x1bOm".to_vec() } else { b"-".to_vec() }
        }
        TermKey::KeypadMult => {
            if app_keypad { b"\x1bOj".to_vec() } else { b"*".to_vec() }
        }
        TermKey::KeypadDivide => {
            if app_keypad { b"\x1bOo".to_vec() } else { b"/".to_vec() }
        }
        TermKey::KeypadEqual => {
            if app_keypad { b"\x1bOX".to_vec() } else { b"=".to_vec() }
        }
        TermKey::KeypadPeriod => {
            if app_keypad { b"\x1bOn".to_vec() } else { b".".to_vec() }
        }
        TermKey::KeypadComma => {
            if app_keypad { b"\x1bOl".to_vec() } else { b",".to_vec() }
        }
        TermKey::KeypadEnter => {
            if app_keypad { b"\x1bOM".to_vec() } else { b"\r".to_vec() }
        }
    }
}

/// A sequence that inserts (ICH) or deletes (DCH) cells at the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MovedCells {
    count: usize,
    inserts: bool,
}

impl MovedCells {
    /// Read the sequence whose BODY follows `ESC [`, and return it with its length there.
    pub(crate) fn parse(body: &[u8]) -> Option<(Self, usize)> {
        let digits = body.iter().take_while(|b| b.is_ascii_digit()).count();
        let inserts = match body.get(digits)? {
            b'@' => true,
            b'P' => false,
            _ => return None,
        };
        let count = body[..digits].iter().fold(0usize, |count, digit| {
            count.saturating_mul(10).saturating_add(usize::from(digit - b'0'))
        });
        Some((Self { count: count.max(1), inserts }, digits + 1))
    }

    /// The sequence for a cursor at COLUMN in a row of COLUMNS, with no more cells than
    /// there are. Alacritty deletes cells left of the cursor for the others.
    #[cfg(feature = "backend-alacritty")]
    pub(crate) fn sequence(self, column: usize, columns: usize) -> String {
        let count = self.count.min(columns.saturating_sub(column).max(1));
        format!("\x1b[{count}{}", if self.inserts { '@' } else { 'P' })
    }

    /// How many cells it inserts, if it does, for a cursor at COLUMN in a row of COLUMNS.
    #[cfg(feature = "backend-wezterm")]
    pub(crate) fn inserted(self, column: usize, columns: usize) -> Option<usize> {
        self.inserts.then(|| self.count.min(columns.saturating_sub(column)))
    }

    /// The columns between which it separates cells, for a cursor at COLUMN in a row of
    /// COLUMNS. A wide character across one of them would be cut in half.
    pub(crate) fn edges(self, column: usize, columns: usize) -> [Option<usize>; 2] {
        let other = if self.inserts {
            columns.checked_sub(self.count).filter(|&edge| edge > column)
        } else {
            column.checked_add(self.count).filter(|&edge| edge < columns)
        };
        [Some(column), other]
    }
}

/// Shared unichar keyboard encoder supporting Ctrl+[@ Space a-z [ \ ] ^ _ ?] and Alt prefix.
pub(crate) fn encode_unichar(c: char, mods: Modifiers) -> Vec<u8> {
    let mut out = Vec::with_capacity(8);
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
        if let Some(byte) = ctrl_byte {
            if mods.contains(Modifiers::ALT) {
                out.push(0x1b);
            }
            out.push(byte);
            return out;
        }
    }
    if mods.contains(Modifiers::ALT) {
        out.push(0x1b);
    }
    let mut buf = [0u8; 4];
    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
    out
}

#[cfg(test)]
mod bounded_tests {
    use super::*;

    #[test]
    fn test_v0162_bounded_output_buffers_and_title_caps() {
        let mut dq = VecDeque::new();
        let big = vec![b'a'; MAX_OUTPUT_BUFFER_BYTES + 10_000];
        push_bounded_output_deque(&mut dq, &big);
        assert_eq!(dq.len(), MAX_OUTPUT_BUFFER_BYTES);
        dq.clear();
        maybe_shrink_output_deque(&mut dq);
        assert!(dq.capacity() <= OUTPUT_BUFFER_SHRINK_THRESHOLD);

        let mut v = Vec::new();
        push_bounded_output_vec(&mut v, &big);
        assert_eq!(v.len(), MAX_OUTPUT_BUFFER_BYTES);
        v.clear();
        maybe_shrink_output_vec(&mut v);
        assert!(v.capacity() <= OUTPUT_BUFFER_SHRINK_THRESHOLD);

        let mut title = String::new();
        for _ in 0..2000 {
            push_bounded_title(&mut title, "한글");
        }
        assert!(title.len() <= MAX_TITLE_BYTES);
        assert!(std::str::from_utf8(title.as_bytes()).is_ok());
    }
}
