use emacs::func::Manage;
use emacs::raw::emacs_value;
use emacs::{defun, Env, IntoLisp, Result, Value};
use parking_lot::RwLock;
use std::ffi::c_void;
use crate::event::RawFd;
use std::sync::Arc;

pub mod backend;
pub mod client_writer;
mod color_names;
pub mod event;
pub mod frame_protocol;
pub mod image_storage;
mod io;
mod images;
mod links;
pub mod osc_interceptor;
pub mod prompts;
mod renderer;
pub mod scrollback;
mod server_message;
mod term;
pub mod image_update;
pub mod tracker;
mod terminal_state;
#[cfg(test)]
mod tests;
mod utils;

use crate::backend::libvterm::LibvtermBackend;
use crate::backend::{CellAttrs, Color, Modifiers, TermKey, VtBackend};
use crate::renderer::BatchRenderer;
use crate::term::{BackendExt, Term};

#[cfg(feature = "backend-ghostty")]
use crate::backend::ghostty::GhosttyBackend;

#[cfg(feature = "backend-wezterm")]
use crate::backend::wezterm::WeztermBackend;

#[cfg(feature = "backend-libvtermrs")]
use crate::backend::libvtermrs::LibvtermrsBackend;

#[cfg(feature = "backend-alacritty")]
use crate::backend::alacritty::AlacrittyBackend;

emacs::plugin_is_GPL_compatible!();

type LibvtermTermHandle = Arc<RwLock<Term<LibvtermBackend>>>;

#[cfg(feature = "backend-ghostty")]
type GhosttyTermHandle = Arc<RwLock<Term<GhosttyBackend>>>;

#[cfg(feature = "backend-wezterm")]
type WeztermTermHandle = Arc<RwLock<Term<WeztermBackend>>>;

#[cfg(feature = "backend-libvtermrs")]
type LibvtermrsTermHandle = Arc<RwLock<Term<LibvtermrsBackend>>>;

#[cfg(feature = "backend-alacritty")]
type AlacrittyTermHandle = Arc<RwLock<Term<AlacrittyBackend>>>;

enum TermHandleEnum {
    Libvterm(LibvtermTermHandle),
    #[cfg(feature = "backend-ghostty")]
    Ghostty(GhosttyTermHandle),
    #[cfg(feature = "backend-wezterm")]
    Wezterm(WeztermTermHandle),
    #[cfg(feature = "backend-libvtermrs")]
    Libvtermrs(LibvtermrsTermHandle),
    #[cfg(feature = "backend-alacritty")]
    Alacritty(AlacrittyTermHandle),
}

static LIVE_TERM_HANDLES: std::sync::LazyLock<RwLock<std::collections::HashSet<usize>>> =
    std::sync::LazyLock::new(|| RwLock::new(std::collections::HashSet::new()));

unsafe extern "C" fn term_finalizer(ptr: *mut c_void) {
    LIVE_TERM_HANDLES.write().remove(&(ptr as usize));
    unsafe {
        let _ = Box::from_raw(ptr as *mut TermHandleEnum);
    }
}

/// Verify that an Emacs `user-ptr` was created by vtermrs (matching `term_finalizer`
/// and registered in `LIVE_TERM_HANDLES`) before casting to `TermHandleEnum`.
unsafe fn verify_term_handle_raw(
    env: *mut emacs::raw::emacs_env,
    val: emacs_value,
) -> Option<*mut TermHandleEnum> {
    let env_ref = &*env;
    let ptr = (env_ref.get_user_ptr?)(env, val);
    if ptr.is_null() || (env_ref.non_local_exit_check?)(env) != 0 {
        return None;
    }
    if !LIVE_TERM_HANDLES.read().contains(&(ptr as usize)) {
        return None;
    }
    Some(ptr as *mut TermHandleEnum)
}

fn verify_term_handle<'e>(term_handle: Value<'e>) -> Result<&'e TermHandleEnum> {
    let ptr = term_handle.get_user_ptr()?;
    if ptr.is_null() || !LIVE_TERM_HANDLES.read().contains(&(ptr as usize)) {
        return Err(emacs::Error::msg("Invalid vtermrs terminal handle"));
    }
    Ok(unsafe { &*(ptr as *const TermHandleEnum) })
}

#[emacs::module(name = "vtermrs-module", defun_prefix = "vtermrs", separator = "--")]
fn init(env: &Env) -> Result<()> {
    unsafe extern "C" fn raw_update(
        env: *mut emacs::raw::emacs_env,
        nargs: isize,
        args: *mut emacs_value,
        _data: *mut c_void,
    ) -> emacs_value {
        if nargs < 1 || args.is_null() {
            return std::ptr::null_mut();
        }
        let env_ref = unsafe { &*env };
        let args_slice = unsafe { std::slice::from_raw_parts(args, nargs as usize) };
        let Some(term_ptr) = (unsafe { verify_term_handle_raw(env, args_slice[0]) }) else {
            // Signal a Lisp error if none is already pending (Emacs module FFI contract).
            if unsafe { (env_ref.non_local_exit_check.unwrap())(env) } == 0 {
                let err_sym = unsafe {
                    (env_ref.intern.unwrap())(env, b"error\0".as_ptr() as *const std::os::raw::c_char)
                };
                let list_sym = unsafe {
                    (env_ref.intern.unwrap())(env, b"list\0".as_ptr() as *const std::os::raw::c_char)
                };
                let msg = b"Invalid vtermrs terminal handle";
                let msg_str = unsafe {
                    (env_ref.make_string.unwrap())(
                        env,
                        msg.as_ptr() as *const std::os::raw::c_char,
                        msg.len() as isize,
                    )
                };
                let mut list_args = [msg_str];
                let data = unsafe {
                    (env_ref.funcall.unwrap())(env, list_sym, 1, list_args.as_mut_ptr())
                };
                unsafe { (env_ref.non_local_exit_signal.unwrap())(env, err_sym, data) };
            }
            return std::ptr::null_mut();
        };
        let handle_enum = unsafe { &*term_ptr };

        let mut kitty_key_output: Vec<u8> = Vec::new();
        let has_key = nargs > 1 && unsafe { (env_ref.is_not_nil.unwrap())(env, args_slice[1]) };
        if has_key {
            let mut key_len: isize = 0;
            let len_ok = unsafe {
                (env_ref.copy_string_contents.unwrap())(
                    env,
                    args_slice[1],
                    std::ptr::null_mut(),
                    &mut key_len,
                )
            };
            if !len_ok
                || unsafe { (env_ref.non_local_exit_check.unwrap())(env) } != 0
            {
                return std::ptr::null_mut();
            }

            if key_len > 1 {
                let mut key_buf = vec![0u8; key_len as usize];
                let copy_ok = unsafe {
                    (env_ref.copy_string_contents.unwrap())(
                        env,
                        args_slice[1],
                        key_buf.as_mut_ptr() as *mut std::os::raw::c_char,
                        &mut key_len,
                    )
                };
                if !copy_ok
                    || key_len <= 1
                    || unsafe { (env_ref.non_local_exit_check.unwrap())(env) } != 0
                {
                    return std::ptr::null_mut();
                }
                let key_str = String::from_utf8_lossy(&key_buf[..key_len as usize - 1]);

                let mut modifiers = Modifiers::empty();
                if nargs > 2 && unsafe { (env_ref.is_not_nil.unwrap())(env, args_slice[2]) } {
                    modifiers |= Modifiers::SHIFT;
                }
                if nargs > 3 && unsafe { (env_ref.is_not_nil.unwrap())(env, args_slice[3]) } {
                    modifiers |= Modifiers::ALT;
                }
                if nargs > 4 && unsafe { (env_ref.is_not_nil.unwrap())(env, args_slice[4]) } {
                    modifiers |= Modifiers::CTRL;
                }

                match handle_enum {
                    TermHandleEnum::Libvterm(handle) => {
                        let term = handle.read();
                        if key_str == "<clear_scrollback>" {
                            term.clear_scrollback();
                            let mut renderer = term.renderer.lock();
                            renderer.clear_scrollback();
                            renderer.clear_row_cache();
                            term.event_channel
                                .sender()
                                .send(crate::event::TermEvent::ScrollbackClear);
                        } else if let Some(encoded) =
                            encode_kitty_key(&key_str, modifiers, &term.kitty_keyboard_flags())
                        {
                            kitty_key_output = encoded;
                        } else {
                            let mut backend = term.backend.write();
                            process_key(&mut *backend, &key_str, modifiers);
                        }
                    }
                    #[cfg(feature = "backend-ghostty")]
                    TermHandleEnum::Ghostty(handle) => {
                        let term = handle.read();
                        if key_str == "<clear_scrollback>" {
                            term.clear_scrollback();
                            let mut renderer = term.renderer.lock();
                            renderer.clear_scrollback();
                            renderer.clear_row_cache();
                            term.event_channel
                                .sender()
                                .send(crate::event::TermEvent::ScrollbackClear);
                        } else if let Some(encoded) =
                            encode_kitty_key(&key_str, modifiers, &term.kitty_keyboard_flags())
                        {
                            kitty_key_output = encoded;
                        } else {
                            let mut backend = term.backend.write();
                            process_key_generic(&mut *backend, &key_str, modifiers);
                        }
                    }
                    #[cfg(feature = "backend-wezterm")]
                    TermHandleEnum::Wezterm(handle) => {
                        let term = handle.read();
                        if key_str == "<clear_scrollback>" {
                            term.clear_scrollback();
                            let mut renderer = term.renderer.lock();
                            renderer.clear_scrollback();
                            renderer.clear_row_cache();
                            term.event_channel
                                .sender()
                                .send(crate::event::TermEvent::ScrollbackClear);
                        } else if let Some(encoded) =
                            encode_kitty_key(&key_str, modifiers, &term.kitty_keyboard_flags())
                        {
                            kitty_key_output = encoded;
                        } else {
                            let mut backend = term.backend.write();
                            process_key_generic(&mut *backend, &key_str, modifiers);
                        }
                    }
                    #[cfg(feature = "backend-libvtermrs")]
                    TermHandleEnum::Libvtermrs(handle) => {
                        let term = handle.read();
                        if key_str == "<clear_scrollback>" {
                            term.clear_scrollback();
                            let mut renderer = term.renderer.lock();
                            renderer.clear_scrollback();
                            renderer.clear_row_cache();
                            term.event_channel
                                .sender()
                                .send(crate::event::TermEvent::ScrollbackClear);
                        } else if let Some(encoded) =
                            encode_kitty_key(&key_str, modifiers, &term.kitty_keyboard_flags())
                        {
                            kitty_key_output = encoded;
                        } else {
                            let mut backend = term.backend.write();
                            process_key_generic(&mut *backend, &key_str, modifiers);
                        }
                    }
                    #[cfg(feature = "backend-alacritty")]
                    TermHandleEnum::Alacritty(handle) => {
                        let term = handle.read();
                        if key_str == "<clear_scrollback>" {
                            term.clear_scrollback();
                            let mut renderer = term.renderer.lock();
                            renderer.clear_scrollback();
                            renderer.clear_row_cache();
                            term.event_channel
                                .sender()
                                .send(crate::event::TermEvent::ScrollbackClear);
                        } else if let Some(encoded) =
                            encode_kitty_key(&key_str, modifiers, &term.kitty_keyboard_flags())
                        {
                            kitty_key_output = encoded;
                        } else {
                            let mut backend = term.backend.write();
                            process_key_generic(&mut *backend, &key_str, modifiers);
                        }
                    }
                }
            }
        }

        let intern = env_ref.intern.unwrap();
        let funcall = env_ref.funcall.unwrap();
        let make_string = env_ref.make_string.unwrap();
        let make_integer = env_ref.make_integer.unwrap();

        let mut buf = [0u8; 4096];
        let mut output = kitty_key_output;

        match handle_enum {
            TermHandleEnum::Libvterm(handle) => {
                let term = handle.read();
                loop {
                    let n = term.read_output(&mut buf);
                    if n == 0 {
                        break;
                    }
                    output.extend_from_slice(&buf[..n]);
                }
            }
            #[cfg(feature = "backend-ghostty")]
            TermHandleEnum::Ghostty(handle) => {
                let term = handle.read();
                loop {
                    let n = term.read_output(&mut buf);
                    if n == 0 {
                        break;
                    }
                    output.extend_from_slice(&buf[..n]);
                }
            }
            #[cfg(feature = "backend-wezterm")]
            TermHandleEnum::Wezterm(handle) => {
                let term = handle.read();
                loop {
                    let n = term.read_output(&mut buf);
                    if n == 0 {
                        break;
                    }
                    output.extend_from_slice(&buf[..n]);
                }
            }
            #[cfg(feature = "backend-libvtermrs")]
            TermHandleEnum::Libvtermrs(handle) => {
                let term = handle.read();
                loop {
                    let n = term.read_output(&mut buf);
                    if n == 0 {
                        break;
                    }
                    output.extend_from_slice(&buf[..n]);
                }
            }
            #[cfg(feature = "backend-alacritty")]
            TermHandleEnum::Alacritty(handle) => {
                let term = handle.read();
                loop {
                    let n = term.read_output(&mut buf);
                    if n == 0 {
                        break;
                    }
                    output.extend_from_slice(&buf[..n]);
                }
            }
        }

        if !output.is_empty() {
            let flush_output_sym = unsafe {
                intern(
                    env,
                    b"vtermrs--flush-output\0".as_ptr() as *const std::os::raw::c_char,
                )
            };
            let output_str = unsafe {
                make_string(
                    env,
                    output.as_ptr() as *const std::os::raw::c_char,
                    output.len() as isize,
                )
            };
            let mut args = [output_str];
            unsafe { funcall(env, flush_output_sym, 1, args.as_mut_ptr()) };
            if unsafe { (env_ref.non_local_exit_check.unwrap())(env) } != 0 {
                return std::ptr::null_mut();
            }
        }

        let is_invalidated = match handle_enum {
            TermHandleEnum::Libvterm(handle) => {
                let term = handle.read();
                let backend = term.backend.read();
                backend.is_invalidated()
            }
            #[cfg(feature = "backend-ghostty")]
            TermHandleEnum::Ghostty(handle) => {
                let term = handle.read();
                let backend = term.backend.read();
                backend.is_invalidated()
            }
            #[cfg(feature = "backend-wezterm")]
            TermHandleEnum::Wezterm(handle) => {
                let term = handle.read();
                let backend = term.backend.read();
                backend.is_invalidated()
            }
            #[cfg(feature = "backend-libvtermrs")]
            TermHandleEnum::Libvtermrs(handle) => {
                let term = handle.read();
                let backend = term.backend.read();
                backend.is_invalidated()
            }
            #[cfg(feature = "backend-alacritty")]
            TermHandleEnum::Alacritty(handle) => {
                let term = handle.read();
                let backend = term.backend.read();
                backend.is_invalidated()
            }
        };

        let skip_redraw = nargs == 2 && !has_key;
        if is_invalidated && !skip_redraw {
            let redraw_sym =
                unsafe {
                    intern(
                        env,
                        b"vtermrs--redraw\0".as_ptr() as *const std::os::raw::c_char,
                    )
                };
            let mut redraw_args = [args_slice[0]];
            unsafe { funcall(env, redraw_sym, 1, redraw_args.as_mut_ptr()) };
            if unsafe { (env_ref.non_local_exit_check.unwrap())(env) } != 0 {
                return std::ptr::null_mut();
            }
        }

        let ret = if is_invalidated { 1 } else { 0 };
        unsafe { make_integer(env, ret) }
    }

    let func = unsafe {
        env.make_function(
            raw_update,
            1..5,
            "Process key and update terminal.",
            std::ptr::null_mut(),
        )?
    };
    env.call("fset", (env.intern("vtermrs--update")?, func))?;

    Ok(())
}

