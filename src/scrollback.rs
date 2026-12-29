#![allow(dead_code)]

use std::collections::VecDeque;

use parking_lot::Mutex;

use crate::backend::{Cell, CellAttrs, Color, UnderlineStyle};

#[cfg(feature = "backend-libvterm")]
use crate::backend::vterm_ffi::VTermScreenCell;

#[derive(Debug, Clone)]
pub struct ScrollbackLine {
    pub cells: Vec<Cell>,
    pub wrapped: bool,
}

/// Whether CELL looks the same as no cell at the end of a line.
fn is_blank(cell: &Cell) -> bool {
    cell.char_count == 0
        && cell.width == 1
        && cell.bg == Color::Default
        && cell.attrs.is_empty()
}

impl ScrollbackLine {
    /// Drop the unwritten cells at the end, which most lines have. A wrapped line
    /// keeps them, because they tell how it goes on.
    pub fn trim(&mut self) {
        if !self.wrapped {
            let used = self.cells.iter().rposition(|cell| !is_blank(cell));
            self.cells.truncate(used.map_or(0, |i| i + 1));
            self.cells.shrink_to_fit();
        }
    }

    pub fn new(cols: usize) -> Self {
        Self {
            cells: vec![Cell::new(' '); cols],
            wrapped: false,
        }
    }

    #[cfg(feature = "backend-libvterm")]
    pub fn from_vterm_cells(cells: &[VTermScreenCell]) -> Self {
        unsafe { Self::from_vterm_cells_with_state(cells, std::ptr::null_mut()) }
    }

    /// # Safety
    /// `vterm_state` must be either null or a valid pointer to a live `VTermState`.
    #[cfg(feature = "backend-libvterm")]
    pub unsafe fn from_vterm_cells_with_state(
        cells: &[VTermScreenCell],
        vterm_state: *mut crate::backend::vterm_ffi::VTermState,
    ) -> Self {
        let converted: Vec<Cell> = cells
            .iter()
            .map(|c| {
                let width = c.width.max(0) as u8;
                let mut chars = ['\0'; 6];
                let mut char_count = 0usize;
                if width > 0 {
                    for &cp in &c.chars {
                        if cp == 0 {
                            break;
                        }
                        if let Some(ch) = char::from_u32(cp) {
                            if char_count < 6 {
                                chars[char_count] = ch;
                                char_count += 1;
                            }
                        }
                    }
                }

                let fg = convert_vterm_color_with_state(&c.fg, vterm_state);
                let bg = convert_vterm_color_with_state(&c.bg, vterm_state);

                let underline_style = match c.attrs.underline() {
                    1 => super::backend::UnderlineStyle::Single,
                    2 => super::backend::UnderlineStyle::Double,
                    3 => super::backend::UnderlineStyle::Curly,
                    _ => super::backend::UnderlineStyle::None,
                };
                Cell {
                    chars,
                    char_count: char_count as u8,
                    width,
                    fg,
                    bg,
                    attrs: convert_vterm_attrs(&c.attrs),
                    underline_style,
                    underline_color: None,
                }
            })
            .collect();

        Self {
            cells: converted,
            wrapped: false,
        }
    }

    /// # Safety
    /// `cells` must be valid for writes of at least `cols` contiguous `VTermScreenCell` elements.
    #[cfg(feature = "backend-libvterm")]
    #[allow(unused_imports)]
    pub unsafe fn to_vterm_cells(&self, cells: *mut VTermScreenCell, cols: usize) {
        use crate::backend::vterm_ffi::{VTermColor, VTermScreenCellAttrs};

        unsafe {
            for i in 0..cols.min(self.cells.len()) {
                let cell = &self.cells[i];
                let out = &mut *cells.add(i);

                for j in 0..6 {
                    out.chars[j] = cell.chars[j] as u32;
                }
                out.width = cell.width as std::os::raw::c_char;
                out.fg = color_to_vterm(&cell.fg, false);
                out.bg = color_to_vterm(&cell.bg, true);
                out.attrs = attrs_to_vterm(&cell.attrs, cell.underline_style);
            }
            if cols > 0 && self.cells.len() >= cols {
                let last = &mut *cells.add(cols - 1);
                if last.width > 1 {
                    last.chars = [0; 6];
                    last.width = 1;
                }
            }

            for i in self.cells.len()..cols {
                let out = &mut *cells.add(i);
                *out = std::mem::zeroed();
                out.width = 1;
                out.fg = color_to_vterm(&Color::Default, false);
                out.bg = color_to_vterm(&Color::Default, true);
            }
        }
    }
}

#[cfg(feature = "backend-libvterm")]
pub(crate) fn convert_vterm_color(c: &crate::backend::vterm_ffi::VTermColor) -> Color {
    const VTERM_COLOR_IS_INDEXED: u8 = 0x01;
    const VTERM_COLOR_IS_DEFAULT_FG: u8 = 0x02;
    const VTERM_COLOR_IS_DEFAULT_BG: u8 = 0x04;

    unsafe {
        let type_ = c.type_;

        if (type_ & VTERM_COLOR_IS_DEFAULT_FG) != 0 || (type_ & VTERM_COLOR_IS_DEFAULT_BG) != 0 {
            return Color::Default;
        }

        if (type_ & VTERM_COLOR_IS_INDEXED) != 0 {
            return Color::Indexed(c.indexed.idx);
        }

        let rgb = c.rgb;
        Color::Rgb(rgb.red, rgb.green, rgb.blue)
    }
}

