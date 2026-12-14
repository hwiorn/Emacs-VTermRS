use std::os::raw::{c_char, c_int, c_void};

#[repr(C)]
pub struct VTerm {
    _private: [u8; 0],
}
#[repr(C)]
pub struct VTermState {
    _private: [u8; 0],
}
#[repr(C)]
pub struct VTermScreen {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum VTermKey {
    VTERM_KEY_NONE = 0,
    VTERM_KEY_ENTER = 1,
    VTERM_KEY_TAB = 2,
    VTERM_KEY_BACKSPACE = 3,
    VTERM_KEY_ESCAPE = 4,
    VTERM_KEY_UP = 5,
    VTERM_KEY_DOWN = 6,
    VTERM_KEY_LEFT = 7,
    VTERM_KEY_RIGHT = 8,
    VTERM_KEY_INS = 9,
    VTERM_KEY_DEL = 10,
    VTERM_KEY_HOME = 11,
    VTERM_KEY_END = 12,
    VTERM_KEY_PAGEUP = 13,
    VTERM_KEY_PAGEDOWN = 14,
    VTERM_KEY_FUNCTION_0 = 256,
    VTERM_KEY_KP_0 = 512,
}

impl VTermKey {
    pub fn function(n: u8) -> c_int {
        (VTermKey::VTERM_KEY_FUNCTION_0 as c_int) + (n as c_int)
    }

