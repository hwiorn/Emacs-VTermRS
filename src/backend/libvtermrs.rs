//! libvterm-rs backend - Pure Rust implementation of libvterm.

use super::{
    encode_xterm_key, Cell, CellAttrs, Color, CursorPos, DamageRegion, Modifiers, TermKey,
    UnderlineStyle, VtBackend,
};
use anyhow::Result;

#[cfg(feature = "backend-libvtermrs")]
use libvterm_rs::{
    vterm_input_write, vterm_keyboard_end_paste, vterm_keyboard_key, vterm_keyboard_start_paste,
    vterm_keyboard_unichar, vterm_obtain_screen, vterm_obtain_state, vterm_output_read,
    vterm_screen_enable_altscreen, vterm_screen_enable_reflow, vterm_screen_flush_damage, vterm_screen_get_cell,
    vterm_screen_get_link, vterm_screen_set_link,
    vterm_screen_is_eol, vterm_screen_reset, vterm_screen_set_callbacks, vterm_set_size,
    vterm_set_utf8, vterm_state_get_lineinfo, vterm_state_set_default_colors, VTerm, VTermColor, VTermKey, VTermModifier,
    VTermPos, VTermProp, VTermRect, VTermScreen, VTermScreenCallbacks, VTermScreenCell,
    VTermScreenCellAttrs, VTermState, VTermValue, VTERM_MAX_LINK,
};

use crate::event::{EventSender, TermEvent};
use crate::scrollback::ScrollbackLine;
use parking_lot::{Mutex, RwLock};
use std::collections::VecDeque;
use std::os::raw::{c_char, c_int, c_void};

#[cfg(feature = "backend-libvtermrs")]
const INTERNAL_SCROLLBACK_CAP: usize = 1000;

#[cfg(feature = "backend-libvtermrs")]
struct CallbackContext {
    state: RwLock<BackendState>,
    event_tx: RwLock<Option<EventSender>>,
    vt_state: *mut VTermState,
}

/// Whether the text of the row before ROW goes on in ROW.
#[cfg(feature = "backend-libvtermrs")]
fn row_continues(state: *const VTermState, row: c_int) -> bool {
    // Safety: the pointer is null or valid until the terminal changes.
    unsafe { vterm_state_get_lineinfo(state, row).as_ref() }.is_some_and(|l| l.continuation != 0)
}

#[cfg(feature = "backend-libvtermrs")]
struct BackendState {
    damage: DamageRegion,
    /// The rows that `damage` spans, unless it is a full redraw.
    damaged_rows: std::collections::BTreeSet<u16>,
    cursor: CursorPos,
    is_invalidated: bool,
    alt_screen: bool,
    title: Option<String>,
    title_buf: String,
    scrollback: VecDeque<ScrollbackLine>,
    max_scrollback_cap: usize,
}

#[cfg(feature = "backend-libvtermrs")]
pub struct LibvtermrsBackend {
    lock: Mutex<()>,
    vt: *mut VTerm,
    screen: *mut VTermScreen,
    state: *mut VTermState,
    ctx: *mut CallbackContext,
    rows: u16,
    cols: u16,
    output_buffer: VecDeque<u8>,
    /// The URIs of links. A cell has the index of its one plus 1. Empty ones are
    /// free.
    links: Vec<String>,
    _callbacks: Box<VTermScreenCallbacks>,
}

#[cfg(not(feature = "backend-libvtermrs"))]
pub struct LibvtermrsBackend {
    rows: u16,
    cols: u16,
}

// SAFETY: All FFI calls into `vt`/`screen`/`state` are serialized by `self.lock`.
unsafe impl Send for LibvtermrsBackend {}
unsafe impl Sync for LibvtermrsBackend {}

#[cfg(feature = "backend-libvtermrs")]
impl LibvtermrsBackend {
    fn cell_link(&self, row: u16, col: u16) -> u16 {
        let pos = VTermPos { row: row as c_int, col: col as c_int };
        vterm_screen_get_link(self.screen, pos)
    }

    /// The number for links to URI, or 0 when there are too many others.
    fn link_number(&mut self, uri: &str) -> u16 {
        let find = |links: &[String], uri: &str| links.iter().position(|link| link == uri);
        let max = usize::from(VTERM_MAX_LINK);
        if uri.is_empty() {
            return 0;
        }
        if let Some(index) = find(&self.links, uri) {
            return index as u16 + 1;
        }
        if self.links.len() >= max && find(&self.links, "").is_none() {
            // Forget those that no text on the screen has any more.
            let mut used = vec![false; max + 1];
            for row in 0..self.rows {
                for col in 0..self.cols {
                    used[usize::from(self.cell_link(row, col))] = true;
                }
            }
            for (link, _) in self.links.iter_mut().zip(&used[1..]).filter(|(_, &used)| !used) {
                link.clear();
            }
        }
        if let Some(index) = find(&self.links, "") {
            self.links[index] = uri.to_string();
            return index as u16 + 1;
        }
        if self.links.len() >= max {
            return 0;
        }
        self.links.push(uri.to_string());
        self.links.len() as u16
    }

