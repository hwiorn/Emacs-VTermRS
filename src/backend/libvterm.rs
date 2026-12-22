use super::{
    Cell, CellAttrs, Color, CursorPos, DamageRegion, Modifiers, TermKey, UnderlineStyle, VtBackend,
};
use anyhow::Result;
use parking_lot::RwLock;
use std::os::raw::{c_int, c_void};

#[cfg(feature = "backend-libvterm")]
use super::vterm_ffi as vterm;

use crate::event::{EventSender, TermEvent};
#[cfg(feature = "backend-libvterm")]
use crate::scrollback::{convert_vterm_attrs, RingScrollback, ScrollbackLine};

#[cfg(feature = "backend-libvterm")]
struct CallbackContext {
    state: RwLock<BackendState>,
    event_tx: RwLock<Option<EventSender>>,
    vterm_state: *mut vterm::VTermState,
}

#[cfg(feature = "backend-libvterm")]
struct BackendState {
    damage: DamageRegion,
    cursor: CursorPos,
    title: Option<String>,
    directory: Option<String>,
    is_alt_screen: bool,
    scrollback: RingScrollback,
    is_invalidated: bool,
}

#[cfg(feature = "backend-libvterm")]
pub struct LibvtermBackend {
    vt: *mut vterm::VTerm,
    screen: *mut vterm::VTermScreen,
    #[allow(dead_code)]
    vterm_state: *mut vterm::VTermState,
    ctx: *mut CallbackContext,
    rows: u16,
    cols: u16,
    _callbacks: Box<vterm::VTermScreenCallbacks>,
    palette: [(u8, u8, u8); 256],
}

#[cfg(not(feature = "backend-libvterm"))]
pub struct LibvtermBackend {
    damage: RwLock<DamageRegion>,
    rows: u16,
    cols: u16,
}

unsafe impl Send for LibvtermBackend {}
unsafe impl Sync for LibvtermBackend {}

#[cfg(feature = "backend-libvterm")]
impl LibvtermBackend {
    #[inline]
    fn ctx(&self) -> &CallbackContext {
        unsafe { &*self.ctx }
    }

    fn convert_color_to_rgb(&self, col: &mut vterm::VTermColor) {
        unsafe {
            vterm::vterm_state_convert_color_to_rgb(self.vterm_state, col);
        }
    }

    fn convert_color_with_palette(&self, c: &vterm::VTermColor) -> Color {
        const VTERM_COLOR_IS_INDEXED: u8 = 0x01;
        const VTERM_COLOR_IS_DEFAULT_FG: u8 = 0x02;
        const VTERM_COLOR_IS_DEFAULT_BG: u8 = 0x04;

        unsafe {
            let type_ = c.type_;

            if (type_ & VTERM_COLOR_IS_DEFAULT_FG) != 0 || (type_ & VTERM_COLOR_IS_DEFAULT_BG) != 0
            {
                return Color::Default;
            }

            if (type_ & VTERM_COLOR_IS_INDEXED) != 0 {
                let idx = c.indexed.idx as usize;
                let (r, g, b) = self.palette[idx];
                return Color::Rgb(r, g, b);
            }

            let rgb = c.rgb;
            Color::Rgb(rgb.red, rgb.green, rgb.blue)
        }
    }
}

#[cfg(feature = "backend-libvterm")]
unsafe extern "C" fn damage_callback(rect: vterm::VTermRect, user: *mut c_void) -> c_int {
    if user.is_null() {
        return 0;
    }
    let ctx = unsafe { &*(user as *const CallbackContext) };
    let mut guard = ctx.state.write();

    let start = rect.start_row as u16;
    let end = rect.end_row as u16;

    if guard.damage.end_row > guard.damage.start_row {
        guard.damage.start_row = guard.damage.start_row.min(start);
        guard.damage.end_row = guard.damage.end_row.max(end);
    } else {
        guard.damage.start_row = start;
        guard.damage.end_row = end;
    }
    guard.is_invalidated = true;

    if let Some(ref tx) = *ctx.event_tx.read() {
        let _ = tx.send(TermEvent::Damage {
            start_row: start,
            end_row: end,
        });
    }
    1
}