/// Converts VTermColor to Color with indexed-to-RGB resolution via vterm_state.
///
/// CRITICAL: DEFAULT flags must be checked BEFORE vterm_state_convert_color_to_rgb()
/// because that C function clears them (type &= TYPE_MASK where TYPE_MASK=0x01).
#[cfg(feature = "backend-libvterm")]
pub(crate) fn convert_vterm_color_with_state(
    c: &crate::backend::vterm_ffi::VTermColor,
    vterm_state: *mut crate::backend::vterm_ffi::VTermState,
) -> Color {
    use crate::backend::vterm_ffi::vterm_state_convert_color_to_rgb;

    const VTERM_COLOR_IS_DEFAULT_FG: u8 = 0x02;
    const VTERM_COLOR_IS_DEFAULT_BG: u8 = 0x04;

    unsafe {
        let type_ = c.type_;
        let is_default =
            (type_ & VTERM_COLOR_IS_DEFAULT_FG) != 0 || (type_ & VTERM_COLOR_IS_DEFAULT_BG) != 0;

        if is_default {
            return Color::Default;
        }

        if vterm_state.is_null() {
            return convert_vterm_color(c);
        }

        let mut color = *c;
        vterm_state_convert_color_to_rgb(vterm_state, &mut color);
        let rgb = color.rgb;
        Color::Rgb(rgb.red, rgb.green, rgb.blue)
    }
}

#[cfg(feature = "backend-libvterm")]
pub(crate) fn convert_vterm_attrs(
    a: &crate::backend::vterm_ffi::VTermScreenCellAttrs,
) -> CellAttrs {
    let mut attrs = CellAttrs::empty();
    if a.bold() {
        attrs |= CellAttrs::BOLD;
    }
    if a.italic() {
        attrs |= CellAttrs::ITALIC;
    }
    if a.underline() != 0 {
        attrs |= CellAttrs::UNDERLINE;
    }
    if a.blink() {
        attrs |= CellAttrs::BLINK;
    }
    if a.reverse() {
        attrs |= CellAttrs::REVERSE;
    }
    if a.strike() {
        attrs |= CellAttrs::STRIKE;
    }
    if a.conceal() {
        attrs |= CellAttrs::CONCEAL;
    }
    attrs
}

#[cfg(feature = "backend-libvterm")]
fn color_to_vterm(c: &Color, is_bg: bool) -> crate::backend::vterm_ffi::VTermColor {
    use crate::backend::vterm_ffi::{VTermColor, VTermColorIndexed, VTermColorRgb};
    match c {
        Color::Default => VTermColor {
            type_: if is_bg { 0x04 } else { 0x02 },
        },
        Color::Indexed(i) => VTermColor {
            indexed: VTermColorIndexed {
                type_: 0x01,
                idx: *i,
            },
        },
        Color::Rgb(r, g, b) => VTermColor {
            rgb: VTermColorRgb {
                type_: 0x00,
                red: *r,
                green: *g,
                blue: *b,
            },
        },
    }
}

#[cfg(feature = "backend-libvterm")]
fn attrs_to_vterm(
    a: &CellAttrs,
    underline_style: super::backend::UnderlineStyle,
) -> crate::backend::vterm_ffi::VTermScreenCellAttrs {
    use crate::backend::vterm_ffi::VTermScreenCellAttrs;
    let mut bits: u32 = 0;
    if a.contains(CellAttrs::BOLD) {
        bits |= 1 << 0;
    }
    let ul_bits: u32 = match underline_style {
        super::backend::UnderlineStyle::Single
        | super::backend::UnderlineStyle::Dotted
        | super::backend::UnderlineStyle::Dashed => 1,
        super::backend::UnderlineStyle::Double => 2,
        super::backend::UnderlineStyle::Curly => 3,
        super::backend::UnderlineStyle::None => {
            if a.contains(CellAttrs::UNDERLINE) {
                1
            } else {
                0
            }
        }
    };
    bits |= (ul_bits & 0x3) << 1;
    if a.contains(CellAttrs::ITALIC) {
        bits |= 1 << 3;
    }
    if a.contains(CellAttrs::BLINK) {
        bits |= 1 << 4;
    }
    if a.contains(CellAttrs::REVERSE) {
        bits |= 1 << 5;
    }
    if a.contains(CellAttrs::CONCEAL) {
        bits |= 1 << 6;
    }
    if a.contains(CellAttrs::STRIKE) {
        bits |= 1 << 7;
    }
    VTermScreenCellAttrs::from_bits(bits)
}

/// Number of most recent lines kept uncompressed in the hot tier for O(1) access.
const HOT_TIER_LINES: usize = 1024;
/// Number of lines packed into each zstd-compressed cold block.
const COLD_BLOCK_SIZE: usize = 256;
/// Zstd compression level (level 3 gives fast ~5-15x compression on terminal text).
const ZSTD_COMPRESSION_LEVEL: i32 = 3;

struct CompressedBlock {
    id: u64,
    data: Vec<u8>,
    line_count: usize,
    uncompressed_bytes: usize,
}

#[inline]
fn encode_color(out: &mut Vec<u8>, color: &Color) {
    match *color {
        Color::Default => out.push(0),
        Color::Indexed(idx) => {
            out.push(1);
            out.push(idx);
        }
        Color::Rgb(r, g, b) => {
            out.push(2);
            out.push(r);
            out.push(g);
            out.push(b);
        }
    }
}