#[defun]
fn new<'a>(
    env: &'a Env,
    rows: i64,
    cols: i64,
    max_scrollback: i64,
    _disable_bold: Value<'a>,
    _disable_underline: Value<'a>,
    _disable_inverse: Value<'a>,
    _ignore_blink_cursor: Value<'a>,
    _set_bold_highbright: Value<'a>,
) -> Result<Value<'a>> {
    let rows = rows.clamp(1, 500) as u16;
    let cols = cols.clamp(2, 1000) as u16;
    let max_scrollback = max_scrollback.max(0) as usize;

    // Call vtermrs--effective-backend to get the validated backend
    // Falls back to direct symbol-value if the function doesn't exist yet
    let backend_name: String = env
        .call("vtermrs--effective-backend", [])
        .ok()
        .and_then(|v| env.call("symbol-name", [v]).ok())
        .and_then(|v| v.into_rust().ok())
        .or_else(|| {
            // Fallback: read vtermrs-backend directly
            env.call("symbol-value", [env.intern("vtermrs-backend").ok()?])
                .ok()
                .and_then(|v| {
                    if v.is_not_nil() {
                        env.call("symbol-name", [v]).ok()
                    } else {
                        None
                    }
                })
                .and_then(|v| v.into_rust().ok())
        })
        .unwrap_or_else(|| "libvtermrs".to_string());

    let (fg_color, bg_color) = get_vtermrs_default_colors(env);

    let handle_enum = match backend_name.as_str() {
        #[cfg(feature = "backend-ghostty")]
        "ghostty" => {
            let mut backend = GhosttyBackend::new(rows, cols)?;
            backend.set_default_colors(fg_color, bg_color);
            let term = Term::with_scrollback(backend, rows, cols, max_scrollback)?;
            TermHandleEnum::Ghostty(Arc::new(RwLock::new(term)))
        }
        #[cfg(not(feature = "backend-ghostty"))]
        "ghostty" => {
            return Err(anyhow::anyhow!(
                "vtermrs: ghostty backend not compiled (enable feature backend-ghostty)"
            ))
        }
        #[cfg(feature = "backend-wezterm")]
        "wezterm" => {
            let mut backend = WeztermBackend::new(rows, cols)?;
            backend.set_default_colors(fg_color, bg_color);
            let term = Term::with_scrollback(backend, rows, cols, max_scrollback)?;
            TermHandleEnum::Wezterm(Arc::new(RwLock::new(term)))
        }
        #[cfg(not(feature = "backend-wezterm"))]
        "wezterm" => {
            return Err(anyhow::anyhow!(
                "vtermrs: wezterm backend not compiled (enable feature backend-wezterm)"
            ))
        }
        #[cfg(feature = "backend-libvtermrs")]
        "libvtermrs" => {
            let mut backend = LibvtermrsBackend::new(rows, cols)?;
            backend.set_default_colors(fg_color, bg_color);
            let term = Term::with_scrollback(backend, rows, cols, max_scrollback)?;
            TermHandleEnum::Libvtermrs(Arc::new(RwLock::new(term)))
        }
        #[cfg(not(feature = "backend-libvtermrs"))]
        "libvtermrs" => {
            return Err(anyhow::anyhow!(
                "vtermrs: libvtermrs backend not compiled (enable feature backend-libvtermrs)"
            ))
        }
        #[cfg(feature = "backend-alacritty")]
        "alacritty" => {
            let mut backend = AlacrittyBackend::new(rows, cols)?;
            backend.set_default_colors(fg_color, bg_color);
            let term = Term::with_scrollback(backend, rows, cols, max_scrollback)?;
            TermHandleEnum::Alacritty(Arc::new(RwLock::new(term)))
        }
        #[cfg(not(feature = "backend-alacritty"))]
        "alacritty" => {
            return Err(anyhow::anyhow!(
                "vtermrs: alacritty backend not compiled (enable feature backend-alacritty)"
            ))
        }
        #[cfg(feature = "backend-libvterm")]
        "libvterm" => {
            let backend = LibvtermBackend::new(rows, cols)?;
            let term = Term::with_scrollback(backend, rows, cols, max_scrollback)?;
            TermHandleEnum::Libvterm(Arc::new(RwLock::new(term)))
        }
        other => {
            return Err(anyhow::anyhow!(
                "vtermrs: unknown or uncompiled backend '{}'",
                other
            ))
        }
    };

    let boxed_handle = Box::new(handle_enum);

    let raw_ptr = Box::into_raw(boxed_handle) as *mut c_void;
    LIVE_TERM_HANDLES.write().insert(raw_ptr as usize);
    let res = unsafe { env.make_user_ptr(Some(term_finalizer), raw_ptr) };
    if res.is_err() {
        LIVE_TERM_HANDLES.write().remove(&(raw_ptr as usize));
        unsafe {
            let _ = Box::from_raw(raw_ptr as *mut TermHandleEnum);
        }
    }
    res
}

/// LUT for hex digit to value conversion
const HEX_DECODE_LUT: [u8; 256] = {
    let mut lut = [255u8; 256];
    lut[b'0' as usize] = 0;
    lut[b'1' as usize] = 1;
    lut[b'2' as usize] = 2;
    lut[b'3' as usize] = 3;
    lut[b'4' as usize] = 4;
    lut[b'5' as usize] = 5;
    lut[b'6' as usize] = 6;
    lut[b'7' as usize] = 7;
    lut[b'8' as usize] = 8;
    lut[b'9' as usize] = 9;
    lut[b'a' as usize] = 10;
    lut[b'b' as usize] = 11;
    lut[b'c' as usize] = 12;
    lut[b'd' as usize] = 13;
    lut[b'e' as usize] = 14;
    lut[b'f' as usize] = 15;
    lut[b'A' as usize] = 10;
    lut[b'B' as usize] = 11;
    lut[b'C' as usize] = 12;
    lut[b'D' as usize] = 13;
    lut[b'E' as usize] = 14;
    lut[b'F' as usize] = 15;
    lut
};

#[inline]
fn hex_to_u8_lut(bytes: &[u8]) -> Option<u8> {
    if bytes.len() < 2 {
        return None;
    }
    let hi = HEX_DECODE_LUT[bytes[0] as usize];
    let lo = HEX_DECODE_LUT[bytes[1] as usize];
    if hi == 255 || lo == 255 {
        return None;
    }
    Some((hi << 4) | lo)
}

fn get_vtermrs_default_colors(env: &Env) -> ((u8, u8, u8), (u8, u8, u8)) {
    let default_fg = (0xF0, 0xF0, 0xF0);
    let default_bg = (0x2B, 0x2B, 0x2B);

    let parse_color = |color_str: &str| -> Option<(u8, u8, u8)> {
        if color_str.starts_with('#') && color_str.len() == 7 {
            let bytes = color_str[1..].as_bytes();
            let r = hex_to_u8_lut(&bytes[0..2])?;
            let g = hex_to_u8_lut(&bytes[2..4])?;
            let b = hex_to_u8_lut(&bytes[4..6])?;
            Some((r, g, b))
        } else {
            None
        }
    };

    let fg = env
        .intern("vtermrs-color-white")
        .ok()
        .and_then(|sym| env.call("face-foreground", [sym]).ok())
        .and_then(|v| v.into_rust::<String>().ok())
        .and_then(|s| parse_color(&s))
        .unwrap_or(default_fg);

    let bg = env
        .intern("vtermrs-color-black")
        .ok()
        .and_then(|sym| env.call("face-background", [sym]).ok())
        .and_then(|v| v.into_rust::<String>().ok())
        .and_then(|s| parse_color(&s))
        .unwrap_or(default_bg);

    (fg, bg)
}

fn encode_kitty_key(
    key: &str,
    modifiers: Modifiers,
    flags: &crate::osc_interceptor::KittyKeyboardFlags,
) -> Option<Vec<u8>> {
    if !flags.disambiguate_escape_codes && !flags.report_all_keys_as_escape_codes {
        return None;
    }

    let mod_bits: u32 = (if modifiers.contains(Modifiers::SHIFT) {
        1
    } else {
        0
    }) | (if modifiers.contains(Modifiers::ALT) {
        2
    } else {
        0
    }) | (if modifiers.contains(Modifiers::CTRL) {
        4
    } else {
        0
    });
    let report_all = flags.report_all_keys_as_escape_codes;

    let format_csi_u = |codepoint: u32, effective_mod_bits: u32| -> Vec<u8> {
        if effective_mod_bits > 0 {
            format!("\x1b[{};{}u", codepoint, 1 + effective_mod_bits).into_bytes()
        } else {
            format!("\x1b[{}u", codepoint).into_bytes()
        }
    };
    // A key that writes TEXT.
    let format_text = |codepoint: u32, effective_mod_bits: u32, text: char| -> Vec<u8> {
        if !flags.report_associated_text
            || !report_all
            || effective_mod_bits & (2 | 4) != 0
            || text.is_control()
        {
            return format_csi_u(codepoint, effective_mod_bits);
        }
        let modifiers = match effective_mod_bits {
            0 => String::new(),
            bits => (1 + bits).to_string(),
        };
        format!("\x1b[{};{};{}u", codepoint, modifiers, u32::from(text)).into_bytes()
    };

    match key {
        // Not CSI R, which is also the answer about the cursor.
        "<f3>" | "f3" => Some(match mod_bits {
            0 => b"\x1b[13~".to_vec(),
            bits => format!("\x1b[13;{}~", 1 + bits).into_bytes(),
        }),
        "<start_paste>" | "<end_paste>" | "<clear_scrollback>" | "<start>" | "<stop>" => None,
        "<escape>" | "ESC" => Some(format_csi_u(27, mod_bits)),
        "<tab>" | "TAB" => {
            if mod_bits != 0 || report_all {
                Some(format_csi_u(9, mod_bits))
            } else {
                None
            }
        }
        "<backtab>" | "<iso-lefttab>" => Some(format_csi_u(9, mod_bits | 1)),
        "<return>" | "RET" => {
            if mod_bits != 0 || report_all {
                Some(format_csi_u(13, mod_bits))
            } else {
                None
            }
        }
        "<backspace>" | "DEL" | "backspace" => {
            if mod_bits != 0 || report_all {
                Some(format_csi_u(127, mod_bits))
            } else {
                None
            }
        }
        // C-SPC is also C-@.
        "@" if mod_bits & 4 != 0 => Some(format_csi_u(32, mod_bits)),
        "SPC" => {
            // With Shift alone it is still text.
            if mod_bits & (2 | 4) != 0 || report_all {
                Some(format_text(32, mod_bits, ' '))
            } else {
                None
            }
        }
        "<kp-enter>" => {
            if mod_bits != 0 || report_all {
                Some(format_csi_u(57414, mod_bits))
            } else {
                None
            }
        }
        _ => {
            let mut chars = key.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            let has_ctrl_or_alt = (mod_bits & (2 | 4)) != 0;
            if has_ctrl_or_alt || report_all {
                let mut lower = c.to_lowercase();
                let (base_c, effective_bits) = match (lower.next(), lower.next()) {
                    (Some(small), None) if small != c => (small, mod_bits | 1),
                    _ => (c, mod_bits),
                };
                Some(format_text(base_c as u32, effective_bits, c))
            } else {
                None
            }
        }
    }
}

fn process_key(backend: &mut LibvtermBackend, key: &str, modifiers: Modifiers) {
    process_key_generic(backend, key, modifiers);
}

fn process_key_generic<B: VtBackend>(backend: &mut B, key: &str, modifiers: Modifiers) {
    match key {
        "<start_paste>" => backend.keyboard_start_paste(),
        "<end_paste>" => backend.keyboard_end_paste(),
        "<tab>" | "TAB" => backend.keyboard_key(TermKey::Tab, modifiers),
        "<backtab>" | "<iso-lefttab>" => {
            backend.keyboard_key(TermKey::Tab, modifiers | Modifiers::SHIFT)
        }
        "<backspace>" | "DEL" | "backspace" => backend.keyboard_key(TermKey::Backspace, modifiers),
        "<escape>" | "ESC" => backend.keyboard_key(TermKey::Escape, modifiers),
        "<return>" | "RET" => backend.keyboard_unichar('\r', modifiers),
        "<up>" | "up" => backend.keyboard_key(TermKey::Up, modifiers),
        "<down>" | "down" => backend.keyboard_key(TermKey::Down, modifiers),
        "<left>" | "left" => backend.keyboard_key(TermKey::Left, modifiers),
        "<right>" | "right" => backend.keyboard_key(TermKey::Right, modifiers),
        "<insert>" | "insert" => backend.keyboard_key(TermKey::Insert, modifiers),
        "<delete>" | "delete" => backend.keyboard_key(TermKey::Delete, modifiers),
        "<home>" | "home" => backend.keyboard_key(TermKey::Home, modifiers),
        "<end>" | "end" => backend.keyboard_key(TermKey::End, modifiers),
        "<prior>" | "prior" => backend.keyboard_key(TermKey::PageUp, modifiers),
        "<next>" | "next" => backend.keyboard_key(TermKey::PageDown, modifiers),
        "<f1>" | "f1" => backend.keyboard_key(TermKey::Function(1), modifiers),
        "<f2>" | "f2" => backend.keyboard_key(TermKey::Function(2), modifiers),
        "<f3>" | "f3" => backend.keyboard_key(TermKey::Function(3), modifiers),
        "<f4>" | "f4" => backend.keyboard_key(TermKey::Function(4), modifiers),
        "<f5>" | "f5" => backend.keyboard_key(TermKey::Function(5), modifiers),
        "<f6>" | "f6" => backend.keyboard_key(TermKey::Function(6), modifiers),
        "<f7>" | "f7" => backend.keyboard_key(TermKey::Function(7), modifiers),
        "<f8>" | "f8" => backend.keyboard_key(TermKey::Function(8), modifiers),
        "<f9>" | "f9" => backend.keyboard_key(TermKey::Function(9), modifiers),
        "<f10>" | "f10" => backend.keyboard_key(TermKey::Function(10), modifiers),
        "<f11>" | "f11" => backend.keyboard_key(TermKey::Function(11), modifiers),
        "<f12>" | "f12" => backend.keyboard_key(TermKey::Function(12), modifiers),
        "<kp-enter>" => backend.keyboard_key(TermKey::KeypadEnter, modifiers),
        "SPC" => backend.keyboard_unichar(' ', modifiers),
        "<clear_scrollback>" | "<start>" | "<stop>" => {}
        _ => {
            if key == "j" && modifiers.contains(Modifiers::CTRL) {
                backend.keyboard_unichar('\n', modifiers & Modifiers::ALT);
            } else if key == "/" && modifiers.contains(Modifiers::CTRL) {
                // Terminals send the byte of C-_.
                backend.keyboard_unichar('_', modifiers);
            } else if let Some(c) = key.chars().next() {
                if key.chars().count() == 1 {
                    backend.keyboard_unichar(c, modifiers);
                }
            }
        }
    }
}

macro_rules! with_term {
    ($env:expr, $term_handle:expr, |$term:ident, $backend:ident| $body:expr) => {{
        let handle_enum = verify_term_handle($term_handle)?;
        match handle_enum {
            TermHandleEnum::Libvterm(handle) => {
                let $term = handle.read();
                let mut $backend = $term.backend.write();
                $body
            }
            #[cfg(feature = "backend-ghostty")]
            TermHandleEnum::Ghostty(handle) => {
                let $term = handle.read();
                let mut $backend = $term.backend.write();
                $body
            }
            #[cfg(feature = "backend-wezterm")]
            TermHandleEnum::Wezterm(handle) => {
                let $term = handle.read();
                let mut $backend = $term.backend.write();
                $body
            }
                    #[cfg(feature = "backend-libvtermrs")]
            TermHandleEnum::Libvtermrs(handle) => {
                let $term = handle.read();
                let mut $backend = $term.backend.write();
                $body
            }
            #[cfg(feature = "backend-alacritty")]
            TermHandleEnum::Alacritty(handle) => {
                let $term = handle.read();
                let mut $backend = $term.backend.write();
                $body
            }
        }
    }};
}

macro_rules! with_term_read {
    ($env:expr, $term_handle:expr, |$term:ident, $backend:ident| $body:expr) => {{
        let handle_enum = verify_term_handle($term_handle)?;
        match handle_enum {
            TermHandleEnum::Libvterm(handle) => {
                let $term = handle.read();
                let $backend = $term.backend.read();
                $body
            }
            #[cfg(feature = "backend-ghostty")]
            TermHandleEnum::Ghostty(handle) => {
                let $term = handle.read();
                let $backend = $term.backend.read();
                $body
            }
            #[cfg(feature = "backend-wezterm")]
            TermHandleEnum::Wezterm(handle) => {
                let $term = handle.read();
                let $backend = $term.backend.read();
                $body
            }
            #[cfg(feature = "backend-libvtermrs")]
            TermHandleEnum::Libvtermrs(handle) => {
                let $term = handle.read();
                let $backend = $term.backend.read();
                $body
            }
            #[cfg(feature = "backend-alacritty")]
            TermHandleEnum::Alacritty(handle) => {
                let $term = handle.read();
                let $backend = $term.backend.read();
                $body
            }
        }
    }};
}

#[defun(name = "vtermrs--get-indexed-color")]
fn get_indexed_color<'a>(env: &'a Env, idx: i64, _args: Value<'a>) -> Result<Value<'a>> {
    let clamped = idx.clamp(0, 255) as u8;
    renderer::indexed_color_hex(clamped).into_lisp(env)
}