#[cfg(feature = "backend-libvterm")]
unsafe extern "C" fn moverect_callback(
    dest: vterm::VTermRect,
    src: vterm::VTermRect,
    user: *mut c_void,
) -> c_int {
    if user.is_null() {
        return 0;
    }
    let ctx = unsafe { &*(user as *const CallbackContext) };
    let mut guard = ctx.state.write();

    let start = dest.start_row.min(src.start_row) as u16;
    let end = dest.end_row.max(src.end_row) as u16;

    if guard.damage.end_row > guard.damage.start_row {
        guard.damage.start_row = guard.damage.start_row.min(start);
        guard.damage.end_row = guard.damage.end_row.max(end);
    } else {
        guard.damage.start_row = start;
        guard.damage.end_row = end;
    }
    guard.is_invalidated = true;
    1
}

#[cfg(feature = "backend-libvterm")]
unsafe extern "C" fn movecursor_callback(
    pos: vterm::VTermPos,
    _oldpos: vterm::VTermPos,
    _visible: c_int,
    user: *mut c_void,
) -> c_int {
    if user.is_null() {
        return 0;
    }
    let ctx = unsafe { &*(user as *const CallbackContext) };
    let mut guard = ctx.state.write();

    guard.cursor.row = pos.row as u16;
    guard.cursor.col = pos.col as u16;
    guard.is_invalidated = true;

    if let Some(ref tx) = *ctx.event_tx.read() {
        let _ = tx.send(TermEvent::CursorMoved {
            row: pos.row as u16,
            col: pos.col as u16,
        });
    }
    1
}

#[cfg(feature = "backend-libvterm")]
unsafe extern "C" fn sb_pushline_callback(
    cols: c_int,
    cells: *const vterm::VTermScreenCell,
    user: *mut c_void,
) -> c_int {
    if user.is_null() || cells.is_null() || cols <= 0 {
        return 0;
    }
    let ctx = unsafe { &*(user as *const CallbackContext) };
    let mut guard = ctx.state.write();
    if guard.scrollback.max_lines() == 0 {
        return 1;
    }

    let cells_slice = unsafe { std::slice::from_raw_parts(cells, cols as usize) };
    let line = ScrollbackLine::from_vterm_cells_with_state(cells_slice, ctx.vterm_state);

    if let Some(ref tx) = *ctx.event_tx.read() {
        let _ = tx.send(TermEvent::ScrollbackPush(line.clone()));
    }

    guard.scrollback.push(line);
    1
}

#[cfg(feature = "backend-libvterm")]
unsafe extern "C" fn sb_popline_callback(
    cols: c_int,
    cells: *mut vterm::VTermScreenCell,
    user: *mut c_void,
) -> c_int {
    if user.is_null() || cells.is_null() || cols <= 0 {
        return 0;
    }
    let ctx = unsafe { &*(user as *const CallbackContext) };
    let mut guard = ctx.state.write();

    if let Some(line) = guard.scrollback.pop() {
        line.to_vterm_cells(cells, cols as usize);
        if let Some(ref tx) = *ctx.event_tx.read() {
            let _ = tx.send(TermEvent::ScrollbackPop(1));
        }
        1
    } else {
        0
    }
}

#[cfg(feature = "backend-libvterm")]
unsafe extern "C" fn sb_clear_callback(user: *mut c_void) -> c_int {
    if user.is_null() {
        return 0;
    }
    let ctx = unsafe { &*(user as *const CallbackContext) };
    ctx.state.write().scrollback.clear();
    if let Some(ref tx) = *ctx.event_tx.read() {
        let _ = tx.send(TermEvent::ScrollbackClear);
    }
    1
}