#[inline]
fn decode_color(input: &[u8], pos: &mut usize) -> Option<Color> {
    let tag = *input.get(*pos)?;
    *pos += 1;
    match tag {
        0 => Some(Color::Default),
        1 => {
            let idx = *input.get(*pos)?;
            *pos += 1;
            Some(Color::Indexed(idx))
        }
        2 => {
            let r = *input.get(*pos)?;
            let g = *input.get(*pos + 1)?;
            let b = *input.get(*pos + 2)?;
            *pos += 3;
            Some(Color::Rgb(r, g, b))
        }
        _ => None,
    }
}

fn encode_lines(lines: &[ScrollbackLine]) -> Vec<u8> {
    let approx_cells: usize = lines.iter().map(|l| l.cells.len()).sum();
    let mut out = Vec::with_capacity(4 + lines.len() * 5 + approx_cells * 12);
    out.extend_from_slice(&(lines.len() as u32).to_le_bytes());

    for line in lines {
        out.push(if line.wrapped { 1 } else { 0 });
        out.extend_from_slice(&(line.cells.len() as u32).to_le_bytes());
        for cell in &line.cells {
            let count = (cell.char_count as usize).min(cell.chars.len());
            out.push(count as u8);
            for i in 0..count {
                out.extend_from_slice(&(cell.chars[i] as u32).to_le_bytes());
            }
            out.push(cell.width);
            encode_color(&mut out, &cell.fg);
            encode_color(&mut out, &cell.bg);
            out.extend_from_slice(&cell.attrs.bits().to_le_bytes());
            out.push(cell.underline_style.to_sgr_param() as u8);
            match &cell.underline_color {
                None => out.push(0),
                Some(c) => {
                    out.push(1);
                    encode_color(&mut out, c);
                }
            }
        }
    }
    out
}

fn read_u32(input: &[u8], pos: &mut usize) -> Option<u32> {
    let bytes: [u8; 4] = input.get(*pos..*pos + 4)?.try_into().ok()?;
    *pos += 4;
    Some(u32::from_le_bytes(bytes))
}

pub(crate) fn decode_lines(input: &[u8]) -> Option<Vec<ScrollbackLine>> {
    let mut pos = 0usize;
    let line_count = read_u32(input, &mut pos)? as usize;
    // Each encoded line requires at least 5 bytes (1B wrapped + 4B cell_count)
    if line_count > input.len().saturating_sub(pos) / 5 {
        return None;
    }
    let mut lines = Vec::with_capacity(line_count);

    for _ in 0..line_count {
        let wrapped = *input.get(pos)? != 0;
        pos += 1;
        let cell_count = read_u32(input, &mut pos)? as usize;
        // Each encoded cell requires at least 7 bytes
        if cell_count > input.len().saturating_sub(pos) / 7 {
            return None;
        }
        let mut cells = Vec::with_capacity(cell_count);

        for _ in 0..cell_count {
            let char_count = *input.get(pos)?;
            pos += 1;
            if char_count > 6 {
                return None;
            }
            let count = char_count as usize;
            let mut chars = ['\0'; 6];
            for i in 0..count {
                let cp = read_u32(input, &mut pos)?;
                chars[i] = char::from_u32(cp).unwrap_or('\u{FFFD}');
            }
            let width = *input.get(pos)?;
            pos += 1;
            let fg = decode_color(input, &mut pos)?;
            let bg = decode_color(input, &mut pos)?;
            let attrs_bits = u16::from_le_bytes([*input.get(pos)?, *input.get(pos + 1)?]);
            pos += 1;
            pos += 1;
            let underline_param = *input.get(pos)?;
            pos += 1;
            let has_ul_color = *input.get(pos)?;
            pos += 1;
            let underline_color = if has_ul_color != 0 {
                Some(decode_color(input, &mut pos)?)
            } else {
                None
            };

            cells.push(Cell {
                chars,
                char_count: count as u8,
                width,
                fg,
                bg,
                attrs: CellAttrs::from_bits_truncate(attrs_bits),
                underline_style: UnderlineStyle::from_sgr_param(underline_param as u32),
                underline_color,
            });
        }
        lines.push(ScrollbackLine { cells, wrapped });
    }
    Some(lines)
}

/// Two-tier scrollback ring buffer:
/// - **Hot tier**: up to `HOT_TIER_LINES` most recent lines stored uncompressed for O(1) push/pop/get.
/// - **Cold tier**: older lines compressed in `COLD_BLOCK_SIZE`-line chunks via `zstd`, with a
///   single-block decompression cache for fast sequential reads and O(1) head-offset eviction.
pub struct RingScrollback {
    hot: VecDeque<ScrollbackLine>,
    cold_blocks: VecDeque<CompressedBlock>,
    /// Number of logical lines currently retained across all `cold_blocks`.
    cold_line_count: usize,
    /// Number of evicted leading lines in `cold_blocks[0]` for O(1) capacity eviction.
    cold_head_offset: usize,
    capacity: usize,
    next_block_id: u64,
    decoded_cache: Mutex<Option<(u64, Vec<ScrollbackLine>)>>,
}