#[defun(name = "vtermrs--goto-line")]
fn goto_line(env: &Env, line: i64) -> Result<Value<'_>> {
    let l = if line < 1 { 1 } else { line };
    env.call("goto-line", [l.into_lisp(env)?])?;
    Ok(env.intern("nil")?)
}

#[defun(name = "vtermrs--delete-lines")]
fn delete_lines(env: &Env, line: i64, count: i64) -> Result<Value<'_>> {
    let l = if line < 1 { 1 } else { line };
    let c = if count < 0 { 0 } else { count };
    if c == 0 {
        return Ok(env.intern("nil")?);
    }
    env.call("goto-char", [env.call("point-min", [])?])?;
    let rem: i64 = env
        .call("forward-line", [(l - 1).into_lisp(env)?])?
        .into_rust()?;
    if rem != 0 || !env.call("bolp", [])?.is_not_nil() {
        return Ok(env.intern("nil")?);
    }
    let start = env.call("point", [])?;
    env.call("forward-line", [c.into_lisp(env)?])?;
    let end = env.call("point", [])?;
    env.call("delete-region", [start, end])?;
    Ok(env.intern("nil")?)
}

#[defun(name = "vtermrs--insert")]
fn insert_strings<'a>(env: &'a Env, objects: Value<'a>) -> Result<Value<'a>> {
    let len = env.call("length", [objects])?.into_rust::<i64>()?;
    for i in 0..len {
        let obj = env.call("nth", [i.into_lisp(env)?, objects])?;
        if let Ok(s) = obj.into_rust::<String>() {
            env.call("insert", [s.into_lisp(env)?])?;
        }
    }
    Ok(env.intern("nil")?)
}

#[defun]
fn parse_binary_frame<'a>(env: &'a Env, data: Value<'a>) -> Result<Value<'a>> {
    use crate::frame_protocol::ArchivedBinaryFrameData;
    use rkyv::rend::{u16_le, u64_le};

    let bytes: Vec<u8> = if data.is_not_nil() {
        let unibyte = env.call("string-as-unibyte", [data])?;
        unibyte.clone_string_contents()?
    } else {
        return Ok(env.intern("nil")?);
    };

    let mut aligned = rkyv::util::AlignedVec::<16>::with_capacity(bytes.len());
    aligned.extend_from_slice(&bytes);

    let archived = match rkyv::access::<ArchivedBinaryFrameData, rkyv::rancor::Error>(&aligned) {
        Ok(a) => a,
        Err(_) => return Ok(env.intern("nil")?),
    };

    let mut rows_list = Vec::new();
    for row in archived.rows.iter() {
        let mut cells_list = Vec::new();
        for cell in row.cells.iter() {
            let char_code: u32 = cell.char_code.into();
            let base_ch = char::from_u32(char_code).unwrap_or(' ');
            let mut ch_str = String::new();
            ch_str.push(if base_ch == '\n' || base_ch == '\r' || base_ch == '\0' {
                ' '
            } else {
                base_ch
            });
            for extra in cell.extra_chars.iter() {
                let cp: u32 = (*extra).into();
                if let Some(ec) = char::from_u32(cp) {
                    if ec != '\0' && ec != '\n' && ec != '\r' {
                        ch_str.push(ec);
                    }
                }
            }
            let fg = archived_color_to_lisp(env, &cell.fg)?;
            let bg = archived_color_to_lisp(env, &cell.bg)?;

            let ul_color = if let Some(c) = cell.attrs.underline_color.as_ref() {
                archived_color_to_lisp(env, c)?
            } else {
                env.intern("nil")?
            };
            let attrs = env.call(
                "list",
                &[
                    env.intern(":bold")?,
                    (cell.attrs.bold).into_lisp(env)?,
                    env.intern(":dim")?,
                    (cell.attrs.dim).into_lisp(env)?,
                    env.intern(":italic")?,
                    (cell.attrs.italic).into_lisp(env)?,
                    env.intern(":underline")?,
                    (cell.attrs.underline).into_lisp(env)?,
                    env.intern(":underline-style")?,
                    (cell.attrs.underline_style as i64).into_lisp(env)?,
                    env.intern(":underline-color")?,
                    ul_color,
                    env.intern(":blink")?,
                    (cell.attrs.blink).into_lisp(env)?,
                    env.intern(":reverse")?,
                    (cell.attrs.reverse).into_lisp(env)?,
                    env.intern(":hidden")?,
                    (cell.attrs.hidden).into_lisp(env)?,
                    env.intern(":strike")?,
                    (cell.attrs.strikethrough).into_lisp(env)?,
                ],
            )?;

            let cell_plist = env.call(
                "list",
                [
                    env.intern(":char")?,
                    ch_str.into_lisp(env)?,
                    env.intern(":fg")?,
                    fg,
                    env.intern(":bg")?,
                    bg,
                    env.intern(":attrs")?,
                    attrs,
                    env.intern(":width")?,
                    (cell.width as i64).into_lisp(env)?,
                ],
            )?;
            cells_list.push(cell_plist);
        }

        let cells_vec = env.call("vector", cells_list.as_slice())?;
        let index: u16 = u16_le::from(row.index).into();
        let hash: u64 = u64_le::from(row.hash).into();
        let row_plist = env.call(
            "list",
            [
                env.intern(":index")?,
                (index as i64).into_lisp(env)?,
                env.intern(":hash")?,
                (hash as i64).into_lisp(env)?,
                env.intern(":cells")?,
                cells_vec,
            ],
        )?;
        rows_list.push(row_plist);
    }

    let mut events_list = Vec::new();
    for event in archived.events.iter() {
        use crate::frame_protocol::ArchivedBinaryTermEvent;
        let event_plist = match event {
            ArchivedBinaryTermEvent::Bell => {
                env.call("list", [env.intern(":type")?, env.intern("bell")?])?
            }
            ArchivedBinaryTermEvent::TitleChanged(title) => env.call(
                "list",
                [
                    env.intern(":type")?,
                    env.intern("title-changed")?,
                    env.intern(":title")?,
                    title.as_str().into_lisp(env)?,
                ],
            )?,
            ArchivedBinaryTermEvent::DirectoryChanged(path) => env.call(
                "list",
                [
                    env.intern(":type")?,
                    env.intern("directory-changed")?,
                    env.intern(":path")?,
                    path.as_str().into_lisp(env)?,
                ],
            )?,
            ArchivedBinaryTermEvent::ClipboardSet { selection, data } => env.call(
                "list",
                [
                    env.intern(":type")?,
                    env.intern("clipboard-set")?,
                    env.intern(":selection")?,
                    selection.as_str().into_lisp(env)?,
                    env.intern(":data")?,
                    data.as_str().into_lisp(env)?,
                ],
            )?,
            ArchivedBinaryTermEvent::ClipboardQuery { selection } => env.call(
                "list",
                [
                    env.intern(":type")?,
                    env.intern("clipboard-query")?,
                    env.intern(":selection")?,
                    selection.as_str().into_lisp(env)?,
                ],
            )?,
            ArchivedBinaryTermEvent::MouseModeChanged { mode, enabled } => {
                let mode_val: u16 = (*mode).into();
                env.call(
                    "list",
                    [
                        env.intern(":type")?,
                        env.intern("mouse-mode-changed")?,
                        env.intern(":mode")?,
                        (mode_val as i64).into_lisp(env)?,
                        env.intern(":enabled")?,
                        (*enabled).into_lisp(env)?,
                    ],
                )?
            }
            ArchivedBinaryTermEvent::ProgramStatus {
                state,
                kind,
                progress,
                id,
                app,
                title,
                msg,
            } => {
                let opt_str = |o: &rkyv::option::ArchivedOption<rkyv::string::ArchivedString>| {
                    if let Some(s) = o.as_ref() {
                        s.as_str().into_lisp(env)
                    } else {
                        env.intern("nil")
                    }
                };
                let prog_val = if let Some(p) = progress.as_ref() {
                    (*p as i64).into_lisp(env)?
                } else {
                    env.intern("nil")?
                };
                env.call(
                    "list",
                    &[
                        env.intern(":type")?,
                        env.intern("program-status")?,
                        env.intern(":state")?,
                        state.as_str().into_lisp(env)?,
                        env.intern(":kind")?,
                        opt_str(kind)?,
                        env.intern(":progress")?,
                        prog_val,
                        env.intern(":id")?,
                        opt_str(id)?,
                        env.intern(":app")?,
                        opt_str(app)?,
                        env.intern(":title")?,
                        opt_str(title)?,
                        env.intern(":msg")?,
                        opt_str(msg)?,
                    ],
                )?
            }
            ArchivedBinaryTermEvent::FocusEventsChanged(enabled) => env.call(
                "list",
                [
                    env.intern(":type")?,
                    env.intern("focus-events-changed")?,
                    env.intern(":enabled")?,
                    (*enabled).into_lisp(env)?,
                ],
            )?,
            ArchivedBinaryTermEvent::BracketedPasteChanged(enabled) => env.call(
                "list",
                [
                    env.intern(":type")?,
                    env.intern("bracketed-paste-changed")?,
                    env.intern(":enabled")?,
                    (*enabled).into_lisp(env)?,
                ],
            )?,
            ArchivedBinaryTermEvent::ApplicationCursorKeysChanged(enabled) => env.call(
                "list",
                [
                    env.intern(":type")?,
                    env.intern("application-cursor-keys-changed")?,
                    env.intern(":enabled")?,
                    (*enabled).into_lisp(env)?,
                ],
            )?,
            ArchivedBinaryTermEvent::KittyKeyboardFlagsChanged(flags) => env.call(
                "list",
                [
                    env.intern(":type")?,
                    env.intern("kitty-keyboard-flags-changed")?,
                    env.intern(":flags")?,
                    (flags.to_native() as i64).into_lisp(env)?,
                ],
            )?,
            ArchivedBinaryTermEvent::CursorShapeChanged(shape) => env.call(
                "list",
                [
                    env.intern(":type")?,
                    env.intern("cursor-shape-changed")?,
                    env.intern(":shape")?,
                    shape.as_str().into_lisp(env)?,
                ],
            )?,
        };
        events_list.push(event_plist);
    }

    let title = if let Some(t) = archived.title.as_ref() {
        t.as_str().into_lisp(env)?
    } else {
        env.intern("nil")?
    };

    let directory = if let Some(d) = archived.directory.as_ref() {
        d.as_str().into_lisp(env)?
    } else {
        env.intern("nil")?
    };

    let rows_vec = env.call("vector", rows_list.as_slice())?;
    let events_vec = env.call("vector", events_list.as_slice())?;

    let cursor_row: u16 = u16_le::from(archived.cursor_row).into();
    let cursor_col: u16 = u16_le::from(archived.cursor_col).into();
    let num_rows: u16 = u16_le::from(archived.num_rows).into();
    let num_cols: u16 = u16_le::from(archived.num_cols).into();

    let result1 = env.call(
        "list",
        [
            env.intern(":rows")?,
            rows_vec,
            env.intern(":cursor-row")?,
            (cursor_row as i64).into_lisp(env)?,
            env.intern(":cursor-col")?,
            (cursor_col as i64).into_lisp(env)?,
            env.intern(":cursor-visible")?,
            archived.cursor_visible.into_lisp(env)?,
            env.intern(":title")?,
            title,
            env.intern(":directory")?,
            directory,
        ],
    )?;

    let result2 = env.call(
        "list",
        [
            env.intern(":num-rows")?,
            (num_rows as i64).into_lisp(env)?,
            env.intern(":num-cols")?,
            (num_cols as i64).into_lisp(env)?,
            env.intern(":full-frame")?,
            archived.is_full_frame.into_lisp(env)?,
            env.intern(":events")?,
            events_vec,
        ],
    )?;

    env.call("append", [result1, result2])
}

fn archived_color_to_lisp<'a>(
    env: &'a Env,
    color: &crate::frame_protocol::ArchivedBinaryColor,
) -> Result<Value<'a>> {
    use crate::frame_protocol::ArchivedBinaryColor;
    match color {
        ArchivedBinaryColor::Default => env.intern("nil"),
        ArchivedBinaryColor::Indexed(i) => env.call(
            "list",
            [env.intern(":indexed")?, (*i as i64).into_lisp(env)?],
        ),
        ArchivedBinaryColor::Rgb(r, g, b) => {
            let hex = format!("#{:02x}{:02x}{:02x}", r, g, b);
            hex.into_lisp(env)
        }
    }
}

#[defun]
fn send_string<'a>(env: &'a Env, term_handle: Value<'a>, input: String) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;

    // Chunk large pastes into <= 512-byte UTF-8 slices and drain backend output
    // after each chunk so libvtermrs's 4096-byte output buffer never overflows (H2).
    const MAX_CHUNK_BYTES: usize = 512;
    let mut output = Vec::new();
    let mut buf = [0u8; 4096];

    fn send_and_drain<B: BackendExt + Send + Sync + 'static>(
        term: &Term<B>,
        input: &str,
        buf: &mut [u8; 4096],
        output: &mut Vec<u8>,
    ) {
        let mut start = 0;
        while start < input.len() {
            let mut end = (start + MAX_CHUNK_BYTES).min(input.len());
            while end > start && !input.is_char_boundary(end) {
                end -= 1;
            }
            if end == start {
                end = input.len();
            }
            {
                let mut backend = term.backend.write();
                backend.keyboard_string(&input[start..end]);
            }
            loop {
                let n = term.read_output(buf);
                if n == 0 {
                    break;
                }
                output.extend_from_slice(&buf[..n]);
            }
            start = end;
        }
    }

    match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            send_and_drain(&term, &input, &mut buf, &mut output);
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            send_and_drain(&term, &input, &mut buf, &mut output);
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            send_and_drain(&term, &input, &mut buf, &mut output);
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            send_and_drain(&term, &input, &mut buf, &mut output);
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            send_and_drain(&term, &input, &mut buf, &mut output);
        }
    }

    if output.is_empty() {
        return env.intern("nil");
    }

    let output_str = String::from_utf8_lossy(&output)
        .into_owned()
        .into_lisp(env)?;
    Ok(output_str)
}

#[defun]
fn write_input<'a>(env: &'a Env, term_handle: Value<'a>, input: Value<'a>) -> Result<Value<'a>> {
    let bytes = match input.clone_string_contents() {
        Ok(b) => b,
        Err(_) => {
            // Fallback for multibyte Emacs strings containing raw-byte characters
            // (#x3FFF80..#x3FFFFF), e.g., when a utf-8-unix PTY receives non-UTF-8 bytes.
            let encoded = env.call("encode-coding-string", [input, env.intern("utf-8")?])?;
            encoded.clone_string_contents()?
        }
    };
    let handle_enum = verify_term_handle(term_handle)?;

    match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            term.write_input(&bytes)?;
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            term.write_input(&bytes)?;
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            term.write_input(&bytes)?;
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            term.write_input(&bytes)?;
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            term.write_input(&bytes)?;
        }
    }

    0i64.into_lisp(env)
}

