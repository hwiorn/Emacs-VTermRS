use rkyv::{Archive, Deserialize as RkyvDeserialize, Serialize as RkyvSerialize};

use crate::backend::{Cell, CellAttrs, Color, UnderlineStyle};

#[derive(Archive, RkyvSerialize, RkyvDeserialize, Debug, Clone, PartialEq, Eq)]
#[rkyv(compare(PartialEq))]
pub struct BinaryCellAttrs {
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    /// Underline style: 0=None, 1=Single, 2=Double, 3=Curly, 4=Dotted, 5=Dashed
    pub underline_style: u8,
    pub underline_color: Option<BinaryColor>,
    pub blink: bool,
    pub reverse: bool,
    pub strikethrough: bool,
    pub hidden: bool,
}

impl From<CellAttrs> for BinaryCellAttrs {
    fn from(attrs: CellAttrs) -> Self {
        let underline = attrs.contains(CellAttrs::UNDERLINE);
        Self {
            bold: attrs.contains(CellAttrs::BOLD),
            dim: attrs.contains(CellAttrs::DIM),
            italic: attrs.contains(CellAttrs::ITALIC),
            underline,
            underline_style: if underline { 1 } else { 0 },
            underline_color: None,
            blink: attrs.contains(CellAttrs::BLINK),
            reverse: attrs.contains(CellAttrs::REVERSE),
            strikethrough: attrs.contains(CellAttrs::STRIKE),
            hidden: attrs.contains(CellAttrs::CONCEAL),
        }
    }
}

pub fn underline_style_to_u8(style: UnderlineStyle, underline_attr: bool) -> u8 {
    match style {
        UnderlineStyle::None => {
            if underline_attr {
                1
            } else {
                0
            }
        }
        UnderlineStyle::Single => 1,
        UnderlineStyle::Double => 2,
        UnderlineStyle::Curly => 3,
        UnderlineStyle::Dotted => 4,
        UnderlineStyle::Dashed => 5,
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
        let mut attrs: BinaryCellAttrs = cell.attrs.into();
        attrs.underline_style = underline_style_to_u8(cell.underline_style, attrs.underline);
        attrs.underline = attrs.underline || attrs.underline_style > 0;
        attrs.underline_color = cell.underline_color.map(Into::into);
        Self {
            char_code: ch as u32,
            extra_chars,
            fg: cell.fg.into(),
            bg: cell.bg.into(),
            attrs,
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
    ClipboardSet {
        selection: String,
        data: String,
    },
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
    ApplicationCursorKeysChanged(bool),
    KittyKeyboardFlagsChanged(u32),
    CursorShapeChanged(String),
    ClipboardQuery {
        selection: String,
    },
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