    #[inline]
    /// Wrap the lines in the scrollback for COLS columns. The screen does the
    /// same for its own when it is resized.
    fn rewrap_history(&self, cols: u16) {
        let mut state = self.ctx().state.write();
        let old: Vec<_> = state.scrollback.drain(..).collect();
        if old.is_empty() {
            return;
        }
        let popped = TermEvent::ScrollbackPop(old.len());
        let new = crate::scrollback::rewrap(old, cols as usize);
        let kept = new.len().min(state.max_scrollback_cap);
        state.scrollback.extend(new[new.len() - kept..].iter().cloned());
        if let Some(ref tx) = *self.ctx().event_tx.read() {
            tx.send(popped);
            tx.send(TermEvent::ScrollbackPushBatch(new));
        }
    }

    fn ctx(&self) -> &CallbackContext {
        unsafe { &*self.ctx }
    }

    pub fn set_event_sender(&mut self, tx: EventSender) {
        let _guard = self.lock.lock();
        *self.ctx().event_tx.write() = Some(tx);
        if self._callbacks.sb_pushline.is_none() {
            self._callbacks.sb_pushline = Some(sb_pushline_callback);
            vterm_screen_set_callbacks(
                self.screen,
                self._callbacks.as_ref(),
                self.ctx as *mut c_void,
            );
        }
    }

    pub fn is_invalidated(&self) -> bool {
        self.ctx().state.read().is_invalidated
    }

    pub fn clear_invalidated(&mut self) {
        self.ctx().state.write().is_invalidated = false;
    }

    pub fn set_default_colors(&mut self, fg: (u8, u8, u8), bg: (u8, u8, u8)) {
        let _guard = self.lock.lock();
        let fg_color = VTermColor::rgb(fg.0, fg.1, fg.2);
        let bg_color = VTermColor::rgb(bg.0, bg.1, bg.2);
        vterm_state_set_default_colors(self.state, &fg_color, &bg_color);
    }

    #[inline]
    fn convert_color(c: &VTermColor) -> Color {
        if c.is_default_fg() || c.is_default_bg() {
            return Color::Default;
        }
        if c.is_indexed() {
            return Color::Indexed(unsafe { c.indexed.idx });
        }
        if c.is_rgb() {
            let (r, g, b) = unsafe { (c.rgb.red, c.rgb.green, c.rgb.blue) };
            return Color::Rgb(r, g, b);
        }
        Color::Default
    }

    #[inline]
    fn cell_from_vterm(cell: &VTermScreenCell) -> Cell {
        let width = cell.width.max(0) as u8;
        if cell.chars[0] == 0
            && width == 1
            && cell.fg.is_default_fg()
            && cell.bg.is_default_bg()
            && !cell.attrs.bold()
            && !cell.attrs.small()
            && !cell.attrs.italic()
            && cell.attrs.underline() == 0
            && !cell.attrs.blink()
            && !cell.attrs.reverse()
            && !cell.attrs.strike()
            && !cell.attrs.overline()
            && !cell.attrs.conceal()
        {
            return Cell {
                chars: ['\0'; 6],
                char_count: 0,
                width: 1,
                fg: Color::Default,
                bg: Color::Default,
                attrs: CellAttrs::empty(),
                underline_style: UnderlineStyle::None,
                underline_color: None,
            };
        }

        let mut chars = ['\0'; 6];
        let mut char_count = 0u8;

        if width > 0 {
            for &ch in cell.chars.iter().take(6) {
                if ch == 0 {
                    break;
                }
                if let Some(c) = char::from_u32(ch) {
                    chars[char_count as usize] = c;
                    char_count += 1;
                }
            }
        }

        let mut attrs = CellAttrs::empty();
        if cell.attrs.bold() {
            attrs.insert(CellAttrs::BOLD);
        }
        if cell.attrs.small() {
            attrs.insert(CellAttrs::DIM);
        }
        if cell.attrs.italic() {
            attrs.insert(CellAttrs::ITALIC);
        }
        let underline_val = cell.attrs.underline();
        let underline_style = UnderlineStyle::from_sgr_param(underline_val as u32);
        if underline_val > 0 {
            attrs.insert(CellAttrs::UNDERLINE);
        }
        if cell.attrs.blink() {
            attrs.insert(CellAttrs::BLINK);
        }
        if cell.attrs.reverse() {
            attrs.insert(CellAttrs::REVERSE);
        }
        if cell.attrs.strike() {
            attrs.insert(CellAttrs::STRIKE);
        }
        if cell.attrs.overline() {
            attrs.insert(CellAttrs::OVERLINE);
        }
        if cell.attrs.conceal() {
            attrs.insert(CellAttrs::CONCEAL);
        }

        Cell {
            chars,
            char_count,
            width,
            fg: Self::convert_color(&cell.fg),
            bg: Self::convert_color(&cell.bg),
            attrs,
            underline_style,
            underline_color: (!cell.underline_color.is_default_fg())
                .then(|| Self::convert_color(&cell.underline_color)),
        }
    }

