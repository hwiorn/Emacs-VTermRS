#![allow(dead_code)]

use crossbeam_channel::{Receiver, Sender, unbounded};
#[cfg(unix)]
pub use std::os::unix::io::RawFd;
#[cfg(not(unix))]
pub type RawFd = i32;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::Arc;

use crate::scrollback::ScrollbackLine;

pub use crate::image_storage::{ImageFormat, ImageLimits, ImageSource};
pub use crate::osc_interceptor::{
    AudioData, ClipboardSelection, ColorSpec, ColorTarget, Context, ContextExitStatus,
    ContextMetadata, ContextType, CursorShape, DesktopNotification, FileTransfer, ImageDimension, InlineImage, KittyCompression, KittyImage, KittyImageAction, KittyImageFormat,
    KittyKeyboardFlags, KittyTransmission, MouseButton, MouseEvent, MouseEventType, MouseMode,
    NotificationUrgency, ProgramStatus, ProgressState, ShellIntegrationMark, SixelImage,
};

#[derive(Debug, Clone)]
pub enum TermEvent {
    Damage {
        start_row: u16,
        end_row: u16,
    },
    CursorMoved {
        row: u16,
        col: u16,
    },
    TitleChanged(String),
    DirectoryChanged(String),
    /// The directory of a shell on another host, as (host, directory).
    HostDirectoryChanged(String, String),
    Bell,
    ScrollbackPush(ScrollbackLine),
    ScrollbackPushBatch(Vec<ScrollbackLine>),
    /// The newest lines, this many, went back to the screen or are replaced.
    ScrollbackPop(usize),
    ScrollbackClear,
    ProcessExited(i32),
    CursorVisibilityChanged(bool),
    AltScreenChanged(bool),
    ReverseVideoChanged(bool),
    ClipboardSet {
        selection: ClipboardSelection,
        data: String,
    },
    ClipboardQuery(ClipboardSelection),
    MouseModeChanged {
        mode: u16,
        enabled: bool,
    },
    Notification(DesktopNotification),
    /// OSC 7501 Program Status Protocol report
    ProgramStatus(ProgramStatus),
    /// OSC 7501 feature detection query (`ESC ] 7501 ; ? ST`)
    ProgramStatusQuery,
    /// DEC Mode 1004 (Focus Events) toggled (`\e[?1004h` / `\e[?1004l`)
    FocusEventsChanged(bool),
    /// DEC Mode 2004 (Bracketed Paste) toggled (`\e[?2004h` / `\e[?2004l`)
    BracketedPasteChanged(bool),
    /// DEC Mode 1 (DECCKM Application Cursor Keys) toggled (`\e[?1h` / `\e[?1l`)
    ApplicationCursorKeysChanged(bool),
    /// Raw terminal query reply to write back to PTY (e.g. DECRQM, XTVERSION)
    TerminalReply(String),
    InlineImage(InlineImage),
    FileTransfer(FileTransfer),
    AudioData(AudioData),
    KittyImage(KittyImage),
    KittyKeyboardQuery(u32),
    KittyKeyboardPush(KittyKeyboardFlags),
    KittyKeyboardPop(KittyKeyboardFlags),
    BadgeChanged(String),
    UserVarChanged {
        name: String,
        value: String,
    },
    AttentionRequest(bool),
    ContextStart(Context),
    ContextEnd(Context),
    IconNameChanged(String),
    WindowTitleChanged(String),
    ColorChanged {
        target: ColorTarget,
        color: Option<ColorSpec>,
    },
    ColorQuery(ColorTarget),
    ColorSchemeQuery,
    /// A query of OSC 21: what to answer for each field, followed by the color of
    /// its target if it has one.
    KittyColorQuery(Vec<(String, Option<ColorTarget>)>),
    CursorShapeChanged(CursorShape),
    ShellIntegration(ShellIntegrationMark),
    Progress(ProgressState),
    WorkingDirectoryChanged(String),
    EmacsShellCommand {
        command: String,
        args: Vec<String>,
    },
    ColorStackPush(Vec<(ColorTarget, Option<ColorSpec>)>),
    ColorStackPop(Option<u32>),
    TermProp {
        name: String,
        value: String,
    },
    LocaleChanged(String),
    WindowsTerminalAction {
        action: String,
        args: Vec<String>,
    },
    FontSizeChanged(i32),
    EmojiStyleChanged(String),
    /// CSI 14, 16 or 18 t: the size of the text area in pixels, of a cell, or in cells.
    WindowSizeQuery(u16),
    // Kitty underline styles (CSI 4:Xm)
    UnderlineStyleChanged(crate::backend::UnderlineStyle),
    // Underline color (CSI 58:2:r:g:bm or CSI 58:5:indexm)
    UnderlineColorChanged(Option<ColorSpec>),
    // CSI 22 J - Move screen content to scrollback
    MoveScreenToScrollback,
    // CSI n + T - Unscroll (restore lines from scrollback)
    Unscroll(u16),
    // Pointer shape (OSC 22 with pointer: prefix)
    PointerShapeChanged(String),
    PointerShapePush(String),
    PointerShapePop,
    // Sixel graphics
    SixelImage(SixelImage),
    /// An image event for clients of the session server.
    ImageUpdate(Box<ImageUpdate>),
}