fn do_redraw_impl<'a, B: BackendExt + Send + Sync + 'static>(
    env: &'a Env,
    term: &Term<B>,
    force_redraw: bool,
) -> Result<Value<'a>> {
    // Check DEC 2026 synchronized output BEFORE draining render events so
    // ScrollbackPush/ScrollbackClear/AltScreenChanged are never lost while
    // rendering is deferred. Return `sync-pending` so Elisp schedules a retry.
    if !force_redraw && term.is_sync_output_active() {
        return env.intern("sync-pending");
    }

    let clear_dropped = term.event_channel.take_scrollback_clear_dropped();
    let events = term.drain_render_events();
    let resync_needed = term.event_channel.take_resync_needed();
    let mut scrollback_count = 0i64;
    let mut scrollback_popped = 0i64;
    let mut scrollback_cleared = clear_dropped;
    let mut alt_screen_change: Option<bool> = None;

    if clear_dropped {
        term.scrollback.write().clear();
    }

    for event in events {
        match event {
            crate::event::TermEvent::ScrollbackPush(line) => {
                term.push_scrollback(line);
                scrollback_count += 1;
            }
            crate::event::TermEvent::ScrollbackPushBatch(lines) => {
                let batch_len = lines.len();
                for line in lines {
                    term.push_scrollback(line);
                }
                scrollback_count += batch_len as i64;
            }
            crate::event::TermEvent::ScrollbackPop(count) => {
                let mut scrollback = term.scrollback.write();
                for _ in 0..count {
                    if scrollback.pop_newest().is_none() {
                        break;
                    }
                    if scrollback_count > 0 {
                        scrollback_count -= 1;
                    } else {
                        scrollback_popped += 1;
                    }
                }
            }
            crate::event::TermEvent::ScrollbackClear => {
                term.scrollback.write().clear();
                scrollback_count = 0;
                scrollback_popped = 0;
                scrollback_cleared = true;
            }
            crate::event::TermEvent::AltScreenChanged(active) => alt_screen_change = Some(active),
            _ => {}
        }
    }

    let mut backend = term.backend.write();
    let height = backend.get_rows() as i64;
    let buffer_empty = height > 0 && {
        let pmin: i64 = env.call("point-min", [])?.into_rust()?;
        let pmax: i64 = env.call("point-max", [])?.into_rust()?;
        pmin == pmax
    };
    let needs_render = backend.is_invalidated()
        || force_redraw
        || resync_needed
        || alt_screen_change.is_some()
        || scrollback_count > 0
        || scrollback_cleared
        || scrollback_popped > 0
        || buffer_empty
        || term.renderer.lock().needs_full_rebuild();

    if needs_render {
        let mut damage = if buffer_empty || resync_needed {
            crate::backend::DamageRegion {
                start_row: 0,
                end_row: height as u16,
                is_full_redraw: true,
            }
        } else {
            backend.get_damage()
        };
        let mut renderer = term.renderer.lock();

        if scrollback_cleared {
            renderer.clear_scrollback();
            renderer.clear_row_cache();
        }
        if scrollback_popped > 0 {
            for _ in 0..scrollback_popped {
                renderer.mark_scrollback_popped();
            }
        }

        if let Some(active) = alt_screen_change {
            if renderer.set_alt_screen(active, height) {
                damage.start_row = 0;
                damage.end_row = height as u16;
                damage.is_full_redraw = true;
            }
        }

        // Apply resync AFTER queued alt_screen_change so live backend state is never
        // overwritten by a stale pre-overflow event (H6), and re-emit protocol
        // state snapshots (mouse, focus, bracketed paste) on queue saturation.
        if resync_needed {
            let live_alt = backend.is_alt_screen();
            if renderer.set_alt_screen(live_alt, height) {
                damage.start_row = 0;
                damage.end_row = height as u16;
                damage.is_full_redraw = true;
            }
            renderer.clear_row_cache();
            let snap = term.interceptor.lock().snapshot_full_protocol_events();
            let sender = term.event_channel.sender();
            for ev in snap {
                sender.send(ev);
            }
        }

        if scrollback_count > 0 && !renderer.is_alt_screen() {
            renderer.add_scrollback_pending(scrollback_count);
        }

        if force_redraw {
            damage.start_row = 0;
            damage.end_row = height as u16;
            damage.is_full_redraw = true;
        }

        let scrollback = term.scrollback.read();
        renderer.render_and_flush_with_scrollback(env, &*backend, &scrollback, &damage)?;
        backend.clear_damage();
        backend.clear_invalidated();
    } else {
        let mut renderer = term.renderer.lock();
        if renderer.needs_cursor_sync(env, &*backend) {
            renderer.sync_cursor_only(env, &*backend)?;
        }
    }

    env.intern("nil")
}

#[defun]
fn sync_scrollback_window<'a>(
    env: &'a Env,
    term_handle: Value<'a>,
    sb_current: i64,
    window_start: i64,
    window_limit: i64,
) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;
    let ws = window_start.max(0) as usize;
    let wl = window_limit.max(0) as usize;
    match handle_enum {
        TermHandleEnum::Libvterm(h) => {
            let t = h.read();
            let h_rows = t.backend.read().get_rows() as i64;
            t.renderer.lock().sync_scrollback_window(sb_current, ws, wl, h_rows);
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(h) => {
            let t = h.read();
            let h_rows = t.backend.read().get_rows() as i64;
            t.renderer.lock().sync_scrollback_window(sb_current, ws, wl, h_rows);
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(h) => {
            let t = h.read();
            let h_rows = t.backend.read().get_rows() as i64;
            t.renderer.lock().sync_scrollback_window(sb_current, ws, wl, h_rows);
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(h) => {
            let t = h.read();
            let h_rows = t.backend.read().get_rows() as i64;
            t.renderer.lock().sync_scrollback_window(sb_current, ws, wl, h_rows);
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(h) => {
            let t = h.read();
            let h_rows = t.backend.read().get_rows() as i64;
            t.renderer.lock().sync_scrollback_window(sb_current, ws, wl, h_rows);
        }
    }
    env.intern("t")
}

#[defun]
fn get_scrollback_slice<'a>(
    env: &'a Env,
    term_handle: Value<'a>,
    start: i64,
    count: i64,
) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;

    let start_usize = if start < 0 { 0 } else { start as usize };
    let count_usize = if count < 0 { 0 } else { count as usize };

    let slice = match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            let guard = term.scrollback.read();
            guard.get_oldest_range(start_usize, count_usize)
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            let guard = term.scrollback.read();
            guard.get_oldest_range(start_usize, count_usize)
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            let guard = term.scrollback.read();
            guard.get_oldest_range(start_usize, count_usize)
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            let guard = term.scrollback.read();
            guard.get_oldest_range(start_usize, count_usize)
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            let guard = term.scrollback.read();
            guard.get_oldest_range(start_usize, count_usize)
        }
    };

    let mut result_vec: Vec<Value<'a>> = Vec::with_capacity(slice.len());
    let face_builder = BatchRenderer::new();

    for line in slice.iter() {
        let cols = line.cells.len().min(u16::MAX as usize) as u16;
        let (text, raw_spans) =
            BatchRenderer::build_scrollback_line_text_and_spans(&line.cells, cols);
        let mut spans_vec: Vec<Value> = Vec::with_capacity(raw_spans.len());
        for (s, e, fg, bg, attrs, ul_style, ul_color) in raw_spans {
            let face = face_builder.build_face_with_underline(
                env, &fg, &bg, &attrs, &ul_style, &ul_color,
            )?;
            if face.is_not_nil() && e > s {
                spans_vec.push(env.call(
                    "vector",
                    [(s as i64).into_lisp(env)?, (e as i64).into_lisp(env)?, face],
                )?);
            }
        }

        let spans_val = env.call("vector", &spans_vec)?;
        let line_val = env.call("vector", [text.into_lisp(env)?, spans_val])?;
        result_vec.push(line_val);
    }

    let result = env.call("vector", &result_vec)?;
    Ok(result)
}

#[defun]
fn get_scrollback_len<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;
    let len = match handle_enum {
        TermHandleEnum::Libvterm(handle) => handle.read().scrollback_len(),
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => handle.read().scrollback_len(),
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => handle.read().scrollback_len(),
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => handle.read().scrollback_len(),
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => handle.read().scrollback_len(),
    };
    (len as i64).into_lisp(env)
}

/// Return the OSC 8 links to show after a redraw, or nil when there are none:
/// `(SCREEN-START (LINE COL TEXT URI SETTLED) ...)`, newest first, with 1-based
/// buffer lines. SETTLED means the link was already returned as part of the
/// scrollback. With ALL, include scrollback links that were returned before.
#[defun]
fn visible_links<'a>(env: &'a Env, term_handle: Value<'a>, all: Value<'a>) -> Result<Value<'a>> {
    let all = all.is_not_nil();
    let links = match verify_term_handle(term_handle)? {
        TermHandleEnum::Libvterm(handle) => handle.read().visible_links(all),
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => handle.read().visible_links(all),
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => handle.read().visible_links(all),
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => handle.read().visible_links(all),
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => handle.read().visible_links(all),
    };
    let Some((screen_start, spans)) = links else {
        return ().into_lisp(env);
    };
    let mut list = Vec::with_capacity(spans.len() + 1);
    list.push(screen_start.into_lisp(env)?);
    for (line, span, settled) in spans {
        list.push(env.call(
            "list",
            [
                line.into_lisp(env)?,
                (span.col as i64).into_lisp(env)?,
                span.text.into_lisp(env)?,
                span.uri.into_lisp(env)?,
                settled.into_lisp(env)?,
            ],
        )?);
    }
    env.call("list", list.as_slice())
}

/// The buffer line that terminal line 0 has now that the buffer was redrawn, or
/// nil on the alternate screen.
#[defun]
fn line_origin<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    let origin = match verify_term_handle(term_handle)? {
        TermHandleEnum::Libvterm(handle) => handle.read().line_origin(),
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => handle.read().line_origin(),
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => handle.read().line_origin(),
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => handle.read().line_origin(),
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => handle.read().line_origin(),
    };
    origin.into_lisp(env)
}

/// Return `((LINE . COLUMN)...)`: where the shell said that its prompts end, in
/// ascending order. Lines count from the start of the terminal.
#[defun]
fn prompts<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    let prompts = match verify_term_handle(term_handle)? {
        TermHandleEnum::Libvterm(handle) => handle.read().prompts(),
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => handle.read().prompts(),
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => handle.read().prompts(),
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => handle.read().prompts(),
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => handle.read().prompts(),
    };
    let mut list = Vec::with_capacity(prompts.len());
    for (line, col) in prompts {
        list.push(env.cons(line, i64::from(col))?);
    }
    env.call("list", list.as_slice())
}

/// Return the message LINE of the session server, whose rows are finished text.
/// This is what `vtermrs--server-parse-json' returns, but Emacs makes no object
/// for each run of cells, whose collection took most of the time.
#[defun]
fn server_read_message(env: &Env, line: String) -> Result<Value<'_>> {
    server_message::read(env, &line)
}

/// Return the message that sends TEXT as input SEQ to the session SESSION_ID.
#[defun]
fn server_input_message(session_id: String, seq: i64, text: String) -> Result<String> {
    Ok(server_message::input_line(&session_id, seq, text.as_bytes()))
}

/// Return `((LINE . SPACES)...)`: the 1-based buffer lines from FIRST to LAST
/// whose text goes on in the next line, and how many spaces it ends with.
#[defun]
fn wrapped_lines<'a>(
    env: &'a Env,
    term_handle: Value<'a>,
    first: i64,
    last: i64,
) -> Result<Value<'a>> {
    let lines = match verify_term_handle(term_handle)? {
        TermHandleEnum::Libvterm(handle) => handle.read().wrapped_lines(first, last),
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => handle.read().wrapped_lines(first, last),
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => handle.read().wrapped_lines(first, last),
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => handle.read().wrapped_lines(first, last),
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => handle.read().wrapped_lines(first, last),
    };
    let mut list = Vec::with_capacity(lines.len());
    for (line, spaces) in lines {
        list.push(env.cons(line, spaces)?);
    }
    env.call("list", list.as_slice())
}

/// Return what happened to images since the last call, after a redraw, or nil:
/// `(ORIGIN LAST-LINE SCREEN-START ALT OP...)`. Line L of the main screen is the
/// buffer line ORIGIN + L, 1-based. ALT means that the alternate screen is
/// shown. OP is `(place LINE COL ALT)`, `(erase LINE ALT)`,
/// `(move FIRST LAST BY ALT)` or `(reflow (LINE . BY)...)`; see `ImageOp`.
/// With SHOWN, the caller has images to place, so the reply is never nil.
#[defun]
fn image_ops<'a>(env: &'a Env, term_handle: Value<'a>, shown: Value<'a>) -> Result<Value<'a>> {
    let shown = shown.is_not_nil();
    let reply = match verify_term_handle(term_handle)? {
        TermHandleEnum::Libvterm(handle) => handle.read().image_ops(shown),
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => handle.read().image_ops(shown),
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => handle.read().image_ops(shown),
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => handle.read().image_ops(shown),
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => handle.read().image_ops(shown),
    };
    let Some((origin, last_line, screen_start, alt, ops)) = reply else {
        return ().into_lisp(env);
    };
    let mut list = vec![
        origin.into_lisp(env)?,
        last_line.into_lisp(env)?,
        screen_start.into_lisp(env)?,
        alt.into_lisp(env)?,
    ];
    for op in ops {
        use crate::images::ImageOp;
        list.push(match op {
            ImageOp::Place { line, col, alt } => env.call(
                "list",
                [
                    env.intern("place")?,
                    line.into_lisp(env)?,
                    (col as i64).into_lisp(env)?,
                    alt.into_lisp(env)?,
                ],
            )?,
            ImageOp::Delete { line, col, z, alt } => env.call(
                "list",
                [
                    env.intern("delete")?,
                    line.into_lisp(env)?,
                    col.map(i64::from).into_lisp(env)?,
                    z.map(i64::from).into_lisp(env)?,
                    alt.into_lisp(env)?,
                ],
            )?,
            ImageOp::EraseFrom { line, alt } => env.call(
                "list",
                [env.intern("erase")?, line.into_lisp(env)?, alt.into_lisp(env)?],
            )?,
            ImageOp::Move { first, last, by, alt } => env.call(
                "list",
                [
                    env.intern("move")?,
                    first.into_lisp(env)?,
                    last.into_lisp(env)?,
                    by.into_lisp(env)?,
                    alt.into_lisp(env)?,
                ],
            )?,
            ImageOp::Reflow(moves) => {
                let mut op = vec![env.intern("reflow")?];
                for (line, by) in moves {
                    op.push(env.cons(line, by)?);
                }
                env.call("list", op.as_slice())?
            }
        });
    }
    env.call("list", list.as_slice())
}

#[defun]
fn redraw<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;

    match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            do_redraw_impl(env, &term, false)
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            do_redraw_impl(env, &term, false)
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            do_redraw_impl(env, &term, false)
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            do_redraw_impl(env, &term, false)
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            do_redraw_impl(env, &term, false)
        }
    }
}

#[defun]
fn redraw_force<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;

    match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            do_redraw_impl(env, &term, true)
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            do_redraw_impl(env, &term, true)
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            do_redraw_impl(env, &term, true)
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            do_redraw_impl(env, &term, true)
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            do_redraw_impl(env, &term, true)
        }
    }
}