/// How the wrapped row CELLS ends: whether its text reaches the last column, and
/// how many spaces are the end of it. NEXT_IS_WIDE tells that the next row
/// starts with a wide character, for which one column may have been left free.
pub fn wrapped_end(cells: &[Cell], next_is_wide: bool) -> (bool, i64) {
    let is_space = |cell: &&Cell| cell.width == 1 && matches!(cell.char(), ' ' | '\0');
    let is_unwritten = |cell: &&Cell| cell.width == 1 && cell.char_count == 0;
    let spaces = cells.iter().rev().take_while(is_space).count();
    let unwritten = cells.iter().rev().take_while(is_unwritten).count();
    let written = unwritten == 0 || (unwritten == 1 && next_is_wide);
    (written, (spaces - unwritten) as i64)
}

/// Wrap LINES for COLS columns, joining those that were wrapped before.
pub fn rewrap(lines: Vec<ScrollbackLine>, cols: usize) -> Vec<ScrollbackLine> {
    let cols = cols.max(1);
    let mut out = Vec::with_capacity(lines.len());
    let mut text: Vec<Cell> = Vec::new();
    let mut lines = lines.into_iter().peekable();
    while let Some(mut line) = lines.next() {
        let goes_on = line.wrapped;
        let next = lines.peek().filter(|_| goes_on);
        if let Some(next) = next {
            // Free because the next character was too wide.
            let next_is_wide = next.cells.first().is_some_and(|c| c.width > 1);
            if next_is_wide && line.cells.last().is_some_and(is_blank) {
                line.cells.pop();
            }
        } else {
            line.wrapped = false;
            line.trim();
        }
        let ends_here = next.is_none();
        text.append(&mut line.cells);
        if !ends_here {
            continue;
        }

        let mut row: Vec<Cell> = Vec::with_capacity(cols);
        for cell in text.drain(..) {
            // A wide character is followed by an empty cell of width 0.
            let width = usize::from(cell.width > 1 && cols > 1) + 1;
            if cell.width == 0 && (row.is_empty() || row.len() == cols) {
                continue;
            }
            if row.len() + width > cols {
                row.resize(cols, Cell::unwritten());
                let cells = std::mem::replace(&mut row, Vec::with_capacity(cols));
                out.push(ScrollbackLine {
                    cells,
                    wrapped: true,
                });
            }
            row.push(cell);
        }
        // The last line may go on on the screen, even from a row that is not full.
        out.push(ScrollbackLine {
            cells: row,
            wrapped: goes_on,
        });
    }
    out
}

impl RingScrollback {
    pub fn new(capacity: usize) -> Self {
        let initial_hot_cap = capacity.min(HOT_TIER_LINES + COLD_BLOCK_SIZE);
        Self {
            hot: VecDeque::with_capacity(initial_hot_cap),
            cold_blocks: VecDeque::new(),
            cold_line_count: 0,
            cold_head_offset: 0,
            capacity,
            next_block_id: 1,
            decoded_cache: Mutex::new(None),
        }
    }

    pub fn push(&mut self, mut line: ScrollbackLine) {
        if self.capacity == 0 {
            return;
        }
        line.trim();
        self.hot.push_back(line);

        // Spill oldest COLD_BLOCK_SIZE lines from hot tier to zstd-compressed cold tier.
        if self.capacity > HOT_TIER_LINES && self.hot.len() >= HOT_TIER_LINES + COLD_BLOCK_SIZE {
            self.compress_oldest(COLD_BLOCK_SIZE);
        }

        // Enforce capacity in amortized O(1) via cold_head_offset.
        while self.len() > self.capacity {
            if !self.cold_blocks.is_empty() {
                self.evict_oldest_cold_line();
            } else {
                self.hot.pop_front();
            }
        }
    }

    /// Move the oldest COUNT lines of the hot tier to the cold one.
    fn compress_oldest(&mut self, count: usize) -> bool {
        let chunk: Vec<ScrollbackLine> = self.hot.drain(..count).collect();
        let raw = encode_lines(&chunk);
        let Ok(mut compressed) = zstd::bulk::compress(&raw, ZSTD_COMPRESSION_LEVEL) else {
            // Should not happen; restore lines to front of hot tier.
            for l in chunk.into_iter().rev() {
                self.hot.push_front(l);
            }
            return false;
        };
        // It has room for data that cannot be compressed.
        compressed.shrink_to_fit();
        let id = self.next_block_id;
        self.next_block_id = self.next_block_id.wrapping_add(1);
        self.cold_blocks.push_back(CompressedBlock {
            id,
            data: compressed,
            line_count: chunk.len(),
            uncompressed_bytes: raw.len(),
        });
        self.cold_line_count += chunk.len();
        true
    }

    /// Compress all lines, when no more are expected.
    pub fn compress_all(&mut self) {
        while !self.hot.is_empty() && self.compress_oldest(self.hot.len().min(COLD_BLOCK_SIZE)) {}
        self.hot.shrink_to_fit();
        *self.decoded_cache.lock() = None;
    }

    fn evict_oldest_cold_line(&mut self) {
        self.cold_head_offset += 1;
        self.cold_line_count -= 1;
        if let Some(front) = self.cold_blocks.front() {
            if self.cold_head_offset >= front.line_count {
                let dropped = self.cold_blocks.pop_front().unwrap();
                self.cold_head_offset = 0;
                let mut cache = self.decoded_cache.lock();
                if cache.as_ref().is_some_and(|(id, _)| *id == dropped.id) {
                    *cache = None;
                }
            }
        }
    }