/// An image on the screen: its number, the line and column where it was sent, and
/// whether the line counts from the top of the alternate screen.
pub type ImagePlace = (u64, i64, u16, bool);

/// An image for clients of the session server. Frames say where it is later.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "event_type")]
pub enum ImageUpdate {
    InlineImage {
        place: Option<ImagePlace>,
        name: String,
        source_type: String,
        source_data: String,
        width: String,
        height: String,
        preserve_aspect_ratio: bool,
    },
    SixelImage {
        place: Option<ImagePlace>,
        width: u32,
        height: u32,
        data: Option<String>,
    },
    KittyImage {
        place: Option<ImagePlace>,
        action: String,
        format: String,
        source_type: String,
        source_data: String,
        width: u32,
        height: u32,
        id: u32,
        columns: u32,
        rows: u32,
        /// The number of the placement, or 0.
        #[serde(default)]
        placement: u32,
        /// The part of the image to show, see `KittyImage::source_area`.
        #[serde(default)]
        source_area: Option<[u32; 4]>,
        /// The program gave the image no id.
        #[serde(default)]
        given_id: bool,
        #[serde(default)]
        z: i32,
    },
}

/// Maximum queued events in EventChannel before excess events are dropped
/// (prevents unbounded memory growth / OOM when copy-mode pauses draining,
/// while preserving large legitimate bulk scrollback bursts of 10k+ lines).
const MAX_EVENT_CHANNEL_CAPACITY: usize = 65_536;

/// Owns the Emacs async notification pipe FD and closes it on replace or last drop.
struct ChannelFd(AtomicI32);

impl ChannelFd {
    fn new(fd: i32) -> Self {
        Self(AtomicI32::new(fd))
    }

    fn load(&self) -> i32 {
        self.0.load(Ordering::Acquire)
    }

    fn replace(&self, new_fd: i32) {
        let prev = self.0.swap(new_fd, Ordering::SeqCst);
        #[cfg(unix)]
        if prev >= 0 && prev != new_fd {
            unsafe {
                libc::close(prev);
            }
        }
    }
}

impl Drop for ChannelFd {
    fn drop(&mut self) {
        let fd = self.0.swap(-1, Ordering::SeqCst);
        #[cfg(unix)]
        if fd >= 0 {
            unsafe {
                libc::close(fd);
            }
        }
    }
}

/// Maximum total scrollback lines buffered inside `EventChannel` across all
/// pending `ScrollbackPushBatch` / `ScrollbackPush` events (H-09). Prevents OOM
/// during copy-mode pauses when high-volume PTY output emits large batches.
pub const MAX_BUFFERED_SCROLLBACK_LINES: usize = 16_384;

/// Maximum total image/file/audio payload bytes (RAM + TempFile) buffered inside
/// `EventChannel` while Emacs is paused (e.g., copy mode) (R19-H01).
pub const MAX_BUFFERED_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;

use crate::backend::{Cell, VtBackend};

/// How one row of text wraps and how many logical columns it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrappedRow {
    /// Whether this row goes on in the next one.
    pub wrapped: bool,
    /// Whether the first cell of this row is a wide character (width > 1).
    pub starts_wide: bool,
    /// Number of logical columns in this row (including extra width when a wide
    /// character occupies the last column), or 0 to fall back to `Layout.cols`.
    pub cols: u16,
    /// Whether the last cell is an unwritten cell left free before a wide
    /// character that wrapped to the next row.
    pub trailing_spacer: bool,
}

impl WrappedRow {
    pub fn plain(wrapped: bool, cols: u16) -> Self {
        Self {
            wrapped,
            starts_wide: false,
            cols,
            trailing_spacer: false,
        }
    }