#[defun]
fn poll_events<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    use crate::event::TermEvent;

    let handle_enum = verify_term_handle(term_handle)?;

    let events = match handle_enum {
        TermHandleEnum::Libvterm(handle) => handle.read().drain_protocol_events(),
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => handle.read().drain_protocol_events(),
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => handle.read().drain_protocol_events(),
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => handle.read().drain_protocol_events(),
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => handle.read().drain_protocol_events(),
    };

    if events.is_empty() {
        return env.intern("nil");
    }

    let mut rang_bell = false;
    let mut result_events: Vec<Value<'a>> = Vec::new();

    for event in &events {
        match event {
            TermEvent::Damage { .. } => {}
            TermEvent::Bell => {
                if !rang_bell {
                    rang_bell = true;
                    result_events.push(env.call("list", [env.intern("bell")?])?);
                }
            }
            TermEvent::ProcessExited(code) => {
                env.call("run-hooks", [env.intern("vtermrs-exit-functions")?])?;
                if *code != 0 {
                    env.message(format!("Process exited with code {}", code))?;
                }
            }
            TermEvent::ClipboardSet { selection, data } => {
                let sel_val = match selection {
                    crate::event::ClipboardSelection::Primary => env.intern("primary")?,
                    crate::event::ClipboardSelection::Clipboard => env.intern("clipboard")?,
                    crate::event::ClipboardSelection::Both => env.intern("both")?,
                    crate::event::ClipboardSelection::Custom(s) => s.as_str().into_lisp(env)?,
                };
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("clipboard-set")?,
                        sel_val,
                        data.clone().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::ClipboardQuery(selection) => {
                let sel_val = match selection {
                    crate::event::ClipboardSelection::Primary => env.intern("primary")?,
                    crate::event::ClipboardSelection::Clipboard => env.intern("clipboard")?,
                    crate::event::ClipboardSelection::Both => env.intern("both")?,
                    crate::event::ClipboardSelection::Custom(s) => s.as_str().into_lisp(env)?,
                };
                result_events.push(env.call(
                    "list",
                    [env.intern("clipboard-query")?, sel_val],
                )?);
            }
            TermEvent::MouseModeChanged { mode, enabled } => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("mouse-mode-changed")?,
                        (*mode as i64).into_lisp(env)?,
                        if *enabled {
                            env.intern("t")?
                        } else {
                            env.intern("nil")?
                        },
                    ],
                )?);
            }
            TermEvent::CursorVisibilityChanged(visible) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("cursor-visibility")?,
                        if *visible {
                            env.intern("t")?
                        } else {
                            env.intern("nil")?
                        },
                    ],
                )?);
            }
            TermEvent::Notification(notif) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("notification")?,
                        notif.title.clone().unwrap_or_default().into_lisp(env)?,
                        notif.body.clone().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::ProgramStatus(st) => {
                let kind_val = match st.kind {
                    Some(k) => k.as_str().into_lisp(env)?,
                    None => env.intern("nil")?,
                };
                let progress_val = match st.progress {
                    Some(p) => (p as i64).into_lisp(env)?,
                    None => env.intern("nil")?,
                };
                let id_val = match st.id {
                    Some(ref s) => s.clone().into_lisp(env)?,
                    None => env.intern("nil")?,
                };
                let app_val = match st.app {
                    Some(ref s) => s.clone().into_lisp(env)?,
                    None => env.intern("nil")?,
                };
                let title_val = match st.title {
                    Some(ref s) => s.clone().into_lisp(env)?,
                    None => env.intern("nil")?,
                };
                let msg_val = match st.msg {
                    Some(ref s) => s.clone().into_lisp(env)?,
                    None => env.intern("nil")?,
                };
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("program-status")?,
                        st.state.as_str().into_lisp(env)?,
                        kind_val,
                        progress_val,
                        id_val,
                        app_val,
                        title_val,
                        msg_val,
                    ],
                )?);
            }
            TermEvent::ProgramStatusQuery => {
                result_events.push(env.call("list", [env.intern("program-status-query")?])?);
            }
            TermEvent::FocusEventsChanged(enabled) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("focus-events-changed")?,
                        if *enabled {
                            env.intern("t")?
                        } else {
                            env.intern("nil")?
                        },
                    ],
                )?);
            }
            TermEvent::BracketedPasteChanged(enabled) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("bracketed-paste-changed")?,
                        if *enabled {
                            env.intern("t")?
                        } else {
                            env.intern("nil")?
                        },
                    ],
                )?);
            }
            TermEvent::TerminalReply(reply) => {
                result_events.push(env.call(
                    "list",
                    [env.intern("terminal-reply")?, reply.clone().into_lisp(env)?],
                )?);
            }
            TermEvent::HostDirectoryChanged(host, dir) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("host-directory-changed")?,
                        host.clone().into_lisp(env)?,
                        dir.clone().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::DirectoryChanged(dir) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("directory-changed")?,
                        dir.clone().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::TitleChanged(title) => {
                result_events.push(env.call(
                    "list",
                    [env.intern("title-changed")?, title.clone().into_lisp(env)?],
                )?);
            }
            TermEvent::BadgeChanged(badge) => {
                result_events.push(env.call(
                    "list",
                    [env.intern("badge-changed")?, badge.clone().into_lisp(env)?],
                )?);
            }
            TermEvent::UserVarChanged { name, value } => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("user-var-changed")?,
                        name.clone().into_lisp(env)?,
                        value.clone().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::AttentionRequest(urgent) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("attention-request")?,
                        if *urgent {
                            env.intern("t")?
                        } else {
                            env.intern("nil")?
                        },
                    ],
                )?);
            }
            TermEvent::InlineImage(img) => {
                use crate::image_storage::ImageSource;
                let width_str = image_update::dimension(img.width.as_ref());
                let height_str = image_update::dimension(img.height.as_ref());

                let (source_type, source_data) = match &img.source {
                    Some(ImageSource::TempFile(path)) => {
                        ("temp-file".to_string(), path.to_string_lossy().to_string())
                    }
                    Some(ImageSource::LocalFile(path)) => {
                        ("file".to_string(), path.to_string_lossy().to_string())
                    }
                    Some(ImageSource::Inline(data)) => {
                        use base64_simd::STANDARD as BASE64;
                        ("inline".to_string(), BASE64.encode_to_string(data))
                    }
                    None => {
                        use base64_simd::STANDARD as BASE64;
                        ("inline".to_string(), BASE64.encode_to_string(&img.data))
                    }
                    Some(ImageSource::SharedMemory { name, .. }) => {
                        ("shm".to_string(), name.clone())
                    }
                    Some(ImageSource::Rejected { reason }) => {
                        ("rejected".to_string(), reason.clone())
                    }
                };

                result_events.push(env.call(
                    "list",
                    [
                        env.intern("inline-image")?,
                        img.name.clone().unwrap_or_default().into_lisp(env)?,
                        source_type.into_lisp(env)?,
                        source_data.into_lisp(env)?,
                        width_str.into_lisp(env)?,
                        height_str.into_lisp(env)?,
                        if img.preserve_aspect_ratio {
                            env.intern("t")?
                        } else {
                            env.intern("nil")?
                        },
                    ],
                )?);
            }
            TermEvent::FileTransfer(file) => {
                use base64_simd::STANDARD as BASE64;
                let data_b64 = BASE64.encode_to_string(&file.data);
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("file-transfer")?,
                        file.name.clone().into_lisp(env)?,
                        data_b64.into_lisp(env)?,
                        (file.size.unwrap_or(0) as i64).into_lisp(env)?,
                        if file.inline {
                            env.intern("t")?
                        } else {
                            env.intern("nil")?
                        },
                    ],
                )?);
            }
            TermEvent::AudioData(audio) => {
                use base64_simd::STANDARD as BASE64;
                let data_b64 = BASE64.encode_to_string(&audio.data);
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("audio-data")?,
                        audio.name.clone().unwrap_or_default().into_lisp(env)?,
                        data_b64.into_lisp(env)?,
                        audio.mime_type.clone().unwrap_or_default().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::KittyImage(img) => {
                use crate::image_storage::ImageSource;
                let action_str = kitty_action_name(img);

                let (format_str, source_type, source_data) =
                    if let Some(converted) = prepare_kitty_image_payload(img) {
                        converted
                    } else {
                        let format_str = format!("{:?}", img.format);
                        let (source_type, source_data) = match &img.source {
                            Some(ImageSource::TempFile(path)) => {
                                ("temp-file".to_string(), path.to_string_lossy().to_string())
                            }
                            Some(ImageSource::LocalFile(path)) => {
                                ("file".to_string(), path.to_string_lossy().to_string())
                            }
                            Some(ImageSource::Inline(data)) => {
                                use base64_simd::STANDARD as BASE64;
                                ("inline".to_string(), BASE64.encode_to_string(data))
                            }
                            None => {
                                use base64_simd::STANDARD as BASE64;
                                ("inline".to_string(), BASE64.encode_to_string(&img.data))
                            }
                            Some(ImageSource::SharedMemory { name, .. }) => {
                                ("shm".to_string(), name.clone())
                            }
                            Some(ImageSource::Rejected { reason }) => {
                                ("rejected".to_string(), reason.clone())
                            }
                        };
                        (format_str, source_type, source_data)
                    };

                let (columns, rows) = img.display_cells();
                let source_area = match img.source_area() {
                    Some(area) => {
                        let mut numbers = Vec::with_capacity(area.len());
                        for n in area {
                            numbers.push((n as i64).into_lisp(env)?);
                        }
                        env.call("list", &numbers[..])?
                    }
                    None => ().into_lisp(env)?,
                };
                result_events.push(env.call(
                    "list",
                    &[
                        env.intern("kitty-image")?,
                        action_str.into_lisp(env)?,
                        format_str.into_lisp(env)?,
                        source_type.into_lisp(env)?,
                        source_data.into_lisp(env)?,
                        (img.width.unwrap_or(0) as i64).into_lisp(env)?,
                        (img.height.unwrap_or(0) as i64).into_lisp(env)?,
                        (img.image_id.unwrap_or(0) as i64).into_lisp(env)?,
                        (columns as i64).into_lisp(env)?,
                        (rows as i64).into_lisp(env)?,
                        (img.placement_id.unwrap_or(0) as i64).into_lisp(env)?,
                        source_area,
                        img.given_id.into_lisp(env)?,
                        i64::from(img.z_index()).into_lisp(env)?,
                    ][..],
                )?);
            }
            TermEvent::IconNameChanged(name) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("icon-name-changed")?,
                        name.clone().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::WindowTitleChanged(title) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("window-title-changed")?,
                        title.clone().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::ColorChanged { target, color } => {
                let target_sym = match target {
                    crate::event::ColorTarget::Foreground => "foreground",
                    crate::event::ColorTarget::Background => "background",
                    crate::event::ColorTarget::Cursor => "cursor",
                    crate::event::ColorTarget::SelectionForeground => "selection-fg",
                    crate::event::ColorTarget::SelectionBackground => "selection-bg",
                    crate::event::ColorTarget::Bold => "bold",
                    crate::event::ColorTarget::Underline => "underline",
                    crate::event::ColorTarget::Blink => "blink",
                    crate::event::ColorTarget::ReverseVideo => "reverse-video",
                    crate::event::ColorTarget::Italic => "italic",
                    crate::event::ColorTarget::MouseForeground => "mouse-fg",
                    crate::event::ColorTarget::MouseBackground => "mouse-bg",
                    crate::event::ColorTarget::Palette(n) => {
                        result_events.push(
                            env.call(
                                "list",
                                [
                                    env.intern("color-changed")?,
                                    env.intern("palette")?,
                                    (*n as i64).into_lisp(env)?,
                                    color
                                        .as_ref()
                                        .map(|c| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b))
                                        .unwrap_or_default()
                                        .into_lisp(env)?,
                                ],
                            )?,
                        );
                        continue;
                    }
                };
                result_events.push(
                    env.call(
                        "list",
                        [
                            env.intern("color-changed")?,
                            env.intern(target_sym)?,
                            env.intern("nil")?,
                            color
                                .as_ref()
                                .map(|c| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b))
                                .unwrap_or_default()
                                .into_lisp(env)?,
                        ],
                    )?,
                );
            }
            TermEvent::ColorQuery(target) => {
                let (name, index) = color_target_name(target);
                result_events.push(env.call(
                    "list",
                    [env.intern("color-query")?, env.intern(name)?, index.into_lisp(env)?],
                )?);
            }
            TermEvent::KittyColorQuery(fields) => {
                let mut event = vec![env.intern("kitty-color-query")?];
                for (text, target) in fields {
                    let (name, index) = target.as_ref().map_or(("nil", None), color_target_name);
                    event.push(env.call(
                        "list",
                        [text.as_str().into_lisp(env)?, env.intern(name)?, index.into_lisp(env)?],
                    )?);
                }
                result_events.push(env.call("list", &event[..])?);
            }
            TermEvent::ColorSchemeQuery => {
                result_events.push(env.call("list", [env.intern("color-scheme-query")?])?);
            }
            TermEvent::KittyKeyboardQuery(bits) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("kitty-keyboard-query")?,
                        (*bits as i64).into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::SixelImage(img) => {
                let ppm_b64: Value<'_> = match sixel_payload(img) {
                    Some(encoded) => encoded.as_str().into_lisp(env)?,
                    None => env.intern("nil")?,
                };
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("sixel-image")?,
                        (img.width as i64).into_lisp(env)?,
                        (img.height as i64).into_lisp(env)?,
                        (img.data.len() as i64).into_lisp(env)?,
                        ppm_b64,
                    ],
                )?);
            }
            TermEvent::CursorShapeChanged(shape) => {
                let shape_sym = match shape {
                    crate::event::CursorShape::Default => "default",
                    crate::event::CursorShape::Block => "block",
                    crate::event::CursorShape::Underline => "underline",
                    crate::event::CursorShape::Bar => "bar",
                };
                result_events.push(env.call(
                    "list",
                    [env.intern("cursor-shape-changed")?, env.intern(shape_sym)?],
                )?);
            }
            TermEvent::ShellIntegration(mark) => {
                let (mark_sym, exit_code) = mark.describe();
                if let Some(code) = exit_code {
                    result_events.push(env.call(
                        "list",
                        [
                            env.intern("shell-integration")?,
                            env.intern(mark_sym)?,
                            (code as i64).into_lisp(env)?,
                        ],
                    )?);
                } else {
                    result_events.push(env.call(
                        "list",
                        [env.intern("shell-integration")?, env.intern(mark_sym)?],
                    )?);
                }
            }
            TermEvent::ContextStart(ctx) => {
                let meta = &ctx.metadata;
                let ctx_type = meta
                    .context_type
                    .as_ref()
                    .map(|t| format!("{:?}", t).to_lowercase())
                    .unwrap_or_default();
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("context-start")?,
                        ctx.id.clone().into_lisp(env)?,
                        ctx_type.into_lisp(env)?,
                        meta.user.clone().unwrap_or_default().into_lisp(env)?,
                        meta.hostname.clone().unwrap_or_default().into_lisp(env)?,
                        meta.cwd.clone().unwrap_or_default().into_lisp(env)?,
                        meta.cmdline.clone().unwrap_or_default().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::ContextEnd(ctx) => {
                let meta = &ctx.metadata;
                let exit_status = meta
                    .exit_status
                    .as_ref()
                    .map(|s| format!("{:?}", s).to_lowercase())
                    .unwrap_or_default();
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("context-end")?,
                        ctx.id.clone().into_lisp(env)?,
                        exit_status.into_lisp(env)?,
                        meta.exit_code.unwrap_or(0).into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::EmacsShellCommand { command, args } => {
                let args_vec: Vec<Value<'a>> = args
                    .iter()
                    .map(|a| a.clone().into_lisp(env))
                    .collect::<Result<Vec<_>>>()?;
                let args_list = env.call("list", &args_vec)?;
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("emacs-shell-command")?,
                        command.clone().into_lisp(env)?,
                        args_list,
                    ],
                )?);
            }
            TermEvent::ColorStackPush(colors) => {
                use crate::osc_interceptor::ColorTarget;
                let mut entries = Vec::with_capacity(colors.len());
                for (target, color) in colors {
                    let (target_sym, index_val) = match target {
                        ColorTarget::Palette(idx) => {
                            (env.intern("palette")?, (*idx as i64).into_lisp(env)?)
                        }
                        ColorTarget::Foreground => (env.intern("foreground")?, env.intern("nil")?),
                        ColorTarget::Background => (env.intern("background")?, env.intern("nil")?),
                        ColorTarget::Cursor => (env.intern("cursor")?, env.intern("nil")?),
                        ColorTarget::SelectionForeground => {
                            (env.intern("selection-fg")?, env.intern("nil")?)
                        }
                        ColorTarget::SelectionBackground => {
                            (env.intern("selection-bg")?, env.intern("nil")?)
                        }
                        ColorTarget::MouseForeground => {
                            (env.intern("mouse-fg")?, env.intern("nil")?)
                        }
                        ColorTarget::MouseBackground => {
                            (env.intern("mouse-bg")?, env.intern("nil")?)
                        }
                        ColorTarget::Bold => (env.intern("bold")?, env.intern("nil")?),
                        ColorTarget::Underline => (env.intern("underline")?, env.intern("nil")?),
                        ColorTarget::Blink => (env.intern("blink")?, env.intern("nil")?),
                        ColorTarget::ReverseVideo => {
                            (env.intern("reverse-video")?, env.intern("nil")?)
                        }
                        ColorTarget::Italic => (env.intern("italic")?, env.intern("nil")?),
                    };
                    let color_val = match color {
                        Some(c) => format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b).into_lisp(env)?,
                        None => env.intern("nil")?,
                    };
                    entries.push(env.call("list", [target_sym, index_val, color_val])?);
                }
                let colors_list = if entries.is_empty() {
                    env.intern("nil")?
                } else {
                    env.call("list", &entries)?
                };
                result_events.push(env.call(
                    "list",
                    [env.intern("color-stack-push")?, colors_list],
                )?);
            }
            TermEvent::ColorStackPop(count) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("color-stack-pop")?,
                        (count.unwrap_or(1).clamp(1, 16) as i64).into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::TermProp { name, value } => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("termprop")?,
                        name.clone().into_lisp(env)?,
                        value.clone().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::LocaleChanged(locale) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("locale-changed")?,
                        locale.clone().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::WindowsTerminalAction { action, args } => {
                let args_vec: Vec<Value<'a>> = args
                    .iter()
                    .map(|a| a.clone().into_lisp(env))
                    .collect::<Result<Vec<_>>>()?;
                let args_list = env.call("list", &args_vec)?;
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("windows-terminal-action")?,
                        action.clone().into_lisp(env)?,
                        args_list,
                    ],
                )?);
            }
            TermEvent::FontSizeChanged(size) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("font-size-changed")?,
                        (*size as i64).into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::EmojiStyleChanged(style) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("emoji-style-changed")?,
                        style.clone().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::WindowSizeQuery(kind) => {
                result_events.push(env.call(
                    "list",
                    [env.intern("window-size-query")?, (*kind as i64).into_lisp(env)?],
                )?);
            }
            TermEvent::MoveScreenToScrollback => {
                result_events.push(env.call("list", [env.intern("move-screen-to-scrollback")?])?);
            }
            TermEvent::Unscroll(lines) => {
                result_events.push(env.call(
                    "list",
                    [env.intern("unscroll")?, (*lines as i64).into_lisp(env)?],
                )?);
            }
            TermEvent::Progress(state) => {
                let (kind, percent) = state.describe();
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("progress")?,
                        env.intern(kind)?,
                        i64::from(percent).into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::WorkingDirectoryChanged(path) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("directory-changed")?,
                        path.as_str().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::PointerShapeChanged(shape) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("pointer-shape-changed")?,
                        shape.as_str().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::PointerShapePush(shape) => {
                result_events.push(env.call(
                    "list",
                    [
                        env.intern("pointer-shape-push")?,
                        shape.as_str().into_lisp(env)?,
                    ],
                )?);
            }
            TermEvent::PointerShapePop => {
                result_events.push(env.call("list", [env.intern("pointer-shape-pop")?])?);
            }
            _ => {}
        }
    }

    if result_events.is_empty() {
        env.intern("t")
    } else {
        env.call("list", &result_events)
    }
}