#[cfg(feature = "backend-libvterm")]
unsafe extern "C" fn settermprop_callback(
    prop: c_int,
    val: *mut vterm::VTermValue,
    user: *mut c_void,
) -> c_int {
    if user.is_null() || val.is_null() {
        return 0;
    }
    let ctx = unsafe { &*(user as *const CallbackContext) };
    let val = unsafe { &*val };

    match prop {
        vterm::VTERM_PROP_TITLE => {
            let frag = unsafe { val.string };
            let frag_len = frag.len();
            if !frag.str_.is_null() && frag_len > 0 {
                let slice = unsafe { std::slice::from_raw_parts(frag.str_ as *const u8, frag_len) };
                if let Ok(s) = std::str::from_utf8(slice) {
                    let mut guard = ctx.state.write();
                    if frag.is_initial() {
                        guard.title = Some(String::new());
                    }
                    if let Some(ref mut title) = guard.title {
                        super::push_bounded_title(title, s);
                    }
                    if frag.is_final() {
                        if let Some(ref tx) = *ctx.event_tx.read() {
                            let _ = tx.send(TermEvent::TitleChanged(
                                guard.title.clone().unwrap_or_default(),
                            ));
                        }
                    }
                }
            }
        }
        vterm::VTERM_PROP_CURSORVISIBLE => {
            let visible = unsafe { val.boolean } != 0;
            if let Some(ref tx) = *ctx.event_tx.read() {
                let _ = tx.send(TermEvent::CursorVisibilityChanged(visible));
            }
        }
        vterm::VTERM_PROP_ALTSCREEN => {
            let active = unsafe { val.boolean } != 0;
            ctx.state.write().is_alt_screen = active;
            if let Some(ref tx) = *ctx.event_tx.read() {
                let _ = tx.send(TermEvent::AltScreenChanged(active));
            }
        }
        vterm::VTERM_PROP_REVERSE => {
            let reverse = unsafe { val.boolean } != 0;
            if let Some(ref tx) = *ctx.event_tx.read() {
                let _ = tx.send(TermEvent::ReverseVideoChanged(reverse));
            }
        }
        _ => {}
    }
    1
}

#[cfg(feature = "backend-libvterm")]
unsafe extern "C" fn bell_callback(user: *mut c_void) -> c_int {
    if user.is_null() {
        return 0;
    }
    let ctx = unsafe { &*(user as *const CallbackContext) };
    if let Some(ref tx) = *ctx.event_tx.read() {
        let _ = tx.send(TermEvent::Bell);
    }
    1
}

impl LibvtermBackend {
    pub fn set_event_sender(&self, tx: EventSender) {
        #[cfg(feature = "backend-libvterm")]
        {
            *self.ctx().event_tx.write() = Some(tx);
        }
    }

    pub fn is_invalidated(&self) -> bool {
        #[cfg(feature = "backend-libvterm")]
        {
            self.ctx().state.read().is_invalidated
        }
        #[cfg(not(feature = "backend-libvterm"))]
        false
    }

    pub fn clear_invalidated(&self) {
        #[cfg(feature = "backend-libvterm")]
        {
            self.ctx().state.write().is_invalidated = false;
        }
    }
}