    pub fn from_cells(cells: &[Cell], wrapped: bool) -> Self {
        let starts_wide = cells.first().is_some_and(|c| c.width > 1);
        let last = cells.last();
        let cols = match last {
            Some(c) if c.width > 1 => (cells.len().saturating_sub(1) + usize::from(c.width)) as u16,
            _ => cells.len() as u16,
        };
        let trailing_spacer = last.is_some_and(|c| c.width == 1 && c.char_count == 0);
        Self {
            wrapped,
            starts_wide,
            cols,
            trailing_spacer,
        }
    }

    pub fn from_screen(backend: &dyn VtBackend, row: u16, cols: u16) -> Self {
        let wrapped = backend.is_row_wrapped(row);
        let starts_wide = cols > 0 && backend.get_screen_cell(row, 0).width > 1;
        let (row_cols, trailing_spacer) = if wrapped && cols > 0 {
            let last = backend.get_screen_cell(row, cols - 1);
            let row_cols = if last.width > 1 {
                cols - 1 + u16::from(last.width)
            } else {
                cols
            };
            (row_cols, last.width == 1 && last.char_count == 0)
        } else {
            (cols, false)
        };
        Self {
            wrapped,
            starts_wide,
            cols: row_cols,
            trailing_spacer,
        }
    }

    /// Logical columns of this wrapped row before NEXT.
    pub fn logical_width(&self, next: Option<&WrappedRow>, fallback_cols: i64) -> i64 {
        let base = if self.cols > 0 { i64::from(self.cols) } else { fallback_cols };
        if self.trailing_spacer && next.is_some_and(|n| n.starts_wide) {
            (base - 1).max(1)
        } else {
            base.max(1)
        }
    }
}

pub struct EventChannel {
    sender: Sender<TermEvent>,
    receiver: Receiver<TermEvent>,
    signal_pending: Arc<AtomicBool>,
    damage_pending: Arc<AtomicBool>,
    /// Lines that have left the top of the screen so far.
    scrolled_lines: Arc<std::sync::atomic::AtomicI64>,
    least_scrolled: Arc<std::sync::atomic::AtomicI64>,
    /// More scrolled lines do not wait to be drained.
    scrollback_limit: Arc<std::sync::atomic::AtomicUsize>,
    wrapped_lines: Arc<parking_lot::Mutex<std::collections::VecDeque<WrappedRow>>>,
    resync_needed: Arc<AtomicBool>,
    scrollback_clear_dropped: Arc<AtomicBool>,
    scrollback_ring:
        Arc<parking_lot::Mutex<std::collections::VecDeque<crate::scrollback::ScrollbackLine>>>,
    buffered_payload_bytes: Arc<std::sync::atomic::AtomicUsize>,
    channel_fd: Arc<ChannelFd>,
}

impl EventChannel {
    /// Let all lines that a scrollback of LINES lines can show wait, within reason.
    pub fn set_scrollback_limit(&self, lines: usize) {
        let limit = lines.clamp(MAX_BUFFERED_SCROLLBACK_LINES, 8 * MAX_BUFFERED_SCROLLBACK_LINES);
        self.scrollback_limit.store(limit, Ordering::Release);
    }

    pub fn scrollback_limit(&self) -> usize {
        self.scrollback_limit.load(Ordering::Acquire)
    }

    pub fn new() -> Self {
        // A bounded channel would allocate all its slots, about 25 MB, at once.
        // `EventSender::deliver` enforces the limit instead.
        let (sender, receiver) = unbounded();
        Self {
            sender,
            receiver,
            signal_pending: Arc::new(AtomicBool::new(false)),
            damage_pending: Arc::new(AtomicBool::new(false)),
            scrolled_lines: Arc::default(),
            least_scrolled: Arc::default(),
            scrollback_limit: Arc::new(std::sync::atomic::AtomicUsize::new(MAX_BUFFERED_SCROLLBACK_LINES)),
            wrapped_lines: Arc::default(),
            resync_needed: Arc::new(AtomicBool::new(false)),
            scrollback_clear_dropped: Arc::new(AtomicBool::new(false)),
            scrollback_ring: Arc::new(parking_lot::Mutex::new(std::collections::VecDeque::new())),
            buffered_payload_bytes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            channel_fd: Arc::new(ChannelFd::new(-1)),
        }
    }

    pub fn set_channel_fd(&self, fd: RawFd) {
        #[cfg(unix)]
        if fd >= 0 {
            set_fd_nonblocking(fd);
        }
        self.channel_fd.replace(fd);
    }

    pub fn take_resync_needed(&self) -> bool {
        self.resync_needed.swap(false, Ordering::AcqRel)
    }

    pub fn take_scrollback_clear_dropped(&self) -> bool {
        self.scrollback_clear_dropped.swap(false, Ordering::AcqRel)
    }

