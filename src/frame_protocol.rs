use rkyv::{Archive, Deserialize as RkyvDeserialize, Serialize as RkyvSerialize};

use crate::backend::{Cell, CellAttrs, Color};

#[derive(Archive, RkyvSerialize, RkyvDeserialize, Debug, Clone, PartialEq, Eq)]
#[rkyv(compare(PartialEq))]
pub struct BinaryCellAttrs {
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub blink: bool,
    pub reverse: bool,
    pub strikethrough: bool,
    pub hidden: bool,
}

impl From<CellAttrs> for BinaryCellAttrs {
    fn from(attrs: CellAttrs) -> Self {
        Self {
            bold: attrs.contains(CellAttrs::BOLD),
            dim: attrs.contains(CellAttrs::DIM),
            italic: attrs.contains(CellAttrs::ITALIC),
            underline: attrs.contains(CellAttrs::UNDERLINE),
            blink: attrs.contains(CellAttrs::BLINK),
            reverse: attrs.contains(CellAttrs::REVERSE),
            strikethrough: attrs.contains(CellAttrs::STRIKE),
            hidden: attrs.contains(CellAttrs::CONCEAL),
        }
    }
}

#[derive(Archive, RkyvSerialize, RkyvDeserialize, Debug, Clone, PartialEq, Eq)]
#[rkyv(compare(PartialEq))]
pub enum BinaryColor {
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

impl From<Color> for BinaryColor {
    fn from(color: Color) -> Self {
        match color {
            Color::Default => BinaryColor::Default,
            Color::Indexed(i) => BinaryColor::Indexed(i),
            Color::Rgb(r, g, b) => BinaryColor::Rgb(r, g, b),
        }
    }
}

#[derive(Archive, RkyvSerialize, RkyvDeserialize, Debug, Clone, PartialEq, Eq)]
#[rkyv(compare(PartialEq))]
pub struct BinaryCell {
    pub char_code: u32,
    /// Additional codepoints for combining marks and ZWJ grapheme clusters.
    pub extra_chars: Vec<u32>,
    pub fg: BinaryColor,
    pub bg: BinaryColor,
    pub attrs: BinaryCellAttrs,
    pub width: u8,
}

impl From<Cell> for BinaryCell {
    fn from(cell: Cell) -> Self {
        let ch = match cell.char() {
            '\0' | '\n' | '\r' => ' ',
            c => c,
        };
        let extra_chars = if cell.char_count > 1 {
            cell.chars[1..(cell.char_count as usize).min(cell.chars.len())]
                .iter()
                .map(|&c| c as u32)
                .collect()
        } else {
            Vec::new()
        };
        Self {
            char_code: ch as u32,
            extra_chars,
            fg: cell.fg.into(),
            bg: cell.bg.into(),
            attrs: cell.attrs.into(),
            width: cell.width,
        }
    }
}

#[derive(Archive, RkyvSerialize, RkyvDeserialize, Debug, Clone)]
pub struct BinaryRowData {
    pub index: u16,
    pub hash: u64,
    pub cells: Vec<BinaryCell>,
}

#[derive(Archive, RkyvSerialize, RkyvDeserialize, Debug, Clone)]
pub enum BinaryTermEvent {
    Bell,
    TitleChanged(String),
    DirectoryChanged(String),
    ClipboardSet(String),
    MouseModeChanged {
        mode: u16,
        enabled: bool,
    },
    ProgramStatus {
        state: String,
        kind: Option<String>,
        progress: Option<u8>,
        id: Option<String>,
        app: Option<String>,
        title: Option<String>,
        msg: Option<String>,
    },
    FocusEventsChanged(bool),
    BracketedPasteChanged(bool),
}

#[derive(Archive, RkyvSerialize, RkyvDeserialize, Debug, Clone)]
pub struct BinaryFrameData {
    pub rows: Vec<BinaryRowData>,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub cursor_visible: bool,
    pub title: Option<String>,
    pub directory: Option<String>,
    pub num_rows: u16,
    pub num_cols: u16,
    pub is_full_frame: bool,
    pub events: Vec<BinaryTermEvent>,
}