#[defun]
fn reset_render_cache<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;
    match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            handle.read().renderer.lock().reset_for_method_switch();
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            handle.read().renderer.lock().reset_for_method_switch();
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            handle.read().renderer.lock().reset_for_method_switch();
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            handle.read().renderer.lock().reset_for_method_switch();
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            handle.read().renderer.lock().reset_for_method_switch();
        }
    }
    env.intern("nil")
}

#[defun]
fn set_size<'a>(env: &'a Env, term_handle: Value<'a>, rows: i64, cols: i64) -> Result<Value<'a>> {
    // Clamp dimensions to prevent negative/zero u16 wraparound (e.g. -1 -> 65535 OOM)
    // and ensure >= 2 cols for wide-char safety across all backends.
    let clamped_rows = rows.clamp(1, 500);
    let clamped_cols = cols.clamp(2, 1000);
    let rows_u16 = clamped_rows as u16;
    let cols_u16 = clamped_cols as u16;

    let handle_enum = verify_term_handle(term_handle)?;

    match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let mut term = handle.write();
            term.resize(rows_u16, cols_u16)?;
            term.renderer.lock().handle_resize(clamped_rows);
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let mut term = handle.write();
            term.resize(rows_u16, cols_u16)?;
            term.renderer.lock().handle_resize(clamped_rows);
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let mut term = handle.write();
            term.resize(rows_u16, cols_u16)?;
            term.renderer.lock().handle_resize(clamped_rows);
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let mut term = handle.write();
            term.resize(rows_u16, cols_u16)?;
            term.renderer.lock().handle_resize(clamped_rows);
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let mut term = handle.write();
            term.resize(rows_u16, cols_u16)?;
            term.renderer.lock().handle_resize(clamped_rows);
        }
    }

    env.call("vtermrs--invalidate", [])?;
    env.intern("nil")
}

#[defun]
fn set_pty_name(_env: &Env, _term_handle: Value<'_>, _name: String) -> Result<()> {
    Ok(())
}

#[defun]
fn get_pwd_raw<'a>(env: &'a Env, _term_handle: Value<'a>, _linenum: i64) -> Result<Value<'a>> {
    env.intern("nil")
}

/// Move point to the cursor of the terminal, also when the last redraw left it
/// where the user reads.  Return t.
#[defun]
fn reset_point<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    match verify_term_handle(term_handle)? {
        TermHandleEnum::Libvterm(handle) => reset_point_impl(env, &handle.read())?,
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => reset_point_impl(env, &handle.read())?,
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => reset_point_impl(env, &handle.read())?,
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => reset_point_impl(env, &handle.read())?,
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => reset_point_impl(env, &handle.read())?,
    }
    env.intern("t")
}

fn reset_point_impl<B: BackendExt + Send + Sync + 'static>(env: &Env, term: &Term<B>) -> Result<()> {
    let backend = term.backend.read();
    term.renderer.lock().reset_point(env, &*backend)
}

#[defun]
fn get_icrnl(_env: &Env, _term_handle: Value<'_>) -> Result<bool> {
    Ok(true)
}

#[defun]
fn debug_row_cells<'a>(env: &'a Env, term_handle: Value<'a>, row: i64) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;
    let Some(row_u16) = u16::try_from(row).ok().filter(|&r| r < u16::MAX) else {
        return env.intern("nil");
    };
    let end_u16 = row_u16 + 1;

    let cells = match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            let backend = term.backend.read();
            backend.get_screen_rows_batch(row_u16, end_u16)
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            let backend = term.backend.read();
            backend.get_screen_rows_batch(row_u16, end_u16)
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            let backend = term.backend.read();
            backend.get_screen_rows_batch(row_u16, end_u16)
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            let backend = term.backend.read();
            backend.get_screen_rows_batch(row_u16, end_u16)
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            let backend = term.backend.read();
            backend.get_screen_rows_batch(row_u16, end_u16)
        }
    };

    if cells.is_empty() {
        return env.intern("nil");
    }

    let row_cells = &cells[0];
    let mut result = String::new();
    for (i, cell) in row_cells.iter().enumerate().take(15) {
        result.push_str(&format!(
            "[{}:c={},w={},n={}]",
            i,
            if cell.char_count > 0 && cell.chars[0] != '\0' {
                cell.chars[0]
            } else {
                '.'
            },
            cell.width,
            cell.char_count
        ));
    }
    result.into_lisp(env)
}

#[defun]
fn get_prerendered_frame<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;

    let frame = match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            let backend = term.backend.read();
            let renderer = term.renderer.lock();
            renderer.prerender_frame(&*backend)
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            let backend = term.backend.read();
            let renderer = term.renderer.lock();
            renderer.prerender_frame(&*backend)
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            let backend = term.backend.read();
            let renderer = term.renderer.lock();
            renderer.prerender_frame(&*backend)
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            let backend = term.backend.read();
            let renderer = term.renderer.lock();
            renderer.prerender_frame(&*backend)
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            let backend = term.backend.read();
            let renderer = term.renderer.lock();
            renderer.prerender_frame(&*backend)
        }
    };

    let text = frame.text.into_lisp(env)?;

    let spans_vec: Vec<Value> = frame
        .spans
        .iter()
        .map(|(start, end, face_str)| -> Result<Value> {
            env.call(
                "vector",
                [
                    (*start as i64).into_lisp(env)?,
                    (*end as i64).into_lisp(env)?,
                    face_str.as_str().into_lisp(env)?,
                ],
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let spans = env.call("vector", &spans_vec)?;

    let cursor = env.call(
        "cons",
        [
            (frame.cursor.0 as i64).into_lisp(env)?,
            (frame.cursor.1 as i64).into_lisp(env)?,
        ],
    )?;

    env.call("list", [text, spans, cursor])
}

fn do_redraw_diff_impl<'a, B: BackendExt + Send + Sync + 'static>(
    env: &'a Env,
    term: &Term<B>,
) -> Result<Value<'a>> {
    if term.is_sync_output_active() {
        return env.intern("sync-pending");
    }

    let clear_dropped = term.event_channel.take_scrollback_clear_dropped();
    let events = term.drain_render_events();
    let resync_needed = term.event_channel.take_resync_needed();
    let mut scrollback_count = 0i64;
    let mut scrollback_popped = 0i64;
    let mut scrollback_cleared = clear_dropped;
    let mut alt_screen_change: Option<bool> = None;

    if clear_dropped {
        term.scrollback.write().clear();
    }

    for event in events {
        match event {
            crate::event::TermEvent::ScrollbackPush(line) => {
                term.push_scrollback(line);
                scrollback_count += 1;
            }
            crate::event::TermEvent::ScrollbackPushBatch(lines) => {
                let batch_len = lines.len();
                for line in lines {
                    term.push_scrollback(line);
                }
                scrollback_count += batch_len as i64;
            }
            crate::event::TermEvent::ScrollbackPop(count) => {
                let mut scrollback = term.scrollback.write();
                for _ in 0..count {
                    if scrollback.pop_newest().is_none() {
                        break;
                    }
                    if scrollback_count > 0 {
                        scrollback_count -= 1;
                    } else {
                        scrollback_popped += 1;
                    }
                }
            }
            crate::event::TermEvent::ScrollbackClear => {
                term.scrollback.write().clear();
                scrollback_count = 0;
                scrollback_popped = 0;
                scrollback_cleared = true;
            }
            crate::event::TermEvent::AltScreenChanged(active) => alt_screen_change = Some(active),
            _ => {}
        }
    }

    let mut backend = term.backend.write();
    let height = backend.get_rows() as i64;
    let buffer_empty = height > 0 && {
        let pmin: i64 = env.call("point-min", [])?.into_rust()?;
        let pmax: i64 = env.call("point-max", [])?.into_rust()?;
        pmin == pmax
    };
    let needs_render = backend.is_invalidated()
        || resync_needed
        || alt_screen_change.is_some()
        || scrollback_count > 0
        || scrollback_cleared
        || scrollback_popped > 0
        || buffer_empty
        || term.renderer.lock().needs_full_rebuild();

    if needs_render {
        let damage = if buffer_empty || resync_needed {
            crate::backend::DamageRegion {
                start_row: 0,
                end_row: height as u16,
                is_full_redraw: true,
            }
        } else {
            backend.get_damage()
        };
        let mut renderer = term.renderer.lock();

        if scrollback_cleared {
            renderer.clear_scrollback();
            renderer.clear_row_cache();
        }
        if scrollback_popped > 0 {
            for _ in 0..scrollback_popped {
                renderer.mark_scrollback_popped();
            }
        }

        if let Some(active) = alt_screen_change {
            if renderer.set_alt_screen(active, height) {
                renderer.clear_row_cache();
            }
        }

        // Apply resync AFTER queued alt_screen_change so live backend state is never
        // overwritten by a stale pre-overflow event (H6), and re-emit protocol
        // state snapshots (mouse, focus, bracketed paste) on queue saturation.
        if resync_needed {
            renderer.set_alt_screen(backend.is_alt_screen(), height);
            renderer.clear_row_cache();
            let snap = term.interceptor.lock().snapshot_full_protocol_events();
            let sender = term.event_channel.sender();
            for ev in snap {
                sender.send(ev);
            }
        }

        if scrollback_count > 0 && !renderer.is_alt_screen() {
            renderer.add_scrollback_pending(scrollback_count);
        }

        let scrollback = term.scrollback.read();
        renderer.render_diff_and_flush_with_scrollback(env, &*backend, &scrollback, &damage)?;

        backend.clear_damage();
        backend.clear_invalidated();
    } else {
        let mut renderer = term.renderer.lock();
        if renderer.needs_cursor_sync(env, &*backend) {
            renderer.sync_cursor_only(env, &*backend)?;
        }
    }

    env.intern("nil")
}

#[defun]
fn redraw_diff<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;

    match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            do_redraw_diff_impl(env, &term)
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            do_redraw_diff_impl(env, &term)
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            do_redraw_diff_impl(env, &term)
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            do_redraw_diff_impl(env, &term)
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            do_redraw_diff_impl(env, &term)
        }
    }
}

fn do_redraw_char_diff_impl<'a, B: BackendExt + Send + Sync + 'static>(
    env: &'a Env,
    term: &Term<B>,
) -> Result<Value<'a>> {
    if term.is_sync_output_active() {
        return env.intern("sync-pending");
    }

    let clear_dropped = term.event_channel.take_scrollback_clear_dropped();
    let events = term.drain_render_events();
    let resync_needed = term.event_channel.take_resync_needed();
    let mut scrollback_count = 0i64;
    let mut scrollback_popped = 0i64;
    let mut scrollback_cleared = clear_dropped;
    let mut alt_screen_change: Option<bool> = None;

    if clear_dropped {
        term.scrollback.write().clear();
    }

    for event in events {
        match event {
            crate::event::TermEvent::ScrollbackPush(line) => {
                term.push_scrollback(line);
                scrollback_count += 1;
            }
            crate::event::TermEvent::ScrollbackPushBatch(lines) => {
                let batch_len = lines.len();
                for line in lines {
                    term.push_scrollback(line);
                }
                scrollback_count += batch_len as i64;
            }
            crate::event::TermEvent::ScrollbackPop(count) => {
                let mut scrollback = term.scrollback.write();
                for _ in 0..count {
                    if scrollback.pop_newest().is_none() {
                        break;
                    }
                    if scrollback_count > 0 {
                        scrollback_count -= 1;
                    } else {
                        scrollback_popped += 1;
                    }
                }
            }
            crate::event::TermEvent::ScrollbackClear => {
                term.scrollback.write().clear();
                scrollback_count = 0;
                scrollback_popped = 0;
                scrollback_cleared = true;
            }
            crate::event::TermEvent::AltScreenChanged(active) => alt_screen_change = Some(active),
            _ => {}
        }
    }

    let mut backend = term.backend.write();
    let height = backend.get_rows() as i64;
    let buffer_empty = height > 0 && {
        let pmin: i64 = env.call("point-min", [])?.into_rust()?;
        let pmax: i64 = env.call("point-max", [])?.into_rust()?;
        pmin == pmax
    };
    let needs_render = backend.is_invalidated()
        || resync_needed
        || alt_screen_change.is_some()
        || scrollback_count > 0
        || scrollback_cleared
        || scrollback_popped > 0
        || buffer_empty
        || term.renderer.lock().needs_full_rebuild();

    if needs_render {
        let damage = if buffer_empty || resync_needed {
            crate::backend::DamageRegion {
                start_row: 0,
                end_row: height as u16,
                is_full_redraw: true,
            }
        } else {
            backend.get_damage()
        };
        let mut renderer = term.renderer.lock();

        if scrollback_cleared {
            renderer.clear_scrollback();
            renderer.clear_row_cache();
        }
        if scrollback_popped > 0 {
            for _ in 0..scrollback_popped {
                renderer.mark_scrollback_popped();
            }
        }

        if let Some(active) = alt_screen_change {
            if renderer.set_alt_screen(active, height) {
                renderer.clear_row_cache();
            }
        }

        // Apply resync AFTER queued alt_screen_change so live backend state is never
        // overwritten by a stale pre-overflow event (H6), and re-emit protocol
        // state snapshots (mouse, focus, bracketed paste) on queue saturation.
        if resync_needed {
            renderer.set_alt_screen(backend.is_alt_screen(), height);
            renderer.clear_row_cache();
            let snap = term.interceptor.lock().snapshot_full_protocol_events();
            let sender = term.event_channel.sender();
            for ev in snap {
                sender.send(ev);
            }
        }

        if scrollback_count > 0 && !renderer.is_alt_screen() {
            renderer.add_scrollback_pending(scrollback_count);
        }

        let scrollback = term.scrollback.read();
        renderer.render_char_diff_and_flush_with_scrollback(
            env,
            &*backend,
            &scrollback,
            &damage,
        )?;

        backend.clear_damage();
        backend.clear_invalidated();
    } else {
        let mut renderer = term.renderer.lock();
        if renderer.needs_cursor_sync(env, &*backend) {
            renderer.sync_cursor_only(env, &*backend)?;
        }
    }

    env.intern("nil")
}

#[defun]
fn redraw_char_diff<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;

    match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            do_redraw_char_diff_impl(env, &term)
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            do_redraw_char_diff_impl(env, &term)
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            do_redraw_char_diff_impl(env, &term)
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            do_redraw_char_diff_impl(env, &term)
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            do_redraw_char_diff_impl(env, &term)
        }
    }
}

#[repr(C)]
#[allow(dead_code)]
struct EmacsEnv28 {
    size: isize,
    private_members: *mut c_void,

    make_global_ref: *mut c_void,
    free_global_ref: *mut c_void,
    non_local_exit_check: *mut c_void,
    non_local_exit_clear: *mut c_void,
    non_local_exit_get: *mut c_void,
    non_local_exit_signal: *mut c_void,
    non_local_exit_throw: *mut c_void,
    make_function: *mut c_void,
    funcall: *mut c_void,
    intern: *mut c_void,
    type_of: *mut c_void,
    is_not_nil: *mut c_void,
    eq: *mut c_void,
    extract_integer: *mut c_void,
    make_integer: *mut c_void,
    extract_float: *mut c_void,
    make_float: *mut c_void,
    copy_string_contents: *mut c_void,
    make_string: *mut c_void,
    make_user_ptr: *mut c_void,
    get_user_ptr: *mut c_void,
    set_user_ptr: *mut c_void,
    get_user_finalizer: *mut c_void,
    set_user_finalizer: *mut c_void,
    vec_get: *mut c_void,
    vec_set: *mut c_void,
    vec_size: *mut c_void,

    should_quit: *mut c_void,