impl VtBackend for LibvtermBackend {
    fn new(rows: u16, cols: u16) -> Result<Self> {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            let vt = vterm::vterm_new(rows as i32, cols as i32);
            vterm::vterm_set_utf8(vt, 1);

            let screen = vterm::vterm_obtain_screen(vt);
            let vterm_state = vterm::vterm_obtain_state(vt);

            let ctx = Box::into_raw(Box::new(CallbackContext {
                state: RwLock::new(BackendState {
                    damage: DamageRegion {
                        start_row: 0,
                        end_row: rows,
                        is_full_redraw: true,
                    },
                    cursor: CursorPos { row: 0, col: 0 },
                    title: None,
                    directory: None,
                    is_alt_screen: false,
                    scrollback: RingScrollback::new(10000),
                    is_invalidated: true,
                }),
                event_tx: RwLock::new(None),
                vterm_state,
            }));

            let callbacks = Box::new(vterm::VTermScreenCallbacks {
                damage: Some(damage_callback),
                moverect: Some(moverect_callback),
                movecursor: Some(movecursor_callback),
                settermprop: Some(settermprop_callback),
                bell: Some(bell_callback),
                resize: None,
                sb_pushline: Some(sb_pushline_callback),
                sb_popline: Some(sb_popline_callback),
                sb_clear: Some(sb_clear_callback),
            });

            vterm::vterm_screen_set_callbacks(screen, callbacks.as_ref(), ctx as *mut c_void);
            vterm::vterm_screen_set_damage_merge(screen, vterm::VTERM_DAMAGE_SCROLL);
            vterm::vterm_screen_enable_altscreen(screen, 1);
            vterm::vterm_screen_reset(screen, 1);

            let mut palette = [(0u8, 0u8, 0u8); 256];
            for i in 0..256 {
                let mut color = vterm::VTermColor {
                    indexed: vterm::VTermColorIndexed {
                        type_: 0x01,
                        idx: i as u8,
                    },
                };
                vterm::vterm_state_convert_color_to_rgb(vterm_state, &mut color);
                palette[i] = (color.rgb.red, color.rgb.green, color.rgb.blue);
            }

            Ok(Self {
                vt,
                screen,
                vterm_state,
                ctx,
                rows,
                cols,
                _callbacks: callbacks,
                palette,
            })
        }
        #[cfg(not(feature = "backend-libvterm"))]
        Ok(Self {
            damage: RwLock::new(DamageRegion::default()),
            rows,
            cols,
        })
    }

    fn process_input(&mut self, data: &[u8]) -> Result<()> {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            vterm::vterm_input_write(self.vt, data.as_ptr() as *const _, data.len());
            vterm::vterm_screen_flush_damage(self.screen);
        }
        Ok(())
    }

    fn get_screen_cell(&self, row: u16, col: u16) -> Cell {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            let mut cell = std::mem::zeroed::<vterm::VTermScreenCell>();
            vterm::vterm_screen_get_cell(
                self.screen,
                vterm::VTermPos {
                    row: row as c_int,
                    col: col as c_int,
                },
                &mut cell,
            );

            let width = cell.width.max(0) as u8;
            let mut chars = ['\0'; 6];
            let mut char_count = 0usize;
            if width > 0 {
                for &cp in &cell.chars {
                    if cp == 0 {
                        break;
                    }
                    if let Some(c) = std::char::from_u32(cp) {
                        if char_count < 6 {
                            chars[char_count] = c;
                            char_count += 1;
                        }
                    }
                }
            }

            let fg = self.convert_color_with_palette(&cell.fg);
            let bg = self.convert_color_with_palette(&cell.bg);
            let attrs = convert_vterm_attrs(&cell.attrs);
            let underline_style = convert_vterm_underline_style(cell.attrs.underline());

            Cell {
                chars,
                char_count: char_count as u8,
                width: cell.width as u8,
                fg,
                bg,
                attrs,
                underline_style,
                underline_color: None,
            }
        }
        #[cfg(not(feature = "backend-libvterm"))]
        Cell::new(' ')
    }

    fn get_cell(&self, row: i32, col: u16) -> Cell {
        #[cfg(feature = "backend-libvterm")]
        {
            if row < 0 {
                let guard = self.ctx().state.read();
                let index = (-row - 1) as usize;

                if let Some(line) = guard.scrollback.get_line(index) {
                    if (col as usize) < line.cells.len() {
                        return line.cells[col as usize].clone();
                    }
                }
                return Cell::new(' ');
            }
            self.get_screen_cell(row as u16, col)
        }
        #[cfg(not(feature = "backend-libvterm"))]
        Cell::new(' ')
    }

    fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            vterm::vterm_set_size(self.vt, rows as i32, cols as i32);
            vterm::vterm_screen_flush_damage(self.screen);
            self.rows = rows;
            self.cols = cols;

            let mut guard = self.ctx().state.write();
            guard.damage.start_row = 0;
            guard.damage.end_row = rows;
            guard.damage.is_full_redraw = true;
            guard.is_invalidated = true;
        }
        #[cfg(not(feature = "backend-libvterm"))]
        {
            self.rows = rows;
            self.cols = cols;
        }
        Ok(())
    }

    fn reflows(&self) -> bool {
        false
    }

    fn get_cursor(&self) -> CursorPos {
        #[cfg(feature = "backend-libvterm")]
        {
            self.ctx().state.read().cursor
        }
        #[cfg(not(feature = "backend-libvterm"))]
        CursorPos { row: 0, col: 0 }
    }

    fn is_eol(&self, row: i32, col: u16) -> bool {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            if row < 0 {
                // For scrollback, we assume not EOL for now, or check the line
                // But libvterm's is_eol checks for empty cells until end of line
                // We can implement it for scrollback line
                let guard = self.ctx().state.read();
                let index = (-row - 1) as usize;
                if let Some(line) = guard.scrollback.get_line(index) {
                    // Check if all cells from col to end are empty
                    if (col as usize) >= line.cells.len() {
                        return true;
                    }
                    // Simple check: if wrapped, it's not EOL unless it's the last part?
                    // Actually is_eol means "rest of line is empty"
                    // We can check cells
                    for i in (col as usize)..line.cells.len() {
                        let ch = line.cells[i].char();
                        if ch != ' ' && ch != '\0' {
                            return false;
                        }
                    }
                    return true;
                }
                return true;
            }

            let pos = vterm::VTermPos {
                row: row as c_int,
                col: col as c_int,
            };
            vterm::vterm_screen_is_eol(self.screen, pos) != 0
        }
        #[cfg(not(feature = "backend-libvterm"))]
        false
    }

    fn get_title(&self) -> Option<String> {
        #[cfg(feature = "backend-libvterm")]
        {
            self.ctx().state.read().title.clone()
        }
        #[cfg(not(feature = "backend-libvterm"))]
        None
    }

    fn get_directory(&self) -> Option<String> {
        #[cfg(feature = "backend-libvterm")]
        {
            self.ctx().state.read().directory.clone()
        }
        #[cfg(not(feature = "backend-libvterm"))]
        None
    }

    fn get_damage(&self) -> DamageRegion {
        #[cfg(feature = "backend-libvterm")]
        {
            self.ctx().state.read().damage.clone()
        }
        #[cfg(not(feature = "backend-libvterm"))]
        self.damage.read().clone()
    }

    fn clear_damage(&mut self) {
        #[cfg(feature = "backend-libvterm")]
        {
            let mut guard = self.ctx().state.write();
            guard.damage.start_row = self.rows;
            guard.damage.end_row = 0;
            guard.damage.is_full_redraw = false;
        }
        #[cfg(not(feature = "backend-libvterm"))]
        {
            let mut guard = self.damage.write();
            guard.start_row = 0;
            guard.end_row = 0;
            guard.is_full_redraw = false;
        }
    }

    fn keyboard_unichar(&mut self, c: char, modifiers: Modifiers) {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            let mods = modifiers_to_vterm(modifiers);
            vterm::vterm_keyboard_unichar(self.vt, c as u32, mods);
        }
    }

    fn keyboard_key(&mut self, key: TermKey, modifiers: Modifiers) {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            let mods = modifiers_to_vterm(modifiers);
            let vkey = termkey_to_vterm(key);
            vterm::vterm_keyboard_key(self.vt, vkey, mods);
        }
    }

    fn keyboard_start_paste(&mut self) {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            vterm::vterm_keyboard_start_paste(self.vt);
        }
    }

    fn keyboard_end_paste(&mut self) {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            vterm::vterm_keyboard_end_paste(self.vt);
        }
    }

    fn output_read(&mut self, buf: &mut [u8]) -> usize {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            vterm::vterm_output_read(self.vt, buf.as_mut_ptr() as *mut _, buf.len())
        }
        #[cfg(not(feature = "backend-libvterm"))]
        0
    }

    fn get_rows(&self) -> u16 {
        self.rows
    }

    fn get_cols(&self) -> u16 {
        self.cols
    }

    fn is_screen_eol(&self, row: u16, col: u16) -> bool {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            let pos = vterm::VTermPos {
                row: row as c_int,
                col: col as c_int,
            };
            vterm::vterm_screen_is_eol(self.screen, pos) != 0
        }
        #[cfg(not(feature = "backend-libvterm"))]
        {
            let _ = (row, col);
            false
        }
    }

    fn is_alt_screen(&self) -> bool {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            (*self.ctx).state.read().is_alt_screen
        }
        #[cfg(not(feature = "backend-libvterm"))]
        {
            false
        }
    }

    fn clear_scrollback(&mut self) {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            (*self.ctx).state.write().scrollback.clear();
        }
    }

    fn set_max_scrollback(&mut self, max_lines: usize) {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            (*self.ctx).state.write().scrollback = RingScrollback::new(max_lines);
        }
        #[cfg(not(feature = "backend-libvterm"))]
        {
            let _ = max_lines;
        }
    }

    fn get_screen_rows_batch(&self, start_row: u16, end_row: u16) -> Vec<Vec<Cell>> {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            let cols = self.cols;
            (start_row..end_row)
                .map(|row| {
                    (0..cols)
                        .map(|col| {
                            let mut cell = std::mem::zeroed::<vterm::VTermScreenCell>();
                            vterm::vterm_screen_get_cell(
                                self.screen,
                                vterm::VTermPos {
                                    row: row as c_int,
                                    col: col as c_int,
                                },
                                &mut cell,
                            );

                            let width = cell.width.max(0) as u8;
                            let mut chars = ['\0'; 6];
                            let mut char_count = 0usize;
                            if width > 0 {
                                for &cp in &cell.chars {
                                    if cp == 0 {
                                        break;
                                    }
                                    if let Some(c) = std::char::from_u32(cp) {
                                        if char_count < 6 {
                                            chars[char_count] = c;
                                            char_count += 1;
                                        }
                                    }
                                }
                            }

                            let fg = self.convert_color_with_palette(&cell.fg);
                            let bg = self.convert_color_with_palette(&cell.bg);
                            let attrs = convert_vterm_attrs(&cell.attrs);
                            let underline_style =
                                convert_vterm_underline_style(cell.attrs.underline());

                            Cell {
                                chars,
                                char_count: char_count as u8,
                                width,
                                fg,
                                bg,
                                attrs,
                                underline_style,
                                underline_color: None,
                            }
                        })
                        .collect()
                })
                .collect()
        }
        #[cfg(not(feature = "backend-libvterm"))]
        {
            let _ = (start_row, end_row);
            Vec::new()
        }
    }
}