    #[inline]
    fn map_mods(mods: Modifiers) -> VTermModifier {
        let mut vmods = VTermModifier::NONE;
        if mods.contains(Modifiers::SHIFT) {
            vmods = vmods | VTermModifier::SHIFT;
        }
        if mods.contains(Modifiers::ALT) {
            vmods = vmods | VTermModifier::ALT;
        }
        if mods.contains(Modifiers::CTRL) {
            vmods = vmods | VTermModifier::CTRL;
        }
        vmods
    }
}

#[cfg(feature = "backend-libvtermrs")]
unsafe extern "C" fn damage_callback(rect: VTermRect, user: *mut c_void) -> c_int {
    if user.is_null() {
        return 0;
    }
    let ctx = &*(user as *const CallbackContext);
    let start_row = rect.start_row.max(0) as u16;
    let end_row = rect.end_row.max(0) as u16;

    {
        let mut guard = ctx.state.write();
        if !guard.is_invalidated || (guard.damage.start_row == 0 && guard.damage.end_row == 0) {
            guard.damage.start_row = start_row;
            guard.damage.end_row = end_row;
        } else {
            guard.damage.start_row = guard.damage.start_row.min(start_row);
            guard.damage.end_row = guard.damage.end_row.max(end_row);
        }
        guard.damaged_rows.extend(start_row..end_row);
        guard.is_invalidated = true;
    }

    if let Some(ref tx) = *ctx.event_tx.read() {
        let _ = tx.send(TermEvent::Damage { start_row, end_row });
    }

    1
}

#[cfg(feature = "backend-libvtermrs")]
unsafe extern "C" fn movecursor_callback(
    pos: VTermPos,
    _oldpos: VTermPos,
    _visible: c_int,
    user: *mut c_void,
) -> c_int {
    if user.is_null() {
        return 0;
    }
    let ctx = &*(user as *const CallbackContext);
    let mut guard = ctx.state.write();
    guard.cursor = CursorPos {
        row: pos.row.max(0) as u16,
        col: pos.col.max(0) as u16,
    };
    guard.is_invalidated = true;
    1
}

#[cfg(feature = "backend-libvtermrs")]
unsafe extern "C" fn settermprop_callback(
    prop: VTermProp,
    val: *mut VTermValue,
    user: *mut c_void,
) -> c_int {
    if user.is_null() || val.is_null() {
        return 0;
    }
    let ctx = &*(user as *const CallbackContext);
    let event_to_send = match prop {
        VTermProp::AltScreen => {
            let is_alt = (*val).boolean != 0;
            let mut guard = ctx.state.write();
            guard.alt_screen = is_alt;
            guard.is_invalidated = true;
            guard.damage.is_full_redraw = true;
            Some(TermEvent::AltScreenChanged(is_alt))
        }
        VTermProp::Title => {
            let frag = (*val).string;
            let mut guard = ctx.state.write();
            if frag.initial {
                guard.title_buf.clear();
            }
            if !frag.str_.is_null() && frag.len > 0 {
                let bytes = std::slice::from_raw_parts(frag.str_ as *const u8, frag.len);
                super::push_bounded_title(&mut guard.title_buf, &String::from_utf8_lossy(bytes));
            }
            if frag.final_ {
                let title = std::mem::take(&mut guard.title_buf);
                guard.title = if title.is_empty() {
                    None
                } else {
                    Some(title.clone())
                };
                Some(TermEvent::TitleChanged(title))
            } else {
                None
            }
        }
        _ => None,
    };

    if let Some(ev) = event_to_send {
        if let Some(ref tx) = *ctx.event_tx.read() {
            let _ = tx.send(ev);
        }
    }

    1
}

#[cfg(feature = "backend-libvtermrs")]
unsafe extern "C" fn bell_callback(user: *mut c_void) -> c_int {
    if user.is_null() {
        return 0;
    }
    let ctx = &*(user as *const CallbackContext);
    if let Some(ref tx) = *ctx.event_tx.read() {
        let _ = tx.send(TermEvent::Bell);
    }
    1
}