    process_input: *mut c_void,
    extract_time: *mut c_void,
    make_time: *mut c_void,
    extract_big_integer: *mut c_void,
    make_big_integer: *mut c_void,

    get_function_finalizer: *mut c_void,
    set_function_finalizer: *mut c_void,
    open_channel: Option<unsafe extern "C" fn(*mut c_void, emacs_value) -> i32>,
    make_interactive: *mut c_void,
    make_unibyte_string: *mut c_void,
}

#[defun]
fn set_channel<'a>(
    env: &'a Env,
    term_handle: Value<'a>,
    pipe_process: Value<'a>,
) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;

    let fd = open_channel_raw(env, pipe_process)?;

    match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            term.event_channel.set_channel_fd(fd);
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            term.event_channel.set_channel_fd(fd);
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            term.event_channel.set_channel_fd(fd);
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            term.event_channel.set_channel_fd(fd);
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            term.event_channel.set_channel_fd(fd);
        }
    }

    env.intern("nil")
}

fn open_channel_raw(env: &Env, process: Value<'_>) -> Result<RawFd> {
    unsafe {
        let raw_env = env.raw();

        let size_ptr = raw_env as *const isize;
        let actual_size = *size_ptr;
        let ptr_size = std::mem::size_of::<*mut c_void>();

        let open_channel_index = 37;
        let open_channel_offset = ptr_size * open_channel_index;

        if (actual_size as usize) <= open_channel_offset {
            return Err(emacs::Error::msg(format!(
                "open_channel requires Emacs 28+ (env size: {}, offset: {})",
                actual_size, open_channel_offset
            )));
        }

        type OpenChannelFn = unsafe extern "C" fn(*mut c_void, emacs_value) -> i32;
        let fn_ptr =
            (raw_env as *const u8).add(open_channel_offset) as *const Option<OpenChannelFn>;

        if let Some(open_channel_fn) = *fn_ptr {
            if std::mem::size_of::<Value<'_>>() != 2 * ptr_size {
                return Ok(-1);
            }
            // `emacs::Value` stores `(raw: emacs_value, env: &Env)` in unspecified repr(Rust)
            // order. Identify the `&Env` word dynamically and fail safely if layout changes.
            let words = std::slice::from_raw_parts(
                &process as *const Value<'_> as *const usize,
                2,
            );
            let env_ref_addr = env as *const Env as usize;
            let process_raw = if words[0] == env_ref_addr || words[0] == raw_env as usize {
                words[1] as emacs_value
            } else if words[1] == env_ref_addr || words[1] == raw_env as usize {
                words[0] as emacs_value
            } else {
                return Ok(-1);
            };

            let non_local_exit_clear_index = 5;
            let non_local_exit_clear_offset = ptr_size * non_local_exit_clear_index;
            type NonLocalExitClearFn = unsafe extern "C" fn(*mut c_void);
            let clear_fn_ptr = (raw_env as *const u8).add(non_local_exit_clear_offset)
                as *const Option<NonLocalExitClearFn>;
            if let Some(clear_fn) = *clear_fn_ptr {
                clear_fn(raw_env as *mut c_void);
            }

            let fd = open_channel_fn(raw_env as *mut c_void, process_raw);

            let non_local_exit_check_index = 4;
            let non_local_exit_check_offset = ptr_size * non_local_exit_check_index;
            type NonLocalExitCheckFn = unsafe extern "C" fn(*mut c_void) -> i32;
            let check_fn_ptr = (raw_env as *const u8).add(non_local_exit_check_offset)
                as *const Option<NonLocalExitCheckFn>;
            if let Some(check_fn) = *check_fn_ptr {
                let exit_status = check_fn(raw_env as *mut c_void);
                if exit_status != 0 {
                    if fd >= 0 {
                        libc::close(fd);
                    }
                    if let Some(clear_fn) = *clear_fn_ptr {
                        clear_fn(raw_env as *mut c_void);
                    }
                    return Err(emacs::Error::msg(format!(
                        "open_channel signaled error (exit_status={}, fd={})",
                        exit_status, fd
                    )));
                }
            }

            if fd < 0 {
                return Err(emacs::Error::msg(format!(
                    "open_channel returned fd={}",
                    fd
                )));
            }
            Ok(fd)
        } else {
            Err(emacs::Error::msg(format!(
                "open_channel at index {} is null (env_size={}, offset={})",
                open_channel_index, actual_size, open_channel_offset
            )))
        }
    }
}

#[defun]
fn encode_mouse_event<'a>(
    env: &'a Env,
    term_handle: Value<'a>,
    button: i64,
    event_type: i64,
    row: i64,
    col: i64,
    shift: Value<'a>,
    meta: Value<'a>,
    ctrl: Value<'a>,
) -> Result<Value<'a>> {
    use crate::osc_interceptor::{MouseButton, MouseEvent, MouseEventType};

    let handle_enum = verify_term_handle(term_handle)?;

    let button = match button {
        1 => MouseButton::Left,
        2 => MouseButton::Middle,
        3 => MouseButton::Right,
        4 => MouseButton::WheelUp,
        5 => MouseButton::WheelDown,
        6 => MouseButton::WheelLeft,
        7 => MouseButton::WheelRight,
        8 => MouseButton::Button4,
        9 => MouseButton::Button5,
        _ => MouseButton::Left,
    };

    let event_type = match event_type {
        0 => MouseEventType::Press,
        1 => MouseEventType::Release,
        2 => MouseEventType::Drag,
        3 => MouseEventType::Move,
        _ => MouseEventType::Press,
    };

    let event = MouseEvent {
        button,
        event_type,
        row: row.clamp(0, u16::MAX as i64) as u16,
        col: col.clamp(0, u16::MAX as i64) as u16,
        shift: shift.is_not_nil(),
        meta: meta.is_not_nil(),
        ctrl: ctrl.is_not_nil(),
    };

    let encoded = match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            term.encode_mouse_event(&event)
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            term.encode_mouse_event(&event)
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            term.encode_mouse_event(&event)
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            term.encode_mouse_event(&event)
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            term.encode_mouse_event(&event)
        }
    };

    if encoded.is_empty() {
        return env.intern("nil");
    }

    // Preserve raw X10 mouse bytes >= 0x80 (col/row >= 96) as a unibyte Emacs
    // string instead of corrupting them with UTF-8 replacement characters.
    if encoded.iter().any(|&b| b >= 0x80) {
        let args: Result<Vec<Value<'a>>> = encoded.iter().map(|&b| (b as i64).into_lisp(env)).collect();
        return env.call("unibyte-string", &args?);
    }

    String::from_utf8_lossy(&encoded)
        .into_owned()
        .into_lisp(env)
}

#[defun]
fn encode_mouse_event_px<'a>(
    env: &'a Env,
    term_handle: Value<'a>,
    button: i64,
    event_type: i64,
    row: i64,
    col: i64,
    shift: Value<'a>,
    meta: Value<'a>,
    ctrl: Value<'a>,
    pixel_x: i64,
    pixel_y: i64,
) -> Result<Value<'a>> {
    use crate::osc_interceptor::{MouseButton, MouseEvent, MouseEventType};

    let handle_enum = verify_term_handle(term_handle)?;

    let button = match button {
        1 => MouseButton::Left,
        2 => MouseButton::Middle,
        3 => MouseButton::Right,
        4 => MouseButton::WheelUp,
        5 => MouseButton::WheelDown,
        6 => MouseButton::WheelLeft,
        7 => MouseButton::WheelRight,
        8 => MouseButton::Button4,
        9 => MouseButton::Button5,
        _ => MouseButton::Left,
    };

    let event_type = match event_type {
        0 => MouseEventType::Press,
        1 => MouseEventType::Release,
        2 => MouseEventType::Drag,
        3 => MouseEventType::Move,
        _ => MouseEventType::Press,
    };

    let event = MouseEvent {
        button,
        event_type,
        row: row.clamp(0, u16::MAX as i64) as u16,
        col: col.clamp(0, u16::MAX as i64) as u16,
        shift: shift.is_not_nil(),
        meta: meta.is_not_nil(),
        ctrl: ctrl.is_not_nil(),
    };

    let px = if pixel_x >= 0 && pixel_y >= 0 {
        Some((
            (pixel_x + 1).clamp(1, u32::MAX as i64) as u32,
            (pixel_y + 1).clamp(1, u32::MAX as i64) as u32,
        ))
    } else {
        None
    };

    let encoded = match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            term.encode_mouse_event_px(&event, px)
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            term.encode_mouse_event_px(&event, px)
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            term.encode_mouse_event_px(&event, px)
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            term.encode_mouse_event_px(&event, px)
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            term.encode_mouse_event_px(&event, px)
        }
    };

    if encoded.is_empty() {
        return env.intern("nil");
    }

    if encoded.iter().any(|&b| b >= 0x80) {
        let args: Result<Vec<Value<'a>>> = encoded.iter().map(|&b| (b as i64).into_lisp(env)).collect();
        return env.call("unibyte-string", &args?);
    }

    String::from_utf8_lossy(&encoded)
        .into_owned()
        .into_lisp(env)
}

/// Whether the program wants to know when the theme becomes dark or light.
#[defun]
fn color_scheme_reports<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    let wanted = match verify_term_handle(term_handle)? {
        TermHandleEnum::Libvterm(handle) => handle.read().color_scheme_reports(),
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => handle.read().color_scheme_reports(),
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => handle.read().color_scheme_reports(),
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => handle.read().color_scheme_reports(),
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => handle.read().color_scheme_reports(),
    };
    wanted.into_lisp(env)
}

#[defun]
fn get_kitty_keyboard_flags<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;
    let flags = match handle_enum {
        TermHandleEnum::Libvterm(handle) => handle.read().kitty_keyboard_flags().to_bits(),
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => handle.read().kitty_keyboard_flags().to_bits(),
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => handle.read().kitty_keyboard_flags().to_bits(),
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => handle.read().kitty_keyboard_flags().to_bits(),
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => handle.read().kitty_keyboard_flags().to_bits(),
    };
    (flags as i64).into_lisp(env)
}

#[defun]
fn get_mouse_mode<'a>(env: &'a Env, term_handle: Value<'a>) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;

    let mode = match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            term.mouse_mode()
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            term.mouse_mode()
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            term.mouse_mode()
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            term.mouse_mode()
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            term.mouse_mode()
        }
    };

    let mut flags = Vec::new();
    if mode.basic {
        flags.push(env.intern("basic")?);
    }
    if mode.button_event {
        flags.push(env.intern("button-event")?);
    }
    if mode.any_event {
        flags.push(env.intern("any-event")?);
    }
    if mode.sgr {
        flags.push(env.intern("sgr")?);
    }
    if mode.urxvt {
        flags.push(env.intern("urxvt")?);
    }
    if mode.utf8 {
        flags.push(env.intern("utf8")?);
    }
    if mode.pixel {
        flags.push(env.intern("pixel")?);
    }

    env.call("list", &flags)
}

#[defun]
fn set_mouse_mode<'a>(
    env: &'a Env,
    term_handle: Value<'a>,
    mode: i64,
    enabled: Value<'a>,
) -> Result<Value<'a>> {
    let handle_enum = verify_term_handle(term_handle)?;
    let enabled = enabled.is_not_nil();
    let Ok(mode_u16) = u16::try_from(mode) else {
        return env.intern("nil");
    };

    match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            term.set_mouse_mode(mode_u16, enabled);
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            term.set_mouse_mode(mode_u16, enabled);
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            term.set_mouse_mode(mode_u16, enabled);
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            term.set_mouse_mode(mode_u16, enabled);
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            term.set_mouse_mode(mode_u16, enabled);
        }
    }

    env.intern("t")
}

#[defun]
fn encode_clipboard_response<'a>(
    env: &'a Env,
    term_handle: Value<'a>,
    selection: Value<'a>,
    data: String,
) -> Result<Value<'a>> {
    use crate::osc_interceptor::ClipboardSelection;

    let handle_enum = verify_term_handle(term_handle)?;

    let selection_sym = selection.into_rust::<String>()?;
    let sel = match selection_sym.as_str() {
        "clipboard" | "c" => ClipboardSelection::Clipboard,
        "primary" | "p" => ClipboardSelection::Primary,
        "both" | "pc" | "cp" | "s" => ClipboardSelection::Both,
        other => ClipboardSelection::from_str(other),
    };

    let response = match handle_enum {
        TermHandleEnum::Libvterm(handle) => {
            let term = handle.read();
            let interceptor = term.interceptor.lock();
            interceptor.encode_clipboard_response(&sel, &data)
        }
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(handle) => {
            let term = handle.read();
            let interceptor = term.interceptor.lock();
            interceptor.encode_clipboard_response(&sel, &data)
        }
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(handle) => {
            let term = handle.read();
            let interceptor = term.interceptor.lock();
            interceptor.encode_clipboard_response(&sel, &data)
        }
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(handle) => {
            let term = handle.read();
            let interceptor = term.interceptor.lock();
            interceptor.encode_clipboard_response(&sel, &data)
        }
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(handle) => {
            let term = handle.read();
            let interceptor = term.interceptor.lock();
            interceptor.encode_clipboard_response(&sel, &data)
        }
    };

    String::from_utf8_lossy(&response)
        .into_owned()
        .into_lisp(env)
}

/// Returns a list of available backends compiled into this module.
/// Each backend is returned as a symbol (e.g., 'libvterm, 'wezterm, 'ghostty, 'alacritty, 'libvtermrs).
/// Update the active ANSI 16-color palette used by the renderer (e.g. from Emacs theme).
#[defun]
fn set_ansi_palette<'e>(env: &'e Env, colors: Value<'e>) -> Result<Value<'e>> {
    let mut palette: Vec<String> = Vec::with_capacity(16);
    let mut cur = colors;
    while cur.is_not_nil() && palette.len() < 16 {
        let head = env.call("car", [cur])?;
        let s: String = head.into_rust()?;
        palette.push(s);
        cur = env.call("cdr", [cur])?;
    }
    if palette.len() == 16 {
        if let Ok(arr) = palette.try_into() {
            renderer::set_ansi_palette(arr);
            return env.intern("t");
        }
    }
    env.intern("nil")
}

/// This allows Elisp to query which backends are available at runtime.
#[defun]
fn available_backends<'a>(env: &'a Env) -> Result<Value<'a>> {
    let mut backends = Vec::new();

    // libvterm (C) is always available as fallback on Unix
    #[cfg(all(unix, feature = "backend-libvterm"))]
    backends.push(env.intern("libvterm")?);

    // libvtermrs (Rust) - available on all platforms
    #[cfg(feature = "backend-libvtermrs")]
    backends.push(env.intern("libvtermrs")?);

    // wezterm - available on all platforms (pure Rust)
    #[cfg(feature = "backend-wezterm")]
    backends.push(env.intern("wezterm")?);

    // ghostty - available on Unix only (requires Zig)
    #[cfg(all(unix, feature = "backend-ghostty"))]
    backends.push(env.intern("ghostty")?);

    // alacritty - available on all platforms (pure Rust)
    #[cfg(feature = "backend-alacritty")]
    backends.push(env.intern("alacritty")?);

    env.call("list", &backends)
}

/// Returns the current operating system as a symbol.
/// Possible values: 'linux, 'macos, 'windows, 'unix, 'unknown
#[defun]
fn current_os<'a>(env: &'a Env) -> Result<Value<'a>> {
    #[cfg(target_os = "linux")]
    return env.intern("linux");

    #[cfg(target_os = "macos")]
    return env.intern("macos");

    #[cfg(target_os = "windows")]
    return env.intern("windows");

    #[cfg(all(unix, not(target_os = "linux"), not(target_os = "macos")))]
    return env.intern("unix");

    #[cfg(not(any(unix, windows)))]
    return env.intern("unknown");
}