    pub fn pop(&mut self) -> Option<ScrollbackLine> {
        if let Some(line) = self.hot.pop_back() {
            return Some(line);
        }

        // Hot tier is empty: promote the newest cold block back into hot tier.
        let block = self.cold_blocks.pop_back()?;
        let is_only_block = self.cold_blocks.is_empty();
        let skip = if is_only_block {
            let s = self.cold_head_offset;
            self.cold_head_offset = 0;
            s
        } else {
            0
        };
        let effective_count = block.line_count.saturating_sub(skip);
        self.cold_line_count = self.cold_line_count.saturating_sub(effective_count);

        {
            let mut cache = self.decoded_cache.lock();
            if cache.as_ref().is_some_and(|(id, _)| *id == block.id) {
                *cache = None;
            }
        }

        let raw = zstd::bulk::decompress(&block.data, block.uncompressed_bytes).ok()?;
        let mut lines = decode_lines(&raw)?;
        if skip > 0 && skip <= lines.len() {
            lines.drain(..skip);
        }
        let newest = lines.pop();
        self.hot.extend(lines);
        newest
    }

    /// Borrow a line in the hot tier (`index = 0` is newest).
    /// Returns `None` if `index` is out of bounds or resides in the compressed cold tier;
    /// use [`Self::get_line`] for transparent access across both hot and cold tiers.
    pub fn get(&self, index: usize) -> Option<&ScrollbackLine> {
        if index < self.hot.len() {
            let hot_idx = self.hot.len() - 1 - index;
            self.hot.get(hot_idx)
        } else {
            None
        }
    }

    /// Transparently fetch a line from either the hot tier or the zstd-compressed cold tier.
    /// `index = 0` is the newest line; `index = self.len() - 1` is the oldest line.
    pub fn get_line(&self, index: usize) -> Option<ScrollbackLine> {
        let total = self.len();
        if index >= total {
            return None;
        }
        if index < self.hot.len() {
            let hot_idx = self.hot.len() - 1 - index;
            return self.hot.get(hot_idx).cloned();
        }

        // Convert newest-relative index into oldest-relative index inside the cold tier.
        let oldest_idx = total - 1 - index;
        self.get_cold_by_oldest_index(oldest_idx)
    }

    fn get_cold_by_oldest_index(&self, oldest_idx: usize) -> Option<ScrollbackLine> {
        let mut remaining = oldest_idx;
        for (block_i, block) in self.cold_blocks.iter().enumerate() {
            let skip = if block_i == 0 { self.cold_head_offset } else { 0 };
            let effective_len = block.line_count.saturating_sub(skip);
            if remaining < effective_len {
                let in_block_idx = skip + remaining;
                return self
                    .with_decoded_block(block, |lines| lines.get(in_block_idx).cloned())
                    .flatten();
            }
            remaining -= effective_len;
        }
        None
    }

    fn with_decoded_block<R>(
        &self,
        block: &CompressedBlock,
        f: impl FnOnce(&[ScrollbackLine]) -> R,
    ) -> Option<R> {
        let mut cache = self.decoded_cache.lock();
        let needs_decode = !cache.as_ref().is_some_and(|(id, _)| *id == block.id);
        if needs_decode {
            let raw = zstd::bulk::decompress(&block.data, block.uncompressed_bytes).ok()?;
            let lines = decode_lines(&raw)?;
            *cache = Some((block.id, lines));
        }
        let (_, ref lines) = cache.as_ref()?;
        Some(f(lines))
    }