#[cfg(feature = "backend-libvtermrs")]
unsafe extern "C" fn sb_pushline_callback(
    cols: c_int,
    cells: *const VTermScreenCell,
    user: *mut c_void,
) -> c_int {
    if user.is_null() || cells.is_null() || cols <= 0 {
        return 0;
    }
    let ctx = &*(user as *const CallbackContext);
    let tx_guard = ctx.event_tx.read();
    let Some(ref tx) = *tx_guard else {
        // No scrollback consumer attached (e.g. headless/benchmark): skip 80-cell conversion.
        return 1;
    };
    let cap = ctx.state.read().max_scrollback_cap;
    if cap == 0 {
        return 1;
    }
    let cells_slice = std::slice::from_raw_parts(cells, cols as usize);
    let mut line = scrollback_line_from_libvtermrs_cells(cells_slice);
    // The line information has scrolled already.
    let unwritten = line.cells.iter().rev().take_while(|c| c.char_count == 0 && c.width == 1);
    // One column can be free before a wide character. More means that the row
    // was changed after it wrapped.
    line.wrapped = unwritten.count() <= 1 && row_continues(ctx.vt_state, 0);
    line.trim();
    let _ = tx.send(TermEvent::ScrollbackPush(line.clone()));
    drop(tx_guard);

    let mut guard = ctx.state.write();
    if guard.scrollback.len() >= guard.max_scrollback_cap {
        guard.scrollback.pop_front();
    }
    guard.scrollback.push_back(line);
    1
}

#[cfg(feature = "backend-libvtermrs")]
unsafe extern "C" fn sb_popline_callback(
    cols: c_int,
    cells: *mut VTermScreenCell,
    user: *mut c_void,
) -> c_int {
    if user.is_null() || cells.is_null() || cols <= 0 {
        return 0;
    }
    let ctx = &*(user as *const CallbackContext);
    let mut guard = ctx.state.write();
    if let Some(line) = guard.scrollback.pop_back() {
        drop(guard);
        if let Some(ref tx) = *ctx.event_tx.read() {
            let _ = tx.send(TermEvent::ScrollbackPop(1));
        }
        let out_slice = std::slice::from_raw_parts_mut(cells, cols as usize);
        scrollback_line_to_libvtermrs_cells(&line, out_slice);
        1
    } else {
        0
    }
}

#[cfg(feature = "backend-libvtermrs")]
unsafe extern "C" fn sb_clear_callback(user: *mut c_void) -> c_int {
    if user.is_null() {
        return 0;
    }
    let ctx = &*(user as *const CallbackContext);
    ctx.state.write().scrollback.clear();
    if let Some(ref tx) = *ctx.event_tx.read() {
        let _ = tx.send(TermEvent::ScrollbackClear);
    }
    1
}

#[cfg(feature = "backend-libvtermrs")]
fn scrollback_line_from_libvtermrs_cells(cells: &[VTermScreenCell]) -> ScrollbackLine {
    let mut out_cells = Vec::with_capacity(cells.len());
    for c in cells {
        out_cells.push(LibvtermrsBackend::cell_from_vterm(c));
    }
    ScrollbackLine {
        cells: out_cells,
        wrapped: false,
    }
}

#[cfg(feature = "backend-libvtermrs")]
fn scrollback_line_to_libvtermrs_cells(line: &ScrollbackLine, out: &mut [VTermScreenCell]) {
    let cols = out.len();
    let copy_len = line.cells.len().min(cols);
    for i in 0..copy_len {
        let src = &line.cells[i];
        let mut cell = VTermScreenCell::default();
        for j in 0..(src.char_count as usize).min(6) {
            cell.chars[j] = src.chars[j] as u32;
        }
        cell.width = src.width as std::os::raw::c_char;
        cell.fg = color_to_libvtermrs(&src.fg, true);
        cell.bg = color_to_libvtermrs(&src.bg, false);
        if let Some(color) = &src.underline_color {
            cell.underline_color = color_to_libvtermrs(color, true);
        }
        let mut attrs = VTermScreenCellAttrs::default();
        attrs.set_bold(src.attrs.contains(CellAttrs::BOLD));
        attrs.set_small(src.attrs.contains(CellAttrs::DIM));
        attrs.set_italic(src.attrs.contains(CellAttrs::ITALIC));
        attrs.set_underline(src.underline_style.to_sgr_param() as u8);
        attrs.set_blink(src.attrs.contains(CellAttrs::BLINK));
        attrs.set_reverse(src.attrs.contains(CellAttrs::REVERSE));
        attrs.set_strike(src.attrs.contains(CellAttrs::STRIKE));
        attrs.set_overline(src.attrs.contains(CellAttrs::OVERLINE));
        attrs.set_conceal(src.attrs.contains(CellAttrs::CONCEAL));
        cell.attrs = attrs;
        out[i] = cell;
    }
    // Truncating a wider scrollback line onto a narrower row can split a 2-column
    // wide character at `cols - 1` without its continuation cell; replace it with
    // a blank width-1 cell to preserve libvterm's `col + width <= cols` invariant.
    if cols > 0 && copy_len == cols && out[cols - 1].width > 1 {
        out[cols - 1].chars = [0; 6];
        out[cols - 1].width = 1;
    }
    for cell in &mut out[copy_len..cols] {
        *cell = VTermScreenCell::default();
        cell.fg.set_default_fg();
        cell.bg.set_default_bg();
        cell.width = 1;
    }
}