    pub fn sender(&self) -> EventSender {
        EventSender {
            sender: self.sender.clone(),
            signal_pending: Arc::clone(&self.signal_pending),
            damage_pending: Arc::clone(&self.damage_pending),
            scrolled_lines: Arc::clone(&self.scrolled_lines),
            least_scrolled: Arc::clone(&self.least_scrolled),
            scrollback_limit: Arc::clone(&self.scrollback_limit),
            wrapped_lines: Arc::clone(&self.wrapped_lines),
            resync_needed: Arc::clone(&self.resync_needed),
            scrollback_clear_dropped: Arc::clone(&self.scrollback_clear_dropped),
            scrollback_ring: Arc::clone(&self.scrollback_ring),
            buffered_payload_bytes: Arc::clone(&self.buffered_payload_bytes),
            channel_fd: Arc::clone(&self.channel_fd),
        }
    }

    pub fn drain(&self) -> Vec<TermEvent> {
        self.signal_pending.store(false, Ordering::Release);
        self.damage_pending.store(false, Ordering::Release);

        let mut events = Vec::new();
        let mut drained_payload_bytes: usize = 0;
        while let Ok(event) = self.receiver.try_recv() {
            drained_payload_bytes =
                drained_payload_bytes.saturating_add(event.estimated_payload_bytes());
            events.push(event);
        }
        // Drain FIFO oldest-evicting scrollback ring AFTER channel events so any
        // queued ScrollbackClear executes first and newest lines are always kept (H3).
        let sb_lines: Vec<crate::scrollback::ScrollbackLine> = {
            let mut ring = self.scrollback_ring.lock();
            ring.drain(..).collect()
        };
        if !sb_lines.is_empty() {
            events.push(TermEvent::ScrollbackPushBatch(sb_lines));
        }
        if drained_payload_bytes > 0 {
            let mut cur = self.buffered_payload_bytes.load(Ordering::Acquire);
            loop {
                let next = cur.saturating_sub(drained_payload_bytes);
                match self.buffered_payload_bytes.compare_exchange_weak(
                    cur,
                    next,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(actual) => cur = actual,
                }
            }
        }
        events
    }

    pub fn has_pending(&self) -> bool {
        !self.receiver.is_empty() || !self.scrollback_ring.lock().is_empty()
    }
}