    pub fn keypad(n: u8) -> c_int {
        (VTermKey::VTERM_KEY_KP_0 as c_int) + (n as c_int)
    }
}

pub type VTermModifier = c_int;
pub const VTERM_MOD_NONE: VTermModifier = 0;
pub const VTERM_MOD_SHIFT: VTermModifier = 1 << 0;
pub const VTERM_MOD_ALT: VTermModifier = 1 << 1;
pub const VTERM_MOD_CTRL: VTermModifier = 1 << 2;

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct VTermPos {
    pub row: c_int,
    pub col: c_int,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct VTermRect {
    pub start_row: c_int,
    pub end_row: c_int,
    pub start_col: c_int,
    pub end_col: c_int,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub union VTermColor {
    pub type_: u8,
    pub rgb: VTermColorRgb,
    pub indexed: VTermColorIndexed,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct VTermColorRgb {
    pub type_: u8,
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct VTermColorIndexed {
    pub type_: u8,
    pub idx: u8,
}

impl std::fmt::Debug for VTermColor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        unsafe {
            f.debug_struct("VTermColor")
                .field("type_", &self.type_)
                .finish()
        }
    }
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct VTermScreenCell {
    pub chars: [u32; 6],
    pub width: c_char,
    pub attrs: VTermScreenCellAttrs,
    pub fg: VTermColor,
    pub bg: VTermColor,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct VTermScreenCellAttrs {
    bits: u32,
}

impl VTermScreenCellAttrs {
    pub fn from_bits(bits: u32) -> Self {
        Self { bits }
    }
    pub fn bold(&self) -> bool {
        (self.bits & 0x1) != 0
    }
    pub fn underline(&self) -> u8 {
        ((self.bits >> 1) & 0x3) as u8
    }
    pub fn italic(&self) -> bool {
        ((self.bits >> 3) & 0x1) != 0
    }
    pub fn blink(&self) -> bool {
        ((self.bits >> 4) & 0x1) != 0
    }
    pub fn reverse(&self) -> bool {
        ((self.bits >> 5) & 0x1) != 0
    }
    pub fn conceal(&self) -> bool {
        ((self.bits >> 6) & 0x1) != 0
    }
    pub fn strike(&self) -> bool {
        ((self.bits >> 7) & 0x1) != 0
    }
    pub fn font(&self) -> u8 {
        ((self.bits >> 8) & 0xf) as u8
    }
    pub fn dwl(&self) -> bool {
        ((self.bits >> 12) & 0x1) != 0
    }
    pub fn dhl(&self) -> u8 {
        ((self.bits >> 13) & 0x3) as u8
    }
    pub fn small(&self) -> bool {
        ((self.bits >> 15) & 0x1) != 0
    }
    pub fn baseline(&self) -> u8 {
        ((self.bits >> 16) & 0x3) as u8
    }
}

pub const VTERM_DAMAGE_CELL: c_int = 0;
pub const VTERM_DAMAGE_ROW: c_int = 1;
pub const VTERM_DAMAGE_SCREEN: c_int = 2;
pub const VTERM_DAMAGE_SCROLL: c_int = 3;

// VTermProp constants
pub const VTERM_PROP_CURSORVISIBLE: c_int = 1;
pub const VTERM_PROP_CURSORBLINK: c_int = 2;
pub const VTERM_PROP_ALTSCREEN: c_int = 3;
pub const VTERM_PROP_TITLE: c_int = 4;
pub const VTERM_PROP_ICONNAME: c_int = 5;
pub const VTERM_PROP_REVERSE: c_int = 6;
pub const VTERM_PROP_CURSORSHAPE: c_int = 7;
pub const VTERM_PROP_MOUSE: c_int = 8;
pub const VTERM_PROP_FOCUSREPORT: c_int = 9;

// Cursor shapes
pub const VTERM_PROP_CURSORSHAPE_BLOCK: c_int = 1;
pub const VTERM_PROP_CURSORSHAPE_UNDERLINE: c_int = 2;
pub const VTERM_PROP_CURSORSHAPE_BAR_LEFT: c_int = 3;

#[repr(C)]
pub struct VTermScreenCallbacks {
    pub damage: Option<unsafe extern "C" fn(rect: VTermRect, user: *mut c_void) -> c_int>,
    pub moverect:
        Option<unsafe extern "C" fn(dest: VTermRect, src: VTermRect, user: *mut c_void) -> c_int>,
    pub movecursor: Option<
        unsafe extern "C" fn(
            pos: VTermPos,
            oldpos: VTermPos,
            visible: c_int,
            user: *mut c_void,
        ) -> c_int,
    >,
    pub settermprop:
        Option<unsafe extern "C" fn(prop: c_int, val: *mut VTermValue, user: *mut c_void) -> c_int>,
    pub bell: Option<unsafe extern "C" fn(user: *mut c_void) -> c_int>,
    pub resize: Option<unsafe extern "C" fn(rows: c_int, cols: c_int, user: *mut c_void) -> c_int>,
    pub sb_pushline: Option<
        unsafe extern "C" fn(
            cols: c_int,
            cells: *const VTermScreenCell,
            user: *mut c_void,
        ) -> c_int,
    >,
    pub sb_popline: Option<
        unsafe extern "C" fn(cols: c_int, cells: *mut VTermScreenCell, user: *mut c_void) -> c_int,
    >,
    pub sb_clear: Option<unsafe extern "C" fn(user: *mut c_void) -> c_int>,
}

#[repr(C)]
pub union VTermValue {
    pub boolean: c_int,
    pub number: c_int,
    pub string: VTermStringFragment,
    pub color: VTermColor,
}

#[repr(C)]
#[derive(Debug, Copy, Clone)]
pub struct VTermStringFragment {
    pub str_: *const c_char,
    /// Packed C bitfield: `size_t len:30; bool initial:1; bool final:1;`
    pub bits: usize,
}

impl VTermStringFragment {
    #[inline]
    pub fn len(&self) -> usize {
        self.bits & ((1usize << 30) - 1)
    }

    #[inline]
    pub fn is_initial(&self) -> bool {
        ((self.bits >> 30) & 1) != 0
    }

    #[inline]
    pub fn is_final(&self) -> bool {
        ((self.bits >> 31) & 1) != 0
    }
}

#[link(name = "vterm")]
unsafe extern "C" {
    pub fn vterm_new(rows: c_int, cols: c_int) -> *mut VTerm;
    pub fn vterm_free(vt: *mut VTerm);
    pub fn vterm_get_size(vt: *mut VTerm, rowsp: *mut c_int, colsp: *mut c_int);
    pub fn vterm_set_size(vt: *mut VTerm, rows: c_int, cols: c_int);
    pub fn vterm_set_utf8(vt: *mut VTerm, is_utf8: c_int);

    pub fn vterm_input_write(vt: *mut VTerm, bytes: *const c_char, len: usize) -> usize;
    pub fn vterm_output_read(vt: *mut VTerm, buffer: *mut c_char, len: usize) -> usize;
    pub fn vterm_output_get_buffer_current(vt: *mut VTerm) -> usize;

    pub fn vterm_obtain_screen(vt: *mut VTerm) -> *mut VTermScreen;
    pub fn vterm_screen_get_cell(
        screen: *mut VTermScreen,
        pos: VTermPos,
        cell: *mut VTermScreenCell,
    ) -> c_int;
    pub fn vterm_screen_is_eol(screen: *mut VTermScreen, pos: VTermPos) -> c_int;
    pub fn vterm_screen_flush_damage(screen: *mut VTermScreen);
    pub fn vterm_screen_reset(screen: *mut VTermScreen, hard: c_int);
    pub fn vterm_screen_set_callbacks(
        screen: *mut VTermScreen,
        callbacks: *const VTermScreenCallbacks,
        user: *mut c_void,
    );
    pub fn vterm_screen_set_damage_merge(screen: *mut VTermScreen, size: c_int);
    pub fn vterm_screen_enable_altscreen(screen: *mut VTermScreen, altscreen: c_int);

    pub fn vterm_obtain_state(vt: *mut VTerm) -> *mut VTermState;
    pub fn vterm_state_get_cursorpos(state: *mut VTermState, pos: *mut VTermPos);
    pub fn vterm_state_get_default_colors(
        state: *mut VTermState,
        default_fg: *mut VTermColor,
        default_bg: *mut VTermColor,
    );

    pub fn vterm_keyboard_unichar(vt: *mut VTerm, c: u32, modifier: VTermModifier);
    pub fn vterm_keyboard_key(vt: *mut VTerm, key: c_int, modifier: VTermModifier);
    pub fn vterm_keyboard_start_paste(vt: *mut VTerm);
    pub fn vterm_keyboard_end_paste(vt: *mut VTerm);

    pub fn vterm_state_get_palette_color(
        state: *const VTermState,
        index: c_int,
        col: *mut VTermColor,
    );
    pub fn vterm_state_convert_color_to_rgb(state: *const VTermState, col: *mut VTermColor);
}