#[cfg(feature = "backend-libvtermrs")]
fn color_to_libvtermrs(color: &Color, is_fg: bool) -> VTermColor {
    match color {
        Color::Default => {
            let mut c = VTermColor::default();
            if is_fg {
                c.set_default_fg();
            } else {
                c.set_default_bg();
            }
            c
        }
        Color::Indexed(idx) => VTermColor::indexed(*idx),
        Color::Rgb(r, g, b) => VTermColor::rgb(*r, *g, *b),
    }
}

#[cfg(feature = "backend-libvtermrs")]
impl VtBackend for LibvtermrsBackend {
    fn new(rows: u16, cols: u16) -> Result<Self> {
        let safe_rows = rows.max(1);
        let safe_cols = cols.max(1);
        let vt = VTerm::new(safe_rows as c_int, safe_cols as c_int);
        let vt_ptr = Box::into_raw(vt);

        vterm_set_utf8(vt_ptr, 1);

        let state = vterm_obtain_state(vt_ptr);
        let screen = vterm_obtain_screen(vt_ptr);

        vterm_screen_enable_altscreen(screen, 1);
        vterm_screen_enable_reflow(screen, true);
        vterm_screen_reset(screen, 1);

        let ctx = Box::new(CallbackContext {
            state: RwLock::new(BackendState {
                damaged_rows: Default::default(),
                damage: DamageRegion {
                    start_row: 0,
                    end_row: safe_rows,
                    is_full_redraw: true,
                },
                cursor: CursorPos { row: 0, col: 0 },
                is_invalidated: true,
                alt_screen: false,
                title: None,
                title_buf: String::new(),
                scrollback: VecDeque::new(),
                max_scrollback_cap: INTERNAL_SCROLLBACK_CAP,
            }),
            event_tx: RwLock::new(None),
            vt_state: state,
        });
        let ctx_ptr = Box::into_raw(ctx);

        let callbacks = Box::new(VTermScreenCallbacks {
            damage: Some(damage_callback),
            moverect: None,
            movecursor: Some(movecursor_callback),
            settermprop: Some(settermprop_callback),
            bell: Some(bell_callback),
            resize: None,
            sb_pushline: None,
            sb_popline: Some(sb_popline_callback),
            sb_clear: Some(sb_clear_callback),
        });

        vterm_screen_set_callbacks(screen, callbacks.as_ref(), ctx_ptr as *mut c_void);

        Ok(Self {
            lock: Mutex::new(()),
            vt: vt_ptr,
            screen,
            state,
            ctx: ctx_ptr,
            rows: safe_rows,
            cols: safe_cols,
            output_buffer: VecDeque::new(),
            links: Vec::new(),
            _callbacks: callbacks,
        })
    }

    fn process_input(&mut self, data: &[u8]) -> Result<()> {
        let _guard = self.lock.lock();
        vterm_input_write(self.vt, data.as_ptr() as *const c_char, data.len());
        vterm_screen_flush_damage(self.screen);
        Ok(())
    }

    fn get_screen_cell(&self, row: u16, col: u16) -> Cell {
        if row >= self.rows || col >= self.cols {
            return Cell::new(' ');
        }
        let _guard = self.lock.lock();
        let pos = VTermPos {
            row: row as c_int,
            col: col as c_int,
        };
        let mut cell = VTermScreenCell::default();
        if vterm_screen_get_cell(self.screen, pos, &mut cell) == 0 {
            return Cell::new(' ');
        }
        Self::cell_from_vterm(&cell)
    }

    fn set_link(&mut self, uri: Option<&str>) -> Result<()> {
        let link = self.link_number(uri.unwrap_or_default());
        let _guard = self.lock.lock();
        vterm_screen_set_link(self.screen, link);
        Ok(())
    }