impl TermEvent {
    /// Estimate payload bytes (heap allocations + owned TempFile) across ALL
    /// variable-size events (images, files, audio, clipboard, notifications,
    /// context metadata, color stacks, string vectors, OSC strings) for channel
    /// backpressure in copy mode (R19-H01, R20-H01, R21-H01, R21-H02).
    pub fn estimated_payload_bytes(&self) -> usize {
        fn opt_str_bytes(s: &Option<String>) -> usize {
            s.as_ref().map_or(0, |v| v.capacity())
        }
        fn str_vec_bytes(v: &Vec<String>) -> usize {
            v.capacity()
                .saturating_mul(std::mem::size_of::<String>())
                .saturating_add(v.iter().map(|s| s.capacity()).sum::<usize>())
        }
        fn source_bytes(src: &Option<crate::image_storage::ImageSource>) -> usize {
            match src {
                Some(crate::image_storage::ImageSource::Inline(d)) => d.capacity(),
                Some(crate::image_storage::ImageSource::TempFile(p)) => {
                    std::fs::metadata(p).map(|m| m.len() as usize).unwrap_or(0)
                }
                _ => 0,
            }
        }
        fn context_bytes(ctx: &Context) -> usize {
            let m = &ctx.metadata;
            ctx.id
                .capacity()
                .saturating_add(opt_str_bytes(&m.user))
                .saturating_add(opt_str_bytes(&m.hostname))
                .saturating_add(opt_str_bytes(&m.machine_id))
                .saturating_add(opt_str_bytes(&m.boot_id))
                .saturating_add(opt_str_bytes(&m.comm))
                .saturating_add(opt_str_bytes(&m.cwd))
                .saturating_add(opt_str_bytes(&m.cmdline))
                .saturating_add(opt_str_bytes(&m.vm))
                .saturating_add(opt_str_bytes(&m.container))
                .saturating_add(opt_str_bytes(&m.target_user))
                .saturating_add(opt_str_bytes(&m.target_host))
                .saturating_add(opt_str_bytes(&m.session_id))
                .saturating_add(opt_str_bytes(&m.signal))
        }
        match self {
            TermEvent::InlineImage(img) => img
                .data
                .capacity()
                .saturating_add(opt_str_bytes(&img.name))
                .saturating_add(source_bytes(&img.source)),
            TermEvent::KittyImage(img) => {
                img.data.capacity().saturating_add(source_bytes(&img.source))
            }
            TermEvent::SixelImage(img) => img.data.capacity(),
            TermEvent::FileTransfer(ft) => ft.data.capacity().saturating_add(ft.name.capacity()),
            TermEvent::AudioData(a) => a
                .data
                .capacity()
                .saturating_add(opt_str_bytes(&a.name))
                .saturating_add(opt_str_bytes(&a.mime_type)),
            TermEvent::ClipboardSet { data, .. } => data.capacity(),
            TermEvent::TitleChanged(s)
            | TermEvent::DirectoryChanged(s)
            | TermEvent::TerminalReply(s)
            | TermEvent::BadgeChanged(s)
            | TermEvent::IconNameChanged(s)
            | TermEvent::WindowTitleChanged(s)
            | TermEvent::WorkingDirectoryChanged(s)
            | TermEvent::LocaleChanged(s)
            | TermEvent::EmojiStyleChanged(s)
            | TermEvent::PointerShapeChanged(s)
            | TermEvent::PointerShapePush(s) => s.capacity(),
            TermEvent::Notification(n) => {
                n.body.capacity().saturating_add(opt_str_bytes(&n.title))
            }
            TermEvent::ProgramStatus(st) => opt_str_bytes(&st.id)
                .saturating_add(opt_str_bytes(&st.app))
                .saturating_add(opt_str_bytes(&st.title))
                .saturating_add(opt_str_bytes(&st.msg)),
            TermEvent::ContextStart(ctx) | TermEvent::ContextEnd(ctx) => context_bytes(ctx),
            TermEvent::ColorStackPush(entries) => entries
                .capacity()
                .saturating_mul(std::mem::size_of::<(ColorTarget, Option<ColorSpec>)>()),
            TermEvent::UserVarChanged { name, value } | TermEvent::TermProp { name, value } => {
                name.capacity().saturating_add(value.capacity())
            }
            TermEvent::EmacsShellCommand { command, args } => {
                command.capacity().saturating_add(str_vec_bytes(args))
            }
            TermEvent::WindowsTerminalAction { action, args } => {
                action.capacity().saturating_add(str_vec_bytes(args))
            }
            _ => 0,
        }
    }

    /// Delete any Rust-owned `ImageSource::TempFile` attached to this event
    /// when discarded before reaching Emacs (R18-H01).
    pub fn cleanup_owned_temp_file(&self) {
        match self {
            TermEvent::InlineImage(img) => {
                if let Some(crate::image_storage::ImageSource::TempFile(ref path)) = img.source {
                    let _ = std::fs::remove_file(path);
                }
            }
            TermEvent::KittyImage(img) => {
                if let Some(crate::image_storage::ImageSource::TempFile(ref path)) = img.source {
                    let _ = std::fs::remove_file(path);
                }
            }
            _ => {}
        }
    }
}

impl Default for EventChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for EventChannel {
    fn drop(&mut self) {
        while let Ok(ev) = self.receiver.try_recv() {
            ev.cleanup_owned_temp_file();
        }
    }
}

/// Lines whose wrapping is remembered to follow images through a reflow.
const MAX_WRAPPED_LINES: usize = 65_536;

#[derive(Clone)]
pub struct EventSender {
    sender: Sender<TermEvent>,
    signal_pending: Arc<AtomicBool>,
    damage_pending: Arc<AtomicBool>,
    /// Lines that have left the top of the screen so far.
    scrolled_lines: Arc<std::sync::atomic::AtomicI64>,
    least_scrolled: Arc<std::sync::atomic::AtomicI64>,
    /// More scrolled lines do not wait to be drained.
    scrollback_limit: Arc<std::sync::atomic::AtomicUsize>,
    wrapped_lines: Arc<parking_lot::Mutex<std::collections::VecDeque<WrappedRow>>>,
    resync_needed: Arc<AtomicBool>,
    scrollback_clear_dropped: Arc<AtomicBool>,
    scrollback_ring:
        Arc<parking_lot::Mutex<std::collections::VecDeque<crate::scrollback::ScrollbackLine>>>,
    buffered_payload_bytes: Arc<std::sync::atomic::AtomicUsize>,
    channel_fd: Arc<ChannelFd>,
}

impl EventSender {
    pub fn scrolled_lines(&self) -> i64 {
        self.scrolled_lines.load(Ordering::Acquire)
    }