    pub fn len(&self) -> usize {
        self.cold_line_count + self.hot.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Remove and return the newest line from the scrollback buffer (used on
    /// terminal height grow / `ScrollbackPop` so pulled-back lines are not duplicated).
    pub fn pop_newest(&mut self) -> Option<ScrollbackLine> {
        if let Some(line) = self.hot.pop_back() {
            return Some(line);
        }
        // If hot is empty, pull from the newest cold block.
        while let Some(block) = self.cold_blocks.pop_back() {
            let skip = if self.cold_blocks.is_empty() {
                self.cold_head_offset
            } else {
                0
            };
            let effective_len = block.line_count.saturating_sub(skip);
            self.cold_line_count = self.cold_line_count.saturating_sub(effective_len);
            if self.cold_blocks.is_empty() {
                self.cold_head_offset = 0;
            }
            if effective_len == 0 {
                continue;
            }
            if let Ok(raw) = zstd::bulk::decompress(&block.data, block.uncompressed_bytes) {
                if let Some(mut lines) = decode_lines(&raw) {
                    if skip > 0 && skip <= lines.len() {
                        lines.drain(..skip);
                    }
                    let popped = lines.pop();
                    for line in lines {
                        self.hot.push_back(line);
                    }
                    *self.decoded_cache.lock() = None;
                    return popped;
                }
            }
        }
        None
    }

    /// Return `[start .. start + count)` ordered oldest-first (`0` = oldest line).
    pub fn get_oldest_range(&self, start: usize, count: usize) -> Vec<ScrollbackLine> {
        let total = self.len();
        if start >= total || count == 0 {
            return Vec::new();
        }
        let end = start.saturating_add(count).min(total);
        let mut result = Vec::with_capacity(end - start);

        // 1. Read any portion residing in cold_blocks (each touched block decompressed once).
        if start < self.cold_line_count {
            let cold_end = end.min(self.cold_line_count);
            let mut block_start = 0usize;
            for (block_i, block) in self.cold_blocks.iter().enumerate() {
                let skip = if block_i == 0 { self.cold_head_offset } else { 0 };
                let effective_len = block.line_count.saturating_sub(skip);
                let block_end = block_start + effective_len;

                if block_end > start && block_start < cold_end {
                    let lo = start.max(block_start) - block_start;
                    let hi = cold_end.min(block_end) - block_start;
                    let _ = self.with_decoded_block(block, |lines| {
                        for idx in (skip + lo)..(skip + hi) {
                            if let Some(line) = lines.get(idx) {
                                result.push(line.clone());
                            }
                        }
                    });
                }
                block_start = block_end;
                if block_start >= cold_end {
                    break;
                }
            }
        }

        // 2. Read any remaining portion from hot tier.
        if end > self.cold_line_count {
            let hot_start = start.saturating_sub(self.cold_line_count);
            let hot_end = (end - self.cold_line_count).min(self.hot.len());
            for idx in hot_start..hot_end {
                if let Some(line) = self.hot.get(idx) {
                    result.push(line.clone());
                }
            }
        }

        result
    }

    pub fn clear(&mut self) {
        self.hot.clear();
        self.cold_blocks.clear();
        self.cold_line_count = 0;
        self.cold_head_offset = 0;
        *self.decoded_cache.lock() = None;
    }

    /// Push a batch of lines, skipping oldest lines that would be immediately evicted
    /// when the batch exceeds `capacity`. Returns how many lines were kept.
    pub fn push_batch(&mut self, mut lines: Vec<ScrollbackLine>) -> usize {
        if self.capacity == 0 || lines.is_empty() {
            return 0;
        }
        if lines.len() >= self.capacity {
            self.clear();
            let drop_count = lines.len() - self.capacity;
            let kept = self.capacity;
            for line in lines.drain(drop_count..) {
                self.push(line);
            }
            kept
        } else {
            let count = lines.len();
            for line in lines {
                self.push(line);
            }
            count
        }
    }

    /// Clone and push a slice of lines, skipping any leading lines beyond `capacity`.
    pub fn push_batch_slice(&mut self, lines: &[ScrollbackLine]) -> usize {
        if self.capacity == 0 || lines.is_empty() {
            return 0;
        }
        if lines.len() >= self.capacity {
            self.clear();
            let tail = &lines[lines.len() - self.capacity..];
            for line in tail {
                self.push(line.clone());
            }
            tail.len()
        } else {
            for line in lines {
                self.push(line.clone());
            }
            lines.len()
        }
    }

    pub fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        if capacity == 0 {
            self.clear();
            return;
        }
        while self.len() > capacity {
            if !self.cold_blocks.is_empty() {
                self.evict_oldest_cold_line();
            } else {
                self.hot.pop_front();
            }
        }
    }

    /// Remove and return all lines in oldest-first order across cold and hot tiers.
    pub fn drain_all(&mut self) -> Vec<ScrollbackLine> {
        let mut out = Vec::with_capacity(self.len());
        let mut blocks = std::mem::take(&mut self.cold_blocks);
        let mut first = true;
        while let Some(block) = blocks.pop_front() {
            let skip = if first { self.cold_head_offset } else { 0 };
            first = false;
            if let Ok(raw) = zstd::bulk::decompress(&block.data, block.uncompressed_bytes) {
                if let Some(mut lines) = decode_lines(&raw) {
                    if skip < lines.len() {
                        out.extend(lines.drain(skip..));
                    }
                }
            }
        }
        self.cold_line_count = 0;
        self.cold_head_offset = 0;
        *self.decoded_cache.lock() = None;
        out.extend(self.hot.drain(..));
        out
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of zstd-compressed cold blocks currently stored.
    pub fn cold_block_count(&self) -> usize {
        self.cold_blocks.len()
    }

    /// Total compressed byte size of the cold tier.
    pub fn compressed_bytes(&self) -> usize {
        self.cold_blocks.iter().map(|b| b.data.len()).sum()
    }

    /// Total uncompressed serialized byte size of the cold tier.
    pub fn uncompressed_cold_bytes(&self) -> usize {
        self.cold_blocks.iter().map(|b| b.uncompressed_bytes).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drain_all_and_set_capacity_preserve_order_and_wrap_across_cold_tier() {
        let cap = HOT_TIER_LINES + 2 * COLD_BLOCK_SIZE;
        let total = cap + 300;
        let mut ring = RingScrollback::new(cap);
        for i in 0..total {
            let text = format!("L{i:04}");
            let cells = text.chars().map(Cell::new).collect();
            ring.push(ScrollbackLine {
                cells,
                wrapped: i % 3 == 0,
            });
        }
        // Pushing `total` lines into `cap` forces cold compression and partial cold eviction.
        assert_eq!(ring.len(), cap);
        assert!(ring.cold_block_count() > 0);

        let shrunk = cap - 200;
        ring.set_capacity(shrunk);
        assert_eq!(ring.len(), shrunk);

        let drained = ring.drain_all();
        assert!(ring.is_empty());
        assert_eq!(drained.len(), shrunk);
        let first_expected = total - shrunk;
        for (idx, line) in drained.iter().enumerate() {
            let expected_i = first_expected + idx;
            let text: String = line.cells.iter().map(|c| c.char()).collect();
            assert_eq!(text, format!("L{expected_i:04}"));
            assert_eq!(line.wrapped, expected_i % 3 == 0);
        }

        ring.set_capacity(0);
        ring.push(ScrollbackLine::new(4));
        assert!(ring.is_empty());
    }

    #[test]
    fn lines_are_kept_without_their_empty_end() {
        let mut cells = vec![Cell::unwritten(); 200];
        cells[1] = Cell::new('x');
        let mut colored = cells.clone();
        colored[9].bg = Color::Indexed(1);
        let mut ring = RingScrollback::new(10);
        for (cells, wrapped, kept) in
            [(cells.clone(), false, 2), (colored, false, 10), (cells, true, 200)]
        {
            ring.push(ScrollbackLine { cells: cells.clone(), wrapped });
            let line = ring.get(0).expect("line");
            assert_eq!(line.cells, cells[..kept]);
            assert_eq!(line.cells.capacity(), kept);
        }
    }

    #[test]
    fn compress_all_keeps_the_lines() {
        let line = |i: usize| {
            let mut cell = Cell::unwritten();
            cell.chars[0] = char::from_u32(0xac00 + i as u32).expect("char");
            cell.char_count = 1;
            ScrollbackLine { cells: vec![cell; 100], wrapped: i % 3 == 0 }
        };
        let mut ring = RingScrollback::new(2000);
        for i in 0..2500 {
            ring.push(line(i));
        }
        ring.compress_all();
        assert_eq!((ring.len(), ring.hot.capacity()), (2000, 0));
        assert!(ring.compressed_bytes() < 200_000, "{}", ring.compressed_bytes());
        let reserved: usize = ring.cold_blocks.iter().map(|b| b.data.capacity()).sum();
        assert!(reserved < 200_000, "{reserved}");
        ring.push(line(2500));
        let lines = ring.get_oldest_range(0, 5000);
        assert_eq!(lines.len(), 2000);
        for (i, got) in lines.iter().enumerate() {
            assert_eq!(got.cells[99].chars[0], line(501 + i).cells[0].chars[0]);
            assert_eq!(got.wrapped, (501 + i) % 3 == 0);
        }
    }

    #[test]
    fn test_ring_buffer_push_pop() {
        let mut rb = RingScrollback::new(3);

        let line1 = ScrollbackLine::new(10);
        let line2 = ScrollbackLine::new(10);
        let line3 = ScrollbackLine::new(10);

        rb.push(line1);
        assert_eq!(rb.len(), 1);

        rb.push(line2);
        assert_eq!(rb.len(), 2);

        rb.push(line3);
        assert_eq!(rb.len(), 3);

        let _ = rb.pop();
        assert_eq!(rb.len(), 2);
    }

    #[test]
    fn test_ring_buffer_overflow() {
        let mut rb = RingScrollback::new(2);

        rb.push(ScrollbackLine::new(10));
        rb.push(ScrollbackLine::new(10));
        rb.push(ScrollbackLine::new(10));

        assert_eq!(rb.len(), 2);
    }

    #[test]
    fn test_ring_buffer_get() {
        let mut rb = RingScrollback::new(10);

        for i in 0..5 {
            let mut line = ScrollbackLine::new(10);
            line.cells[0].chars[0] = char::from_digit(i as u32, 10).unwrap();
            rb.push(line);
        }

        assert_eq!(rb.get(0).unwrap().cells[0].chars[0], '4');
        assert_eq!(rb.get(1).unwrap().cells[0].chars[0], '3');
        assert_eq!(rb.get(4).unwrap().cells[0].chars[0], '0');
    }

    #[test]
    fn test_get_oldest_range_ordering() {
        let mut rb = RingScrollback::new(5);
        for i in 0..5 {
            let mut line = ScrollbackLine::new(1);
            line.cells[0].chars[0] = char::from_digit(i as u32, 10).unwrap();
            rb.push(line);
        }

        let slice = rb.get_oldest_range(1, 3);
        let chars: Vec<char> = slice.iter().map(|l| l.cells[0].chars[0]).collect();
        assert_eq!(chars, vec!['1', '2', '3']);
    }

    fn make_tagged_line(tag: usize, cols: usize) -> ScrollbackLine {
        use crate::backend::{Color, UnderlineStyle};

        let mut cells = Vec::with_capacity(cols);
        let text = format!(
            "[line {:05}] cargo build --release --features backend-libvtermrs,backend-ghostty",
            tag
        );
        let chars: Vec<char> = text.chars().collect();
        for col in 0..cols {
            let ch = chars.get(col).copied().unwrap_or(' ');
            let mut cell = Cell::new(ch);
            if col == 0 {
                cell.fg = Color::Rgb((tag % 256) as u8, ((tag / 3) % 256) as u8, 200);
                cell.bg = Color::Indexed((tag % 256) as u8);
                cell.attrs = CellAttrs::BOLD | CellAttrs::UNDERLINE;
                cell.underline_style = UnderlineStyle::Curly;
                cell.underline_color = Some(Color::Rgb(255, 128, 0));
            } else if col == 1 && tag % 2 == 0 {
                // Wide CJK / Korean cell + continuation cell
                cell.chars[0] = '한';
                cell.char_count = 1;
                cell.width = 2;
            } else if col == 2 && tag % 2 == 0 {
                cell.chars[0] = '\0';
                cell.char_count = 0;
                cell.width = 0;
            } else if col == 3 {
                // Combining character sequence
                cell.chars[0] = 'e';
                cell.chars[1] = '\u{0301}';
                cell.char_count = 2;
                cell.width = 1;
                cell.attrs = CellAttrs::ITALIC | CellAttrs::STRIKE | CellAttrs::OVERLINE;
            }
            cells.push(cell);
        }
        ScrollbackLine {
            cells,
            wrapped: tag % 3 == 0,
        }
    }

    fn extract_tag(line: &ScrollbackLine) -> usize {
        // "[line XXXXX]" -> indices 6..11 (note: col 1..2 may be wide char when tag is even,
        // so check col 6..11 which is always ASCII digits).
        let digits: String = line.cells[6..11].iter().map(|c| c.chars[0]).collect();
        digits.parse::<usize>().expect("valid 5-digit tag")
    }

    #[test]
    fn test_zstd_cold_tier_roundtrip_fidelity() {
        let mut rb = RingScrollback::new(5_000);
        let total = 2_000;
        let expected: Vec<ScrollbackLine> = (0..total).map(|i| make_tagged_line(i, 80)).collect();
        for line in &expected {
            rb.push(line.clone());
        }

        assert_eq!(rb.len(), total);
        assert!(
            rb.cold_block_count() > 0,
            "expected lines beyond hot tier to spill into zstd cold blocks"
        );

        // Check every single line from newest (0) to oldest (total - 1)
        for rev_idx in 0..total {
            let orig_idx = total - 1 - rev_idx;
            let got = rb.get_line(rev_idx).expect("line must exist");
            let want = &expected[orig_idx];
            assert_eq!(got.wrapped, want.wrapped, "wrapped mismatch at {}", orig_idx);
            assert_eq!(got.cells.len(), want.cells.len());
            for (c_idx, (g, w)) in got.cells.iter().zip(want.cells.iter()).enumerate() {
                assert_eq!(g.chars, w.chars, "chars mismatch at line {} col {}", orig_idx, c_idx);
                assert_eq!(g.char_count, w.char_count);
                assert_eq!(g.width, w.width);
                assert_eq!(g.fg, w.fg);
                assert_eq!(g.bg, w.bg);
                assert_eq!(g.attrs, w.attrs);
                assert_eq!(g.underline_style, w.underline_style);
                assert_eq!(g.underline_color, w.underline_color);
            }
        }
    }

    #[test]
    fn test_zstd_compression_ratio() {
        let mut rb = RingScrollback::new(10_000);
        for i in 0..3_000 {
            rb.push(make_tagged_line(i, 80));
        }

        assert_eq!(rb.len(), 3_000);
        assert!(rb.cold_block_count() >= 4);
        let raw = rb.uncompressed_cold_bytes();
        let comp = rb.compressed_bytes();
        let ratio = raw as f64 / comp as f64;
        println!(
            "zstd cold tier (3000 lines, {} blocks): raw={} bytes -> compressed={} bytes ({:.2}x, -{:.1}%)",
            rb.cold_block_count(),
            raw,
            comp,
            ratio,
            (1.0 - comp as f64 / raw as f64) * 100.0
        );
        assert!(raw > 0 && comp > 0);
        assert!(
            comp * 5 < raw,
            "expected >=5x zstd compression ratio, got raw={} comp={} ({:.2}x)",
            raw,
            comp,
            raw as f64 / comp as f64
        );
    }

    #[test]
    fn test_zstd_get_oldest_range_across_cold_and_hot() {
        let mut rb = RingScrollback::new(5_000);
        for i in 0..2_000 {
            rb.push(make_tagged_line(i, 20));
        }

        // Pure cold, multi-block cold, cold->hot boundary, pure hot
        for &(start, count) in &[(0, 10), (250, 20), (700, 600), (1500, 100), (1990, 50)] {
            let slice = rb.get_oldest_range(start, count);
            let expected_len = count.min(2_000 - start);
            assert_eq!(slice.len(), expected_len);
            for (offset, line) in slice.iter().enumerate() {
                assert_eq!(extract_tag(line), start + offset);
            }
        }
    }

    #[test]
    fn test_zstd_pop_promotes_cold_blocks() {
        let mut rb = RingScrollback::new(5_000);
        let total = 1_500;
        for i in 0..total {
            rb.push(make_tagged_line(i, 20));
        }
        assert!(rb.cold_block_count() > 0);

        for expected_tag in (0..total).rev() {
            let line = rb.pop().expect("must pop line");
            assert_eq!(extract_tag(&line), expected_tag);
        }
        assert!(rb.is_empty());
        assert_eq!(rb.cold_block_count(), 0);
        assert!(rb.pop().is_none());
    }

    #[test]
    fn test_zstd_capacity_eviction_across_cold_blocks() {
        let mut rb = RingScrollback::new(2_000);
        for i in 0..3_500 {
            rb.push(make_tagged_line(i, 20));
        }

        assert_eq!(rb.len(), 2_000);
        // Oldest surviving line is 1500, newest is 3499
        let oldest = rb.get_oldest_range(0, 1);
        assert_eq!(oldest.len(), 1);
        assert_eq!(extract_tag(&oldest[0]), 1_500);

        let newest = rb.get_line(0).expect("newest line");
        assert_eq!(extract_tag(&newest), 3_499);

        let oldest_via_get_line = rb.get_line(1_999).expect("oldest via get_line");
        assert_eq!(extract_tag(&oldest_via_get_line), 1_500);
        assert!(rb.get_line(2_000).is_none());

        rb.clear();
        assert_eq!(rb.len(), 0);
        assert_eq!(rb.cold_block_count(), 0);
        assert_eq!(rb.compressed_bytes(), 0);
    }
}