    fn row_links(&self, row: u16) -> Vec<Option<String>> {
        let _guard = self.lock.lock();
        (0..self.cols)
            .map(|col| {
                let index = usize::from(self.cell_link(row, col)).checked_sub(1)?;
                self.links.get(index).cloned()
            })
            .collect()
    }

    fn is_row_wrapped(&self, row: u16) -> bool {
        if row + 1 >= self.rows {
            return false;
        }
        let _guard = self.lock.lock();
        row_continues(self.state, row as c_int + 1)
    }

    fn get_screen_line(&self, row: u16) -> Vec<Cell> {
        if row >= self.rows {
            return vec![Cell::new(' '); self.cols as usize];
        }
        let _guard = self.lock.lock();
        let mut cells = Vec::with_capacity(self.cols as usize);
        let mut vcell = VTermScreenCell::default();
        for col in 0..self.cols {
            let pos = VTermPos {
                row: row as c_int,
                col: col as c_int,
            };
            if vterm_screen_get_cell(self.screen, pos, &mut vcell) == 0 {
                cells.push(Cell::new(' '));
            } else {
                cells.push(Self::cell_from_vterm(&vcell));
            }
        }
        cells
    }

    fn get_screen_rows_batch(&self, start_row: u16, end_row: u16) -> Vec<Vec<Cell>> {
        let clamped_start = start_row.min(self.rows);
        let clamped_end = end_row.min(self.rows);
        if clamped_start >= clamped_end {
            return Vec::new();
        }
        let _guard = self.lock.lock();
        let mut result = Vec::with_capacity((clamped_end - clamped_start) as usize);
        let mut vcell = VTermScreenCell::default();
        for row in clamped_start..clamped_end {
            let mut cells = Vec::with_capacity(self.cols as usize);
            for col in 0..self.cols {
                let pos = VTermPos {
                    row: row as c_int,
                    col: col as c_int,
                };
                if vterm_screen_get_cell(self.screen, pos, &mut vcell) == 0 {
                    cells.push(Cell::new(' '));
                } else {
                    cells.push(Self::cell_from_vterm(&vcell));
                }
            }
            result.push(cells);
        }
        result
    }

    fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
        let safe_rows = rows.max(1);
        let safe_cols = cols.max(1);
        let _guard = self.lock.lock();
        if safe_cols != self.cols {
            self.rewrap_history(safe_cols);
        }
        self.rows = safe_rows;
        self.cols = safe_cols;
        vterm_set_size(self.vt, safe_rows as c_int, safe_cols as c_int);
        vterm_screen_flush_damage(self.screen);
        let mut st = self.ctx().state.write();
        st.damage = DamageRegion {
            start_row: 0,
            end_row: safe_rows,
            is_full_redraw: true,
        };
        st.is_invalidated = true;
        Ok(())
    }

    fn get_cursor(&self) -> CursorPos {
        let cur = self.ctx().state.read().cursor;
        CursorPos {
            row: cur.row.min(self.rows.saturating_sub(1)),
            col: cur.col.min(self.cols.saturating_sub(1)),
        }
    }

    fn is_screen_eol(&self, row: u16, col: u16) -> bool {
        if row >= self.rows || col >= self.cols {
            return true;
        }
        let _guard = self.lock.lock();
        let pos = VTermPos {
            row: row as c_int,
            col: col as c_int,
        };
        vterm_screen_is_eol(self.screen, pos) != 0
    }

    fn is_alt_screen(&self) -> bool {
        self.ctx().state.read().alt_screen
    }

    fn get_title(&self) -> Option<String> {
        self.ctx().state.read().title.clone()
    }

    fn get_directory(&self) -> Option<String> {
        None
    }

    fn get_damage(&self) -> DamageRegion {
        let guard = self.ctx().state.read();
        if guard.is_invalidated {
            DamageRegion {
                start_row: guard.damage.start_row,
                end_row: guard.damage.end_row.min(self.rows),
                is_full_redraw: guard.damage.is_full_redraw
                    || guard.damaged_rows.range(..self.rows).count() >= self.rows as usize,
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
        let state = self.ctx().state.read();
        DamageRegion::from_rows(state.damaged_rows.range(..self.rows).copied())
    }

    fn clear_damage(&mut self) {
        let mut guard = self.ctx().state.write();
        guard.damage = DamageRegion::default();
        guard.damaged_rows.clear();
        guard.is_invalidated = false;
    }

    fn keyboard_key(&mut self, key: TermKey, mods: Modifiers) {
        let _guard = self.lock.lock();
        // Match traditional xterm/4-backend encoding for Ctrl+Backspace (\x08)
        // and Ctrl+Alt+Backspace (\x1b\x08) instead of libvterm's CSI 127;5u.
        if key == TermKey::Backspace
            && mods.contains(Modifiers::CTRL)
            && !mods.contains(Modifiers::SHIFT)
        {
            let mut temp = [0u8; 4096];
            loop {
                let n = vterm_output_read(self.vt, temp.as_mut_ptr() as *mut c_char, temp.len());
                if n == 0 {
                    break;
                }
                self.output_buffer.extend(&temp[..n]);
            }
            if mods.contains(Modifiers::ALT) {
                self.output_buffer.extend([0x1b, 0x08]);
            } else {
                self.output_buffer.push_back(0x08);
            }
            return;
        }
        let vmods = Self::map_mods(mods);
        let vkey = match key {
            TermKey::Enter => VTermKey::Enter,
            TermKey::Tab => VTermKey::Tab,
            TermKey::Backspace => VTermKey::Backspace,
            TermKey::Escape => VTermKey::Escape,
            TermKey::Up => VTermKey::Up,
            TermKey::Down => VTermKey::Down,
            TermKey::Left => VTermKey::Left,
            TermKey::Right => VTermKey::Right,
            TermKey::Insert => VTermKey::Ins,
            TermKey::Delete => VTermKey::Del,
            TermKey::Home => VTermKey::Home,
            TermKey::End => VTermKey::End,
            TermKey::PageUp => VTermKey::PageUp,
            TermKey::PageDown => VTermKey::PageDown,
            TermKey::Function(n) => {
                let mut temp = [0u8; 4096];
                loop {
                    let read_n =
                        vterm_output_read(self.vt, temp.as_mut_ptr() as *mut c_char, temp.len());
                    if read_n == 0 {
                        break;
                    }
                    self.output_buffer.extend(&temp[..read_n]);
                }
                let bytes = encode_xterm_key(TermKey::Function(n), mods, false, false);
                self.output_buffer.extend(bytes);
                return;
            }
            TermKey::Keypad(0) => VTermKey::Kp0,
            TermKey::Keypad(1) => VTermKey::Kp1,
            TermKey::Keypad(2) => VTermKey::Kp2,
            TermKey::Keypad(3) => VTermKey::Kp3,
            TermKey::Keypad(4) => VTermKey::Kp4,
            TermKey::Keypad(5) => VTermKey::Kp5,
            TermKey::Keypad(6) => VTermKey::Kp6,
            TermKey::Keypad(7) => VTermKey::Kp7,
            TermKey::Keypad(8) => VTermKey::Kp8,
            TermKey::Keypad(9) => VTermKey::Kp9,
            TermKey::Keypad(_) => return,
            TermKey::KeypadMult => VTermKey::KpMult,
            TermKey::KeypadPlus => VTermKey::KpPlus,
            TermKey::KeypadComma => VTermKey::KpComma,
            TermKey::KeypadMinus => VTermKey::KpMinus,
            TermKey::KeypadPeriod => VTermKey::KpPeriod,
            TermKey::KeypadDivide => VTermKey::KpDivide,
            TermKey::KeypadEnter => VTermKey::KpEnter,
            TermKey::KeypadEqual => VTermKey::KpEqual,
        };
        vterm_keyboard_key(self.vt, vkey, vmods);
    }

    fn keyboard_unichar(&mut self, c: char, mods: Modifiers) {
        let _guard = self.lock.lock();
        // Match traditional xterm/4-backend encoding for Ctrl+/ (\x1f, readline undo)
        // instead of libvterm's CSI 47;5u.
        // The other keys here got a CSI u sequence without a program asking for that.
        let ctrl = mods.contains(Modifiers::CTRL);
        let is_plain = match c {
            '/' | 'i' | 'm' | '[' | '?' => ctrl,
            ' ' | '@' => true,
            '\r' | '\t' | '\x1b' => !ctrl,
            // It keeps only one byte of these after Alt.
            _ => !c.is_ascii(),
        };
        if is_plain {
            let mut temp = [0u8; 4096];
            loop {
                let n = vterm_output_read(self.vt, temp.as_mut_ptr() as *mut c_char, temp.len());
                if n == 0 {
                    break;
                }
                self.output_buffer.extend(&temp[..n]);
            }
            self.output_buffer
                .extend(crate::backend::encode_unichar(c, mods));
            return;
        }
        vterm_keyboard_unichar(self.vt, c as u32, Self::map_mods(mods));
    }

    fn keyboard_start_paste(&mut self) {
        let _guard = self.lock.lock();
        vterm_keyboard_start_paste(self.vt);
    }

    fn keyboard_end_paste(&mut self) {
        let _guard = self.lock.lock();
        vterm_keyboard_end_paste(self.vt);
    }

    fn output_read(&mut self, buf: &mut [u8]) -> usize {
        let _guard = self.lock.lock();
        let mut stack_buf = [0u8; 4096];
        loop {
            let vterm_len = vterm_output_read(
                self.vt,
                stack_buf.as_mut_ptr() as *mut c_char,
                stack_buf.len(),
            );
            if vterm_len == 0 {
                break;
            }
            super::push_bounded_output_deque(&mut self.output_buffer, &stack_buf[..vterm_len]);
        }

        let len = self.output_buffer.len().min(buf.len());
        if len > 0 {
            let (front, back) = self.output_buffer.as_slices();
            let first = len.min(front.len());
            buf[..first].copy_from_slice(&front[..first]);
            if first < len {
                buf[first..len].copy_from_slice(&back[..(len - first)]);
            }
            self.output_buffer.drain(..len);
            super::maybe_shrink_output_deque(&mut self.output_buffer);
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
        let _guard = self.lock.lock();
        if !self.ctx.is_null() {
            let ctx = unsafe { &*self.ctx };
            ctx.state.write().scrollback.clear();
        }
    }

    fn set_max_scrollback(&mut self, max: usize) {
        let _guard = self.lock.lock();
        if !self.ctx.is_null() {
            let ctx = unsafe { &*self.ctx };
            let cap = max.min(INTERNAL_SCROLLBACK_CAP);
            let mut state = ctx.state.write();
            state.max_scrollback_cap = cap;
            while state.scrollback.len() > cap {
                state.scrollback.pop_front();
            }
        }
    }
}

#[cfg(feature = "backend-libvtermrs")]
impl Drop for LibvtermrsBackend {
    fn drop(&mut self) {
        unsafe {
            if !self.vt.is_null() {
                drop(Box::from_raw(self.vt));
            }
            if !self.ctx.is_null() {
                drop(Box::from_raw(self.ctx));
            }
        }
    }
}

#[cfg(not(feature = "backend-libvtermrs"))]
impl LibvtermrsBackend {
    pub fn set_event_sender(&mut self, _tx: EventSender) {}
    pub fn is_invalidated(&self) -> bool {
        false
    }
    pub fn clear_invalidated(&mut self) {}
    pub fn set_default_colors(&mut self, _fg: (u8, u8, u8), _bg: (u8, u8, u8)) {}
}

#[cfg(not(feature = "backend-libvtermrs"))]
impl VtBackend for LibvtermrsBackend {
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

    fn clear_scrollback(&mut self) {}

    fn set_max_scrollback(&mut self, _max: usize) {}
}

#[cfg(all(test, feature = "backend-libvtermrs"))]
mod tests {
    use super::*;

    #[test]
    fn ctrl_slash_and_ctrl_backspace_match_xterm_parity() {
        let mut backend = LibvtermrsBackend::new(24, 80).expect("backend");
        let mut buf = [0u8; 32];

        backend.keyboard_unichar('/', Modifiers::CTRL);
        let n = backend.output_read(&mut buf);
        assert_eq!(&buf[..n], b"\x1f");

        backend.keyboard_unichar('/', Modifiers::CTRL | Modifiers::ALT);
        let n = backend.output_read(&mut buf);
        assert_eq!(&buf[..n], b"\x1b\x1f");

        backend.keyboard_key(TermKey::Backspace, Modifiers::CTRL);
        let n = backend.output_read(&mut buf);
        assert_eq!(&buf[..n], b"\x08");

        backend.keyboard_key(TermKey::Backspace, Modifiers::CTRL | Modifiers::ALT);
        let n = backend.output_read(&mut buf);
        assert_eq!(&buf[..n], b"\x1b\x08");
    }

    #[test]
    fn scrollback_pop_narrower_cols_clears_split_wide_char() {
        let mut cells = vec![Cell::new(' '); 6];
        for (i, ch) in ['a', 'b', 'c', 'd'].iter().enumerate() {
            cells[i] = Cell::new(*ch);
        }
        let mut wide = Cell::new('한');
        wide.width = 2;
        cells[4] = wide;
        let mut cont = Cell::new(' ');
        cont.width = 0;
        cells[5] = cont;
        let line = ScrollbackLine { cells, wrapped: false };

        let mut out = vec![VTermScreenCell::default(); 5];
        scrollback_line_to_libvtermrs_cells(&line, &mut out);
        assert_eq!(out[4].width, 1, "split wide char at cols-1 must become width 1");
        assert_eq!(out[4].chars[0], 0, "split wide char at cols-1 must be cleared");
        assert_eq!(out[3].chars[0], 'd' as u32);
    }
}