    /// Watch from now on how many of the scrolled lines stay as they are.
    pub fn note_scrolled_lines(&self) {
        self.least_scrolled.store(self.scrolled_lines(), Ordering::Release);
    }

    /// The least number of scrolled lines since `note_scrolled_lines`: those before
    /// did not return to the screen.
    pub fn least_scrolled_lines(&self) -> i64 {
        self.least_scrolled.load(Ordering::Acquire)
    }

    /// Wrap and column metadata for each of the last lines that left the screen,
    /// oldest first.
    pub fn wrapped_lines(&self) -> Vec<WrappedRow> {
        self.wrapped_lines.lock().iter().copied().collect()
    }

    /// Drop remembered scrollback wrap metadata (e.g. after clearing scrollback).
    pub fn clear_wrapped_lines(&self) {
        self.wrapped_lines.lock().clear();
    }

    fn log_wrapped_lines(&self, event: &TermEvent) {
        let mut wrapped = self.wrapped_lines.lock();
        match event {
            TermEvent::ScrollbackPushBatch(lines) => wrapped.extend(
                lines
                    .iter()
                    .map(|line| WrappedRow::from_cells(&line.cells, line.wrapped)),
            ),
            TermEvent::ScrollbackPush(line) => {
                wrapped.push_back(WrappedRow::from_cells(&line.cells, line.wrapped));
            }
            TermEvent::ScrollbackPop(count) => {
                let left = wrapped.len().saturating_sub(*count);
                wrapped.truncate(left);
            }
            _ => {}
        }
        let excess = wrapped.len().saturating_sub(MAX_WRAPPED_LINES);
        wrapped.drain(..excess);
    }

    pub fn send(&self, event: TermEvent) {
        self.deliver(event);
    }