/// Returns the default backend for the current OS.
/// - Unix (Linux/macOS): libvtermrs (if available), otherwise wezterm
/// - Windows: wezterm (if available), otherwise alacritty
/// Note: libvtermrs uses C FFI and is not verified on Windows
#[defun]
fn default_backend<'a>(env: &'a Env) -> Result<Value<'a>> {
    #[cfg(unix)]
    {
        #[cfg(feature = "backend-libvtermrs")]
        return env.intern("libvtermrs");

        #[cfg(all(not(feature = "backend-libvtermrs"), feature = "backend-wezterm"))]
        return env.intern("wezterm");

        #[cfg(all(
            not(feature = "backend-libvtermrs"),
            not(feature = "backend-wezterm"),
            feature = "backend-ghostty"
        ))]
        return env.intern("ghostty");

        #[cfg(all(
            not(feature = "backend-libvtermrs"),
            not(feature = "backend-wezterm"),
            not(feature = "backend-ghostty"),
            feature = "backend-alacritty"
        ))]
        return env.intern("alacritty");

        #[cfg(all(
            not(feature = "backend-libvtermrs"),
            not(feature = "backend-wezterm"),
            not(feature = "backend-ghostty"),
            not(feature = "backend-alacritty"),
            feature = "backend-libvterm"
        ))]
        return env.intern("libvterm");

        #[cfg(all(
            not(feature = "backend-libvtermrs"),
            not(feature = "backend-wezterm"),
            not(feature = "backend-ghostty"),
            not(feature = "backend-alacritty"),
            not(feature = "backend-libvterm")
        ))]
        return Err(anyhow::anyhow!("No VT backend compiled into vtermrs-module"));
    }

    #[cfg(windows)]
    {
        // Windows: prefer pure Rust backends (wezterm, alacritty)
        // libvtermrs uses C FFI and is not verified on Windows
        #[cfg(feature = "backend-wezterm")]
        return env.intern("wezterm");

        #[cfg(all(not(feature = "backend-wezterm"), feature = "backend-alacritty"))]
        return env.intern("alacritty");

        #[cfg(all(not(feature = "backend-wezterm"), not(feature = "backend-alacritty")))]
        return Err(anyhow::anyhow!(
            "No Windows-compatible backend available. Enable backend-wezterm or backend-alacritty."
        ));
    }

    #[cfg(not(any(unix, windows)))]
    return Err(anyhow::anyhow!("Unsupported operating system"));
}

#[cfg(windows)]
static WINDOWS_FLOCK_HANDLES: std::sync::LazyLock<
    parking_lot::Mutex<(i64, std::collections::HashMap<i64, std::fs::File>)>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new((1, std::collections::HashMap::new())));

/// Acquire a non-blocking OS advisory exclusive lock (`flock(LOCK_EX | LOCK_NB)`
/// on Unix, `share_mode(0)` exclusive file open on Windows) on `path`, returning
/// a handle ID on success or `nil` if busy. OS automatically releases the lock
/// if the owning Emacs process exits (R13-H02, H1).
#[defun]
fn flock_acquire(path: String) -> Result<Option<i64>> {
    #[cfg(unix)]
    {
        use std::os::unix::io::IntoRawFd;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&path)?;
        let fd = file.into_raw_fd();
        let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            UNIX_FLOCK_FDS.lock().insert(fd as i64);
            Ok(Some(fd as i64))
        } else {
            unsafe {
                libc::close(fd);
            }
            Ok(None)
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        match std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&path)
        {
            Ok(file) => {
                let mut reg = WINDOWS_FLOCK_HANDLES.lock();
                let id = reg.0;
                reg.0 = reg.0.wrapping_add(1).max(1);
                reg.1.insert(id, file);
                Ok(Some(id))
            }
            Err(_) => Ok(None),
        }
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = path;
        Ok(None)
    }
}

/// Return non-nil if the terminal is currently on the alternate screen buffer.
#[defun]
fn is_alt_screen(term_handle: Value<'_>) -> Result<bool> {
    let handle_enum = verify_term_handle(term_handle)?;
    let active = match handle_enum {
        TermHandleEnum::Libvterm(h) => h.read().backend.read().is_alt_screen(),
        #[cfg(feature = "backend-ghostty")]
        TermHandleEnum::Ghostty(h) => h.read().backend.read().is_alt_screen(),
        #[cfg(feature = "backend-wezterm")]
        TermHandleEnum::Wezterm(h) => h.read().backend.read().is_alt_screen(),
        #[cfg(feature = "backend-libvtermrs")]
        TermHandleEnum::Libvtermrs(h) => h.read().backend.read().is_alt_screen(),
        #[cfg(feature = "backend-alacritty")]
        TermHandleEnum::Alacritty(h) => h.read().backend.read().is_alt_screen(),
    };
    Ok(active)
}

#[cfg(unix)]
static UNIX_FLOCK_FDS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashSet<i64>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashSet::new()));

/// Release an OS advisory lock acquired by `vtermrs--flock-acquire`.
#[defun]
fn flock_release(fd: i64) -> Result<bool> {
    #[cfg(unix)]
    {
        if fd >= 0 && UNIX_FLOCK_FDS.lock().remove(&fd) {
            unsafe {
                libc::close(fd as libc::c_int);
            }
            Ok(true)
        } else {
            Ok(false)
        }
    }
    #[cfg(windows)]
    {
        Ok(WINDOWS_FLOCK_HANDLES.lock().1.remove(&fd).is_some())
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = fd;
        Ok(false)
    }
}

/// The symbol of TARGET in Emacs, and its index if it is a color of the palette.
fn color_target_name(target: &crate::event::ColorTarget) -> (&'static str, Option<i64>) {
    use crate::event::ColorTarget;
    let name = match target {
        ColorTarget::Foreground => "foreground",
        ColorTarget::Background => "background",
        ColorTarget::Cursor => "cursor",
        ColorTarget::SelectionForeground => "selection-fg",
        ColorTarget::SelectionBackground => "selection-bg",
        ColorTarget::Bold => "bold",
        ColorTarget::Underline => "underline",
        ColorTarget::Blink => "blink",
        ColorTarget::ReverseVideo => "reverse-video",
        ColorTarget::Italic => "italic",
        ColorTarget::MouseForeground => "mouse-fg",
        ColorTarget::MouseBackground => "mouse-bg",
        ColorTarget::Palette(n) => return ("palette", Some(i64::from(*n))),
    };
    (name, None)
}

/// The name of the action of IMG for Emacs, which has to tell apart whether a
/// delete also frees the data.
fn kitty_action_name(img: &crate::osc_interceptor::KittyImage) -> String {
    use crate::osc_interceptor::KittyImageAction;
    match img.action {
        crate::osc_interceptor::KittyImageAction::Delete if !img.free_data => {
            "DeletePlacements".to_string()
        }
        KittyImageAction::TransmitAndDisplay if img.placeholder => "TransmitVirtual".to_string(),
        KittyImageAction::Display if img.placeholder => "Virtual".to_string(),
        action => format!("{action:?}"),
    }
}

/// The pixels of IMG as a base64 PPM file, unless its size is unreasonable.
fn sixel_payload(img: &crate::osc_interceptor::SixelImage) -> Option<String> {
    let (w, h) = (img.width as usize, img.height as usize);
    let is_reasonable = (1..=4096).contains(&w)
        && (1..=4096).contains(&h)
        && w * h <= 4_000_000
        && img.data.len() >= w * h * 4;
    if !is_reasonable {
        return None;
    }
    let mut ppm = format!("P6\n{w} {h}\n255\n").into_bytes();
    ppm.reserve(w * h * 3);
    for px in img.data[..w * h * 4].chunks_exact(4) {
        ppm.extend_from_slice(&px[..3]);
    }
    Some(base64_simd::STANDARD.encode_to_string(&ppm))
}

/// Convert Kitty `f=24` (RGB), `f=32` (RGBA), or `o=z` (zlib-compressed) payloads
/// into an Emacs-displayable format (PPM for raw RGB/RGBA, raw PNG for compressed PNG).
/// Returns `None` if no conversion is needed (e.g. uncompressed PNG or non-transmit action).
fn prepare_kitty_image_payload(
    img: &crate::osc_interceptor::KittyImage,
) -> Option<(String, String, String)> {
    use crate::image_storage::{ImageLimits, ImageSource};
    use crate::osc_interceptor::{KittyCompression, KittyImageAction, KittyImageFormat};
    use base64_simd::STANDARD as BASE64;
    use std::io::Read;

    if !matches!(
        img.action,
        KittyImageAction::Transmit | KittyImageAction::TransmitAndDisplay
    ) {
        return None;
    }
    if matches!(img.source, Some(ImageSource::Rejected { .. })) {
        return None;
    }

    let needs_decompress = img.compression == KittyCompression::Zlib;
    let needs_pixel_convert = matches!(
        img.format,
        KittyImageFormat::Rgb | KittyImageFormat::Rgba
    );
    if !needs_decompress && !needs_pixel_convert {
        return None;
    }

    let max_bytes = ImageLimits::default().max_image_size;
    let mut temp_file_to_cleanup = None;
    let raw_bytes: Vec<u8> = match &img.source {
        Some(src) => {
            if let ImageSource::TempFile(path) = src {
                temp_file_to_cleanup = Some(path.clone());
            }
            match src.read_data_with_limit(max_bytes) {
                Ok(data) => data,
                Err(e) => {
                    if let Some(p) = temp_file_to_cleanup {
                        let _ = std::fs::remove_file(p);
                    }
                    return Some((
                        format!("{:?}", img.format),
                        "rejected".to_string(),
                        format!("Failed to read Kitty image data: {}", e),
                    ));
                }
            }
        }
        None => img.data.clone(),
    };

    if let Some(p) = temp_file_to_cleanup {
        let _ = std::fs::remove_file(p);
    }

    let payload = if needs_decompress {
        let decoder = flate2::read::ZlibDecoder::new(raw_bytes.as_slice());
        let mut out = Vec::new();
        let mut limited = decoder.take((max_bytes + 1) as u64);
        if let Err(e) = limited.read_to_end(&mut out) {
            return Some((
                format!("{:?}", img.format),
                "rejected".to_string(),
                format!("Kitty zlib decompression failed: {}", e),
            ));
        }
        if out.len() > max_bytes {
            return Some((
                format!("{:?}", img.format),
                "rejected".to_string(),
                format!(
                    "Kitty zlib decompressed size exceeds limit ({} bytes)",
                    max_bytes
                ),
            ));
        }
        out
    } else {
        raw_bytes
    };

    match img.format {
        KittyImageFormat::Png => Some((
            "Png".to_string(),
            "inline".to_string(),
            BASE64.encode_to_string(&payload),
        )),
        KittyImageFormat::Rgb => {
            let w = img.width.unwrap_or(0) as usize;
            let h = img.height.unwrap_or(0) as usize;
            let expected = w.checked_mul(h).and_then(|n| n.checked_mul(3)).unwrap_or(0);
            if w == 0 || h == 0 || expected == 0 || payload.len() < expected {
                return Some((
                    "Rgb24".to_string(),
                    "rejected".to_string(),
                    format!(
                        "Invalid Kitty RGB24 dimensions ({}x{}, {} bytes)",
                        w,
                        h,
                        payload.len()
                    ),
                ));
            }
            let header = format!("P6\n{} {}\n255\n", w, h);
            let mut ppm = Vec::with_capacity(header.len() + expected);
            ppm.extend_from_slice(header.as_bytes());
            ppm.extend_from_slice(&payload[..expected]);
            Some((
                "Rgb".to_string(),
                "inline".to_string(),
                BASE64.encode_to_string(&ppm),
            ))
        }
        KittyImageFormat::Rgba => {
            let w = img.width.unwrap_or(0) as usize;
            let h = img.height.unwrap_or(0) as usize;
            let expected = w.checked_mul(h).and_then(|n| n.checked_mul(4)).unwrap_or(0);
            if w == 0 || h == 0 || expected == 0 || payload.len() < expected {
                return Some((
                    "Rgba32".to_string(),
                    "rejected".to_string(),
                    format!(
                        "Invalid Kitty RGBA32 dimensions ({}x{}, {} bytes)",
                        w,
                        h,
                        payload.len()
                    ),
                ));
            }
            let header = format!("P6\n{} {}\n255\n", w, h);
            let mut ppm = Vec::with_capacity(header.len() + w * h * 3);
            ppm.extend_from_slice(header.as_bytes());
            for px in payload[..expected].chunks_exact(4) {
                let a = px[3] as u16;
                ppm.push(((px[0] as u16 * a) / 255) as u8);
                ppm.push(((px[1] as u16 * a) / 255) as u8);
                ppm.push(((px[2] as u16 * a) / 255) as u8);
            }
            Some((
                "Rgba".to_string(),
                "inline".to_string(),
                BASE64.encode_to_string(&ppm),
            ))
        }
    }
}

#[cfg(test)]
mod protocol_unit_tests {
    use super::*;
    use crate::osc_interceptor::{
        KittyCompression, KittyImage, KittyImageAction, KittyImageFormat, KittyKeyboardFlags,
    };

    #[test]
    fn test_encode_kitty_key_disambiguate_and_report_all() {
        let mut flags = KittyKeyboardFlags::default();
        // Inactive -> None
        assert_eq!(encode_kitty_key("ESC", Modifiers::empty(), &flags), None);
        assert_eq!(encode_kitty_key("a", Modifiers::CTRL, &flags), None);

        // Bit 1: disambiguate_escape_codes
        flags.disambiguate_escape_codes = true;
        assert_eq!(
            encode_kitty_key("ESC", Modifiers::empty(), &flags),
            Some(b"\x1b[27u".to_vec())
        );
        assert_eq!(
            encode_kitty_key("a", Modifiers::CTRL, &flags),
            Some(b"\x1b[97;5u".to_vec())
        );
        assert_eq!(
            encode_kitty_key("A", Modifiers::CTRL | Modifiers::SHIFT, &flags),
            Some(b"\x1b[97;6u".to_vec())
        );
        assert_eq!(
            encode_kitty_key("RET", Modifiers::SHIFT, &flags),
            Some(b"\x1b[13;2u".to_vec())
        );
        // Unmodified printable & RET stay legacy under bit 1 only
        assert_eq!(encode_kitty_key("a", Modifiers::empty(), &flags), None);
        assert_eq!(encode_kitty_key("RET", Modifiers::empty(), &flags), None);

        // Bit 8: report_all_keys_as_escape_codes
        flags.report_all_keys_as_escape_codes = true;
        assert_eq!(
            encode_kitty_key("a", Modifiers::empty(), &flags),
            Some(b"\x1b[97u".to_vec())
        );
        assert_eq!(
            encode_kitty_key("RET", Modifiers::empty(), &flags),
            Some(b"\x1b[13u".to_vec())
        );
        assert_eq!(
            encode_kitty_key("TAB", Modifiers::empty(), &flags),
            Some(b"\x1b[9u".to_vec())
        );
    }

    #[test]
    fn test_prepare_kitty_image_rgb24_rgba32_and_zlib() {
        use base64_simd::STANDARD as BASE64;
        use flate2::write::ZlibEncoder;
        use flate2::Compression;
        use std::io::Write;

        let make_img = |action, format, compression, w, h, data| KittyImage {
            action,
            image_id: None,
            image_number: None,
            placement_id: None,
            format,
            transmission: crate::osc_interceptor::KittyTransmission::Direct,
            compression,
            width: Some(w),
            height: Some(h),
            x_offset: None,
            y_offset: None,
            data,
            more_data: false,
            source: None,
            shm_size: None,
            shm_offset: None,
            frame_number: None,
            base_frame: None,
            frame_gap: None,
            background_color: None,
            compose_mode: None,
            anim_state: None,
            loop_count: None,
            src_frame: None,
            dst_frame: None,
            compose_width: None,
            compose_height: None,
            src_x: None,
            src_y: None,
            dst_x: None,
            dst_y: None,
            free_data: true,
            placeholder: false,
            quiet: 0,
            given_id: false,
        };

        // Uncompressed 2x1 RGB24 -> PPM
        let img = make_img(
            KittyImageAction::TransmitAndDisplay,
            KittyImageFormat::Rgb,
            KittyCompression::None,
            2,
            1,
            vec![255, 0, 0, 0, 255, 0],
        );
        let (fmt, src_type, b64) = prepare_kitty_image_payload(&img).expect("rgb24 converted");
        assert_eq!(fmt, "Rgb");
        assert_eq!(src_type, "inline");
        let decoded = BASE64.decode_to_vec(b64.as_bytes()).unwrap();
        assert_eq!(decoded, b"P6\n2 1\n255\n\xff\x00\x00\x00\xff\x00");

        // Zlib-compressed 1x1 RGBA32 (50% alpha red) -> PPM
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(&[255, 0, 0, 128]).unwrap();
        let compressed = enc.finish().unwrap();
        let img2 = make_img(
            KittyImageAction::Transmit,
            KittyImageFormat::Rgba,
            KittyCompression::Zlib,
            1,
            1,
            compressed,
        );
        let (fmt2, src_type2, b642) =
            prepare_kitty_image_payload(&img2).expect("zlib rgba32 converted");
        assert_eq!(fmt2, "Rgba");
        assert_eq!(src_type2, "inline");
        let decoded2 = BASE64.decode_to_vec(b642.as_bytes()).unwrap();
        assert_eq!(decoded2, b"P6\n1 1\n255\n\x80\x00\x00");
    }
}