#[cfg(feature = "backend-libvterm")]
fn convert_color(c: &vterm::VTermColor) -> Color {
    // From libvterm/include/vterm.h:
    // After vterm_state_convert_color_to_rgb(), type will be RGB (0x00) with actual RGB values
    const VTERM_COLOR_TYPE_MASK: u8 = 0x01;
    const VTERM_COLOR_RGB: u8 = 0x00;
    const VTERM_COLOR_INDEXED: u8 = 0x01;
    const VTERM_COLOR_DEFAULT_FG: u8 = 0x02;
    const VTERM_COLOR_DEFAULT_BG: u8 = 0x04;

    unsafe {
        let type_ = c.type_;

        if (type_ & VTERM_COLOR_DEFAULT_FG) != 0 || (type_ & VTERM_COLOR_DEFAULT_BG) != 0 {
            return Color::Default;
        }

        let color_type = type_ & VTERM_COLOR_TYPE_MASK;
        if color_type == VTERM_COLOR_INDEXED {
            return Color::Indexed(c.indexed.idx);
        }
        if color_type == VTERM_COLOR_RGB {
            let rgb = c.rgb;
            return Color::Rgb(rgb.red, rgb.green, rgb.blue);
        }

        Color::Default
    }
}

#[cfg(feature = "backend-libvterm")]
fn convert_attrs(a: &vterm::VTermScreenCellAttrs) -> CellAttrs {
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
fn convert_vterm_underline_style(underline: u8) -> UnderlineStyle {
    match underline {
        0 => UnderlineStyle::None,
        1 => UnderlineStyle::Single,
        2 => UnderlineStyle::Double,
        3 => UnderlineStyle::Curly,
        _ => UnderlineStyle::Single,
    }
}

#[cfg(feature = "backend-libvterm")]
fn modifiers_to_vterm(m: Modifiers) -> vterm::VTermModifier {
    let mut result = vterm::VTERM_MOD_NONE;
    if m.contains(Modifiers::SHIFT) {
        result |= vterm::VTERM_MOD_SHIFT;
    }
    if m.contains(Modifiers::ALT) {
        result |= vterm::VTERM_MOD_ALT;
    }
    if m.contains(Modifiers::CTRL) {
        result |= vterm::VTERM_MOD_CTRL;
    }
    result
}

#[cfg(feature = "backend-libvterm")]
fn termkey_to_vterm(key: TermKey) -> std::os::raw::c_int {
    use vterm::VTermKey::*;
    match key {
        TermKey::Enter => VTERM_KEY_ENTER as _,
        TermKey::Tab => VTERM_KEY_TAB as _,
        TermKey::Backspace => VTERM_KEY_BACKSPACE as _,
        TermKey::Escape => VTERM_KEY_ESCAPE as _,
        TermKey::Up => VTERM_KEY_UP as _,
        TermKey::Down => VTERM_KEY_DOWN as _,
        TermKey::Left => VTERM_KEY_LEFT as _,
        TermKey::Right => VTERM_KEY_RIGHT as _,
        TermKey::Insert => VTERM_KEY_INS as _,
        TermKey::Delete => VTERM_KEY_DEL as _,
        TermKey::Home => VTERM_KEY_HOME as _,
        TermKey::End => VTERM_KEY_END as _,
        TermKey::PageUp => VTERM_KEY_PAGEUP as _,
        TermKey::PageDown => VTERM_KEY_PAGEDOWN as _,
        TermKey::Function(n) => vterm::VTermKey::function(n),
        TermKey::Keypad(n) => vterm::VTermKey::keypad(n),
        TermKey::KeypadPlus => vterm::VTermKey::keypad(10),
        TermKey::KeypadMinus => vterm::VTermKey::keypad(11),
        TermKey::KeypadMult => vterm::VTermKey::keypad(12),
        TermKey::KeypadDivide => vterm::VTermKey::keypad(13),
        TermKey::KeypadEqual => vterm::VTermKey::keypad(14),
        TermKey::KeypadPeriod => vterm::VTermKey::keypad(15),
        TermKey::KeypadComma => vterm::VTermKey::keypad(16),
        TermKey::KeypadEnter => vterm::VTermKey::keypad(17),
    }
}

impl Drop for LibvtermBackend {
    fn drop(&mut self) {
        #[cfg(feature = "backend-libvterm")]
        unsafe {
            vterm::vterm_free(self.vt);
            let _ = Box::from_raw(self.ctx);
        }
    }
}