    /// Send EVENT and return whether it was accepted rather than dropped.
    pub fn deliver(&self, mut event: TermEvent) -> bool {
        let scrolled = match &event {
            TermEvent::ScrollbackPushBatch(lines) => lines.len() as i64,
            TermEvent::ScrollbackPush(_) => 1,
            TermEvent::ScrollbackPop(count) => -(*count as i64),
            _ => 0,
        };
        if scrolled != 0 {
            let before = self.scrolled_lines.fetch_add(scrolled, Ordering::AcqRel);
            self.least_scrolled.fetch_min(before + scrolled, Ordering::AcqRel);
            self.log_wrapped_lines(&event);
        }
        // Coalesce redundant Damage events per drain cycle: backends already
        // track exact damage bounds in get_damage(), so spamming 10+ Damage
        // events per line wastes CPU and crowds out scrollback events.
        if matches!(event, TermEvent::Damage { .. })
            && self.damage_pending.swap(true, Ordering::AcqRel)
        {
            return true;
        }

        // Route scrollback pushes through a bounded FIFO oldest-evicting ring so
        // bursts in copy-mode always preserve the newest 16,384 lines instead of
        // dropping recent output (H3).
        let limit = self.scrollback_limit.load(Ordering::Acquire);
        match event {
            TermEvent::ScrollbackPushBatch(mut lines) => {
                if !lines.is_empty() {
                    if lines.len() > limit {
                        let drop_count = lines.len() - limit;
                        lines.drain(..drop_count);
                    }
                    let mut ring = self.scrollback_ring.lock();
                    let overflow = ring
                        .len()
                        .saturating_add(lines.len())
                        .saturating_sub(limit);
                    if overflow > 0 {
                        let to_drop = overflow.min(ring.len());
                        ring.drain(..to_drop);
                    }
                    ring.extend(lines);
                }
                let fd = self.channel_fd.load();
                if fd >= 0
                    && self
                        .signal_pending
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                        .is_ok()
                {
                    notify_emacs(fd);
                }
                return true;
            }
            TermEvent::ScrollbackPush(line) => {
                {
                    let mut ring = self.scrollback_ring.lock();
                    if ring.len() >= limit {
                        ring.pop_front();
                    }
                    ring.push_back(line);
                }
                let fd = self.channel_fd.load();
                if fd >= 0
                    && self
                        .signal_pending
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                        .is_ok()
                {
                    notify_emacs(fd);
                }
                return true;
            }
            TermEvent::ScrollbackPop(ref mut count) => {
                // Cancel the most recently buffered un-drained scrollback push first
                // so a Pop arriving before drain() never inverts order with scrollback_ring.
                let mut ring = self.scrollback_ring.lock();
                while *count > 0 && ring.pop_back().is_some() {
                    *count -= 1;
                }
                if *count == 0 {
                    return true;
                }
            }
            TermEvent::ScrollbackClear => {
                self.wrapped_lines.lock().clear();
                self.scrollback_ring.lock().clear();
            }
            _ => {}
        }

        // Atomically reserve payload bytes BEFORE try_send so concurrent producers
        // cannot exceed MAX_BUFFERED_PAYLOAD_BYTES and drain() never sees phantom bytes.
        let payload_bytes_to_add = event.estimated_payload_bytes();
        if payload_bytes_to_add > 0 {
            let mut cur = self.buffered_payload_bytes.load(Ordering::Acquire);
            loop {
                let next = cur.saturating_add(payload_bytes_to_add);
                if next > MAX_BUFFERED_PAYLOAD_BYTES {
                    self.resync_needed.store(true, Ordering::Release);
                    event.cleanup_owned_temp_file();
                    return false;
                }
                match self.buffered_payload_bytes.compare_exchange_weak(
                    cur,
                    next,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(actual) => cur = actual,
                }
            }
        }

        let is_critical = matches!(
            event,
            TermEvent::ScrollbackClear
                | TermEvent::AltScreenChanged(_)
                | TermEvent::MouseModeChanged { .. }
                | TermEvent::FocusEventsChanged(_)
                | TermEvent::BracketedPasteChanged(_)
                | TermEvent::ApplicationCursorKeysChanged(_)
                | TermEvent::CursorVisibilityChanged(_)
                | TermEvent::CursorShapeChanged(_)
                | TermEvent::KittyKeyboardPush(_)
                | TermEvent::KittyKeyboardPop(_)
                | TermEvent::ProgramStatus(_)
                | TermEvent::TitleChanged(_)
                | TermEvent::DirectoryChanged(_)
        );

        // Non-blocking try_send prevents copy-mode pauses or event floods
        // from ever blocking the producer or growing unboundedly to OOM.
        let mut delivered = true;
        let result = if self.sender.len() < MAX_EVENT_CHANNEL_CAPACITY {
            self.sender.send(event)
        } else {
            Err(crossbeam_channel::SendError(event))
        };
        match result {
            Ok(()) => {}
            Err(err) => {
                if payload_bytes_to_add > 0 {
                    let mut cur = self.buffered_payload_bytes.load(Ordering::Acquire);
                    loop {
                        let next = cur.saturating_sub(payload_bytes_to_add);
                        match self.buffered_payload_bytes.compare_exchange_weak(
                            cur,
                            next,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        ) {
                            Ok(_) => break,
                            Err(actual) => cur = actual,
                        }
                    }
                }
                delivered = false;
                let dropped = err.into_inner();
                let was_sb_clear = matches!(dropped, TermEvent::ScrollbackClear);
                dropped.cleanup_owned_temp_file();
                if was_sb_clear {
                    self.scrollback_clear_dropped.store(true, Ordering::Release);
                }
                if is_critical {
                    self.resync_needed.store(true, Ordering::Release);
                }
            }
        }

        // Coalesce async pipe notifications to at most 1 byte per drain cycle.
        // Without this + O_NONBLOCK, >16KB events in one burst fills the OS
        // pipe buffer and permanently deadlocks Emacs's main thread in write(2).
        let fd = self.channel_fd.load();
        if fd >= 0
            && self
                .signal_pending
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            notify_emacs(fd);
        }
        delivered
    }
}

impl EventSender {
    #[cfg(test)]
    pub fn new_for_test(sender: Sender<TermEvent>) -> Self {
        Self {
            sender,
            signal_pending: Arc::new(AtomicBool::new(false)),
            damage_pending: Arc::new(AtomicBool::new(false)),
            scrolled_lines: Arc::default(),
            least_scrolled: Arc::default(),
            scrollback_limit: Arc::new(std::sync::atomic::AtomicUsize::new(MAX_BUFFERED_SCROLLBACK_LINES)),
            wrapped_lines: Arc::default(),
            resync_needed: Arc::new(AtomicBool::new(false)),
            scrollback_clear_dropped: Arc::new(AtomicBool::new(false)),
            scrollback_ring: Arc::new(parking_lot::Mutex::new(std::collections::VecDeque::new())),
            buffered_payload_bytes: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            channel_fd: Arc::new(ChannelFd::new(-1)),
        }
    }
}

#[cfg(unix)]
fn set_fd_nonblocking(fd: RawFd) {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags >= 0 && (flags & libc::O_NONBLOCK) == 0 {
            let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

#[cfg(unix)]
fn notify_emacs(fd: RawFd) {
    let byte: u8 = 0;
    // Non-blocking single-byte wakeup; EAGAIN/EWOULDBLOCK simply means the
    // pipe already has unread wakeup bytes queued for Emacs.
    unsafe {
        let _ = libc::write(fd, &byte as *const u8 as *const libc::c_void, 1);
    }
}

#[cfg(not(unix))]
fn notify_emacs(_fd: RawFd) {}

pub type SharedEventChannel = Arc<EventChannel>;

pub fn create_event_channel() -> SharedEventChannel {
    Arc::new(EventChannel::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_channel_allocates_no_slots() {
        // The limit is checked when sending: see the test below.
        assert_eq!(EventChannel::new().receiver.capacity(), None);
    }

    #[test]
    fn event_channel_caps_capacity_without_blocking() {
        let ch = EventChannel::new();
        let tx = ch.sender();
        for _ in 0..100_000 {
            tx.send(TermEvent::Bell);
        }
        let drained = ch.drain();
        assert_eq!(drained.len(), MAX_EVENT_CHANNEL_CAPACITY);
    }

    #[cfg(unix)]
    #[test]
    fn async_pipe_burst_coalesces_to_one_byte_and_never_deadlocks() {
        let mut fds = [-1i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let read_fd = fds[0];
        let write_fd = fds[1];

        let ch = EventChannel::new();
        ch.set_channel_fd(write_fd);
        let tx = ch.sender();

        // 100,000 events far exceeds macOS 16KB / Linux 64KB pipe buffers;
        // must coalesce to 1 wakeup byte and never block.
        for _ in 0..100_000 {
            tx.send(TermEvent::Bell);
        }

        let mut buf = [0u8; 64];
        set_fd_nonblocking(read_fd);
        let n = unsafe { libc::read(read_fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        assert_eq!(n, 1, "expected exactly 1 coalesced wakeup byte");

        let _ = ch.drain();
        tx.send(TermEvent::Bell);
        let n2 = unsafe { libc::read(read_fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        assert_eq!(n2, 1, "expected fresh wakeup byte after drain");

        // write_fd is now owned by EventChannel (ChannelFd) and closed on drop.
        unsafe {
            libc::close(read_fd);
        }
    }

    #[cfg(unix)]
    #[test]
    fn channel_fd_closes_on_replace_and_drop() {
        let mut fds1 = [-1i32; 2];
        let mut fds2 = [-1i32; 2];
        assert_eq!(unsafe { libc::pipe(fds1.as_mut_ptr()) }, 0);
        assert_eq!(unsafe { libc::pipe(fds2.as_mut_ptr()) }, 0);
        let (r1, w1) = (fds1[0], fds1[1]);
        let (r2, w2) = (fds2[0], fds2[1]);

        {
            let ch = EventChannel::new();
            ch.set_channel_fd(w1);
            // Replacing w1 with w2 must close w1 so r1 sees EOF (0).
            ch.set_channel_fd(w2);
            let mut b = [0u8; 4];
            let n1 = unsafe { libc::read(r1, b.as_mut_ptr() as *mut libc::c_void, b.len()) };
            assert_eq!(n1, 0, "replaced channel fd must be closed");
        }
        // Dropping EventChannel must close w2 so r2 sees EOF (0).
        let mut b = [0u8; 4];
        let n2 = unsafe { libc::read(r2, b.as_mut_ptr() as *mut libc::c_void, b.len()) };
        assert_eq!(n2, 0, "dropped channel fd must be closed");

        unsafe {
            libc::close(r1);
            libc::close(r2);
        }
    }

    #[test]
    fn critical_event_drop_sets_resync_needed() {
        let ch = EventChannel::new();
        let tx = ch.sender();
        assert!(!ch.take_resync_needed());
        for _ in 0..MAX_EVENT_CHANNEL_CAPACITY {
            tx.send(TermEvent::Bell);
        }
        // Channel is now full; sending a critical event sets resync_needed.
        tx.send(TermEvent::ScrollbackClear);
        assert!(ch.take_resync_needed());
        // Consumed once.
        assert!(!ch.take_resync_needed());

        // Stateful protocol events tracked by snapshot_full_protocol_events must also trigger resync.
        let extra_critical = [
            TermEvent::CursorVisibilityChanged(false),
            TermEvent::CursorShapeChanged(CursorShape::Bar),
            TermEvent::KittyKeyboardPush(KittyKeyboardFlags::default()),
            TermEvent::KittyKeyboardPop(KittyKeyboardFlags::default()),
            TermEvent::ProgramStatus(ProgramStatus::clear()),
        ];
        for ev in extra_critical {
            tx.send(ev);
            assert!(ch.take_resync_needed());
            assert!(!ch.take_resync_needed());
        }
    }
}
