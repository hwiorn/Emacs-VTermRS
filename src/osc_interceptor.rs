#![allow(dead_code)]
//! OSC/APC/DCS Interceptor - Backend-agnostic terminal protocol handler
//!
//! Intercepts and processes terminal escape sequences before they reach the backend.
//! All protocols are handled at the module level, making them work with any backend.
//!
//! Supported protocols:
//! - OSC 52: Clipboard (set/query)
//! - OSC 7: Directory change (file:// URL)
//! - OSC 8: Hyperlinks
//! - OSC 1337: iTerm2 (images, files, notifications, badges, etc.)
//! - OSC 9: Desktop notifications (ConEmu/iTerm2)
//! - APC/OSC Kitty Graphics Protocol
//! - Kitty Keyboard Protocol
//! - Custom Audio Protocol

use crate::event::{EventSender, TermEvent};
use crate::image_storage::{ChunkedImageBuilder, ImageLimits, ImageSource};
use base64_simd::STANDARD as BASE64;
use std::collections::HashMap;

/// LUT for hex digit to value conversion (0-15 for valid hex, 255 for invalid)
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

/// LUT for value to lowercase hex digit conversion
const HEX_ENCODE_LUT: [u8; 16] = *b"0123456789abcdef";

/// Parse a 2-character hex string to u8 using LUT (faster than SIMD for small inputs)
#[inline]
fn hex_to_u8(s: &str) -> Option<u8> {
    let bytes = s.as_bytes();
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

/// Encode a byte to 2 hex characters using LUT
#[inline]
fn u8_to_hex(byte: u8, out: &mut [u8]) {
    out[0] = HEX_ENCODE_LUT[(byte >> 4) as usize];
    out[1] = HEX_ENCODE_LUT[(byte & 0x0F) as usize];
}

// =============================================================================
// Data Types
// =============================================================================

#[derive(Debug, Clone, PartialEq)]
pub enum ClipboardSelection {
    Primary,
    Clipboard,
    Both,
    Custom(String),
}

impl ClipboardSelection {
    /// The selections that S names. The answer to a query repeats the name, so that
    /// any other text is not kept.
    pub fn from_str(s: &str) -> Self {
        match s {
            "p" => Self::Primary,
            "c" => Self::Clipboard,
            "pc" | "cp" | "s" | "" => Self::Both,
            other if other.len() <= 16 && other.bytes().all(|b| b"cpqs01234567".contains(&b)) => {
                Self::Custom(other.to_string())
            }
            _ => Self::Clipboard,
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Primary => "p",
            Self::Clipboard => "c",
            Self::Both => "pc",
            Self::Custom(s) => s,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hyperlink {
    pub id: Option<String>,
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct InlineImage {
    pub name: Option<String>,
    pub width: Option<ImageDimension>,
    pub height: Option<ImageDimension>,
    pub preserve_aspect_ratio: bool,
    pub data: Vec<u8>,
    pub source: Option<ImageSource>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ImageDimension {
    Pixels(u32),
    Cells(u32),
    Percent(u32),
    Auto,
}

impl ImageDimension {
    fn parse(s: &str) -> Option<Self> {
        if s.is_empty() || s == "auto" {
            return Some(Self::Auto);
        }
        if let Some(n) = s.strip_suffix("px") {
            return n.parse().ok().map(Self::Pixels);
        }
        if let Some(n) = s.strip_suffix('%') {
            return n.parse().ok().map(Self::Percent);
        }
        s.parse().ok().map(Self::Cells)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileTransfer {
    pub name: String,
    pub size: Option<u64>,
    pub data: Vec<u8>,
    pub inline: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DesktopNotification {
    pub title: Option<String>,
    pub body: String,
    pub urgency: NotificationUrgency,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotificationUrgency {
    Low,
    #[default]
    Normal,
    Critical,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioData {
    pub name: Option<String>,
    pub mime_type: Option<String>,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SixelImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KittyImage {
    pub action: KittyImageAction,
    pub image_id: Option<u32>,
    pub image_number: Option<u32>,
    pub placement_id: Option<u32>,
    pub format: KittyImageFormat,
    pub transmission: KittyTransmission,
    pub compression: KittyCompression,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub x_offset: Option<u32>,
    pub y_offset: Option<u32>,
    pub data: Vec<u8>,
    pub more_data: bool,
    pub source: Option<ImageSource>,
    pub shm_size: Option<u64>,
    pub shm_offset: Option<u64>,
    pub frame_number: Option<u32>,
    pub base_frame: Option<u32>,
    pub frame_gap: Option<i32>,
    pub background_color: Option<u32>,
    pub compose_mode: Option<u8>,
    pub anim_state: Option<u8>,
    pub loop_count: Option<u32>,
    pub src_frame: Option<u32>,
    pub dst_frame: Option<u32>,
    pub compose_width: Option<u32>,
    pub compose_height: Option<u32>,
    pub src_x: Option<u32>,
    pub src_y: Option<u32>,
    pub dst_x: Option<u32>,
    pub dst_y: Option<u32>,
    /// For a delete: also free the stored image, not only its placements.
    pub free_data: bool,
    /// The program writes `U+10EEEE` where the image has to be (U=1).
    pub placeholder: bool,
    /// Which replies the program does not want: 1 is success, 2 is errors too.
    pub quiet: u8,
    /// The program gave no id, so that `image_id` is from here.
    pub given_id: bool,
}

impl KittyImage {
    /// Display area as `(columns, rows)`; 0 means unspecified.
    ///
    /// The `c`/`r` keys carry frame numbers for animation actions and the
    /// display size only for the actions that place an image.
    pub fn display_cells(&self) -> (u32, u32) {
        match self.action {
            KittyImageAction::TransmitAndDisplay | KittyImageAction::Display => (
                self.base_frame.unwrap_or(0),
                self.frame_number.unwrap_or(0),
            ),
            _ => (0, 0),
        }
    }

    /// Which of several images at a place is above the others.
    pub fn z_index(&self) -> i32 {
        match self.action {
            KittyImageAction::TransmitAndDisplay | KittyImageAction::Display => {
                self.frame_gap.unwrap_or(0)
            }
            _ => 0,
        }
    }

    /// The id and the placement of the image, if the program gave it an id.
    pub fn key(&self) -> Option<KittyKey> {
        let id = self.image_id.filter(|&id| id > 0)?;
        Some((id, self.placement_id.unwrap_or(0)))
    }

    /// The part to show as `[x, y, width, height]` in pixels of the image, where a
    /// size of 0 means all that is left. None is the whole image.
    pub fn source_area(&self) -> Option<[u32; 4]> {
        if !matches!(
            self.action,
            KittyImageAction::TransmitAndDisplay | KittyImageAction::Display
        ) {
            return None;
        }
        let area = [self.x_offset, self.y_offset, self.compose_width, self.compose_height]
            .map(|n| n.unwrap_or(0));
        (area != [0; 4]).then_some(area)
    }
}

/// The id of a Kitty image and the number of one of its placements. A placement
/// with number 0 has no name: showing the image again adds another.
pub type KittyKey = (u32, u32);

/// The first of the ids for images that came with a number only, far from the small
/// ones that programs mostly choose.
pub const GIVEN_KITTY_IDS: u32 = 0x4000_0000;

/// Which Kitty images a program deletes: those for which all of this holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KittyDeletion {
    /// They cover the cell of the cursor.
    pub at_cursor: bool,
    /// They cover this column and this row of the screen, from 0.
    pub column: Option<u16>,
    pub row: Option<u16>,
    pub z: Option<i32>,
}

/// The parts so far of a notification of Kitty.
#[derive(Debug, Default)]
struct KittyNotification {
    id: String,
    title: Vec<u8>,
    body: Vec<u8>,
    urgency: NotificationUrgency,
}

/// Whether an answer can repeat ID. Answers are input of the program, and of the
/// shell if a file is printed, which would run what comes after a line end.
fn is_harmless_id(id: &[u8]) -> bool {
    let harmless = |b: &u8| b.is_ascii_alphanumeric() || b"-_+.".contains(b);
    !id.is_empty() && id.len() <= 128 && id.iter().all(harmless)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KittyImageAction {
    #[default]
    Transmit,
    TransmitAndDisplay,
    Query,
    Display,
    Delete,
    TransmitAnimation,
    AnimationControl,
    Compose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KittyImageFormat {
    #[default]
    Rgba,
    Rgb,
    Png,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KittyTransmission {
    #[default]
    Direct,
    File,
    TempFile,
    SharedMemory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum KittyCompression {
    #[default]
    None,
    Zlib,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KittyKeyboardFlags {
    pub disambiguate_escape_codes: bool,
    pub report_event_types: bool,
    pub report_alternate_keys: bool,
    pub report_all_keys_as_escape_codes: bool,
    pub report_associated_text: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextType {
    Boot,
    Container,
    Vm,
    Elevate,
    Chpriv,
    Subcontext,
    Remote,
    Shell,
    Command,
    App,
    Service,
    Session,
    Unknown,
}

impl ContextType {
    fn from_str(s: &str) -> Self {
        match s {
            "boot" => Self::Boot,
            "container" => Self::Container,
            "vm" => Self::Vm,
            "elevate" => Self::Elevate,
            "chpriv" => Self::Chpriv,
            "subcontext" => Self::Subcontext,
            "remote" => Self::Remote,
            "shell" => Self::Shell,
            "command" => Self::Command,
            "app" => Self::App,
            "service" => Self::Service,
            "session" => Self::Session,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::Container => "container",
            Self::Vm => "vm",
            Self::Elevate => "elevate",
            Self::Chpriv => "chpriv",
            Self::Subcontext => "subcontext",
            Self::Remote => "remote",
            Self::Shell => "shell",
            Self::Command => "command",
            Self::App => "app",
            Self::Service => "service",
            Self::Session => "session",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextExitStatus {
    Success,
    Failure,
    Crash,
    Interrupt,
}

impl ContextExitStatus {
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "success" => Some(Self::Success),
            "failure" => Some(Self::Failure),
            "crash" => Some(Self::Crash),
            "interrupt" => Some(Self::Interrupt),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Crash => "crash",
            Self::Interrupt => "interrupt",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContextMetadata {
    pub context_type: Option<ContextType>,
    pub user: Option<String>,
    pub hostname: Option<String>,
    pub machine_id: Option<String>,
    pub boot_id: Option<String>,
    pub pid: Option<u64>,
    pub pidfd_id: Option<u64>,
    pub comm: Option<String>,
    pub cwd: Option<String>,
    pub cmdline: Option<String>,
    pub vm: Option<String>,
    pub container: Option<String>,
    pub target_user: Option<String>,
    pub target_host: Option<String>,
    pub session_id: Option<String>,
    pub exit_status: Option<ContextExitStatus>,
    pub exit_code: Option<u8>,
    pub signal: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Context {
    pub id: String,
    pub metadata: ContextMetadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellIntegrationMark {
    PromptStart,
    PromptEnd,
    CommandStart,
    CommandEnd,
    CommandFinished { exit_code: Option<i32> },
}

impl ShellIntegrationMark {
    /// The name for Emacs, and how the command ended if that is known.
    pub fn describe(&self) -> (&'static str, Option<i32>) {
        match self {
            Self::PromptStart => ("prompt-start", None),
            Self::PromptEnd => ("prompt-end", None),
            Self::CommandStart => ("command-start", None),
            Self::CommandEnd => ("command-end", None),
            Self::CommandFinished { exit_code } => ("command-finished", *exit_code),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColorSpec {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl ColorSpec {
    pub fn from_rgb_str(s: &str) -> Option<Self> {
        if !s.is_ascii() {
            return None;
        }
        if s.starts_with("rgb:") {
            let parts: Vec<&str> = s[4..].split('/').collect();
            if parts.len() == 3 {
                let parse_channel = |p: &str| -> Option<u8> {
                    match p.len() {
                        1 => {
                            let d = u8::from_str_radix(p, 16).ok()?;
                            Some((d << 4) | d)
                        }
                        2 => hex_to_u8(p),
                        3 | 4 => {
                            if !p.bytes().all(|b| b.is_ascii_hexdigit()) {
                                return None;
                            }
                            hex_to_u8(&p[..2])
                        }
                        _ => None,
                    }
                };
                let r = parse_channel(parts[0])?;
                let g = parse_channel(parts[1])?;
                let b = parse_channel(parts[2])?;
                return Some(Self { r, g, b });
            }
        }
        if let Some(levels) = s.strip_prefix("rgbi:") {
            let mut levels = levels.split('/').map(|level| level.parse::<f64>().ok());
            let mut next = || Some((levels.next()??.clamp(0.0, 1.0) * 255.0).round() as u8);
            let color = Self { r: next()?, g: next()?, b: next()? };
            return levels.next().is_none().then_some(color);
        }
        if let Some(digits) = s.strip_prefix('#') {
            let width = digits.len() / 3;
            if digits.len() % 3 != 0 || !(1..=4).contains(&width) {
                return None;
            }
            // A single digit is the upper half, as X11 has it.
            let channel = |index: usize| {
                let digits = &digits[index * width..][..width.min(2)];
                let value = digits.bytes().try_fold(0, |value, digit| {
                    Some(value * 16 + (digit as char).to_digit(16)?)
                })?;
                Some(if width == 1 { value * 16 } else { value } as u8)
            };
            return Some(Self { r: channel(0)?, g: channel(1)?, b: channel(2)? });
        }
        crate::color_names::color_by_name(s).map(|(r, g, b)| Self { r, g, b })
    }

    pub fn to_hex(&self) -> String {
        let mut buf = [0u8; 7];
        buf[0] = b'#';
        u8_to_hex(self.r, &mut buf[1..3]);
        u8_to_hex(self.g, &mut buf[3..5]);
        u8_to_hex(self.b, &mut buf[5..7]);
        unsafe { String::from_utf8_unchecked(buf.to_vec()) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorTarget {
    Foreground,
    Background,
    Cursor,
    SelectionForeground,
    SelectionBackground,
    Palette(u8),
    // Special colors (OSC 5/6/105)
    Bold,
    Underline,
    Blink,
    ReverseVideo,
    Italic,
    // Mouse colors (OSC 13/14)
    MouseForeground,
    MouseBackground,
}

/// Whether text on this background is meant to be light.
pub fn is_dark_background((r, g, b): (u8, u8, u8)) -> bool {
    299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b) < 128_000
}

/// What programs get for `CSI ? 996 n`, and with mode 2031 when it changes.
pub fn color_scheme_report(dark: bool) -> &'static str {
    if dark { "\x1b[?997;1n" } else { "\x1b[?997;2n" }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorShape {
    Default,
    Block,
    Underline,
    Bar,
}

impl CursorShape {
    fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "default" | "" => Some(Self::Default),
            "block" => Some(Self::Block),
            "underline" => Some(Self::Underline),
            "bar" | "ibeam" | "beam" => Some(Self::Bar),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProgressState {
    Hidden,
    Normal(u8),
    Error(u8),
    Indeterminate,
    Paused(u8),
}

impl ProgressState {
    /// The name for Emacs, and the percentage or 0.
    pub fn describe(&self) -> (&'static str, u8) {
        match self {
            Self::Hidden => ("hidden", 0),
            Self::Normal(percent) => ("normal", *percent),
            Self::Error(percent) => ("error", *percent),
            Self::Indeterminate => ("indeterminate", 0),
            Self::Paused(percent) => ("paused", *percent),
        }
    }

    fn parse(state: u32, progress: Option<u32>) -> Self {
        let pct = progress.unwrap_or(0).min(100) as u8;
        match state {
            0 => Self::Hidden,
            1 => Self::Normal(pct),
            2 => Self::Error(pct),
            3 => Self::Indeterminate,
            4 => Self::Paused(pct),
            _ => Self::Hidden,
        }
    }
}

impl Default for KittyKeyboardFlags {
    fn default() -> Self {
        Self {
            disambiguate_escape_codes: false,
            report_event_types: false,
            report_alternate_keys: false,
            report_all_keys_as_escape_codes: false,
            report_associated_text: false,
        }
    }
}

/// OSC 7501 Program Status Protocol state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramStatusState {
    Idle,
    Working,
    Blocked,
    Done,
    Error,
    Clear,
}

impl ProgramStatusState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Error => "error",
            Self::Clear => "clear",
        }
    }
}

/// OSC 7501 blocked subtype (`kind=...`, valid only when `state=blocked`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramStatusBlockedKind {
    Permission,
    Question,
    Auth,
}

impl ProgramStatusBlockedKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::Question => "question",
            Self::Auth => "auth",
        }
    }
}

/// Parsed OSC 7501 Program Status report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramStatus {
    pub state: ProgramStatusState,
    pub kind: Option<ProgramStatusBlockedKind>,
    pub progress: Option<u8>,
    pub id: Option<String>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

impl ProgramStatus {
    pub fn clear() -> Self {
        Self {
            state: ProgramStatusState::Clear,
            kind: None,
            progress: None,
            id: None,
            app: None,
            title: None,
            msg: None,
        }
    }
}

impl KittyKeyboardFlags {
    fn from_bits(bits: u32) -> Self {
        Self {
            disambiguate_escape_codes: bits & 1 != 0,
            report_event_types: bits & 2 != 0,
            report_alternate_keys: bits & 4 != 0,
            report_all_keys_as_escape_codes: bits & 8 != 0,
            report_associated_text: bits & 16 != 0,
        }
    }

    pub fn to_bits(&self) -> u32 {
        let mut bits = 0u32;
        if self.disambiguate_escape_codes {
            bits |= 1;
        }
        if self.report_event_types {
            bits |= 2;
        }
        if self.report_alternate_keys {
            bits |= 4;
        }
        if self.report_all_keys_as_escape_codes {
            bits |= 8;
        }
        if self.report_associated_text {
            bits |= 16;
        }
        bits
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    Release,
    WheelUp,
    WheelDown,
    WheelLeft,
    WheelRight,
    Button4,
    Button5,
    Button6,
    Button7,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseEventType {
    Press,
    Release,
    Drag,
    Move,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MouseEvent {
    pub button: MouseButton,
    pub event_type: MouseEventType,
    pub row: u16,
    pub col: u16,
    pub shift: bool,
    pub meta: bool,
    pub ctrl: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MouseMode {
    pub basic: bool,
    pub button_event: bool,
    pub any_event: bool,
    pub sgr: bool,
    pub utf8: bool,
    pub urxvt: bool,
    pub pixel: bool,
}

impl MouseMode {
    pub fn is_enabled(&self) -> bool {
        self.basic || self.button_event || self.any_event
    }
}

// =============================================================================
// Parser State
// =============================================================================

#[derive(Debug, Clone, PartialEq)]
enum ParserState {
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    OscStart,
    OscParam,
    OscPayload,
    OscEscape,
    ApcStart,
    ApcPayload,
    ApcEscape,
    DcsEntry,
    DcsParam,
    DcsPayload,
    DcsEscape,
}

// =============================================================================
// Interceptor
// =============================================================================

/// Colour registers of the VT340 in percent, for images that define none.
const SIXEL_DEFAULT_COLORS: [(u32, u32, u32); 16] = [
    (0, 0, 0),
    (20, 20, 80),
    (80, 13, 13),
    (20, 80, 20),
    (80, 20, 80),
    (20, 80, 80),
    (80, 80, 20),
    (53, 53, 53),
    (26, 26, 26),
    (33, 33, 60),
    (60, 26, 26),
    (33, 60, 33),
    (60, 33, 60),
    (33, 60, 60),
    (60, 60, 33),
    (80, 80, 80),
];

/// Largest repeat, scroll or edit count passed on to a backend.
const MAX_CSI_COUNT: u32 = 4096;

/// Whether margins START to END (1-based, 0 for the default) hold at least two
/// of SIZE rows or columns.
fn margins_valid(start: u32, end: u32, size: u32) -> bool {
    let end = if end == 0 { size } else { end.min(size) };
    start.max(1) < end
}

/// Hard upper caps on in-flight escape sequence buffers to prevent unbounded
/// memory growth / OOM on malformed or unterminated sequences.
const MAX_CSI_RAW_LEN: usize = 4096;
const MAX_OSC_PAYLOAD_LEN: usize = 16 * 1024 * 1024;
const MAX_APC_PAYLOAD_LEN: usize = 32 * 1024 * 1024;
const MAX_DCS_PAYLOAD_LEN: usize = 32 * 1024 * 1024;
const SHRINK_THRESHOLD_BYTES: usize = 64 * 1024;
const SHRINK_TARGET_BYTES: usize = 4096;

/// Scroll margins (DECSTBM, 1-based; bottom 0 is the last row) and origin mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScrollRegion {
    pub margins: Option<(u32, u32)>,
    pub origin_mode: bool,
}

/// How a sequence moves whole rows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RowShift {
    Insert(u32),
    Delete(u32),
    Up(u32),
    Down(u32),
    /// ESC M: down by one if the cursor is on the top row.
    ReverseIndex,
    /// A line feed, ESC D or ESC E: up by one if the cursor is on the bottom row.
    Index,
}

/// A screen operation that needs backend state (size, cursor, contents) and so
/// cannot be expressed as bytes by the interceptor alone.
#[derive(Debug, Clone, PartialEq)]
pub enum ScreenMark {
    /// A program deleted the Kitty images at some place.
    ImagesDeleted(KittyDeletion),
    /// An image event was sent for the cursor position.
    ImagePlaced,
    /// The images from the cursor on, or on the whole screen, were erased.
    ImagesErased { whole_screen: bool },
    /// The next sequence moves rows, and has done so at `RowsShifted`.
    RowsShifting { shift: RowShift, region: ScrollRegion },
    RowsShifted,
    /// The next sequence can show the other screen, and has done so at
    /// `ScreenSwitched`.
    ScreenSwitching,
    ScreenSwitched,
    /// The scroll margins are now these.
    MarginsChanged(ScrollRegion),
    /// CSI 22 J: move the screen contents into scrollback, leaving it blank.
    MoveScreenToScrollback { region: ScrollRegion },
    /// The shell starts to draw its prompt, or is done with it.
    PromptStart,
    PromptEnd,
    /// OSC 8 with a URI: the text that follows is linked.
    HyperlinkStart(Hyperlink),
    /// OSC 8 without a URI.
    HyperlinkEnd,
    /// The cursor and its attributes are as they were saved. Only recorded after a
    /// link.
    CursorRestored,
    /// The cursor jumped; text now goes elsewhere. Like the marks below, only
    /// recorded while links are tracked.
    CursorMoved,
    /// Cells from the cursor to the end of its row were erased or shifted.
    RowTailChanged,
    /// The whole cursor row was erased.
    RowErased,
    /// Cells from the cursor to the end of the screen were erased.
    ScreenTailErased,
    /// Rows were erased or moved in some other way.
    RowsMoved,
    /// CSI 3 J or OSC 1337;ClearScrollback: scrollback was cleared here.
    ClearScrollback,
}

pub struct OscInterceptor {
    state: ParserState,
    osc_param: u32,
    osc_payload: Vec<u8>,
    osc_overflowed: bool,
    csi_params: Vec<u32>,
    csi_intermediate: Vec<u8>,
    csi_raw: Vec<u8>,
    csi_overflowed: bool,
    apc_payload: Vec<u8>,
    dcs_payload: Vec<u8>,
    dcs_overflowed: bool,
    apc_overflowed: bool,
    passthrough: Vec<u8>,
    event_sender: Option<EventSender>,
    /// Name and version to answer XTVERSION with, if not our own.
    terminal_name: Option<String>,
    mouse_mode: MouseMode,
    kitty_keyboard_flags: KittyKeyboardFlags,
    kitty_keyboard_stack: Vec<KittyKeyboardFlags>,
    kitty_image_chunks: HashMap<(u32, u32), ChunkedImageBuilder>,
    kitty_image_meta: HashMap<(u32, u32), KittyImage>,
    kitty_image_chunk_times: HashMap<(u32, u32), std::time::Instant>,
    active_kitty_chunk_id: Option<(u32, u32)>,
    image_limits: ImageLimits,
    /// DEC Mode 2026 (Synchronized Output): true between `?2026h` and `?2026l`.
    sync_output: bool,
    sync_output_since: Option<std::time::Instant>,
    /// DEC Mode 25 (DECTCEM): cursor visibility (default true).
    cursor_visible: bool,
    /// Cursor shape set via DECSCUSR (`CSI Ps SP q`) or OSC 22.
    cursor_shape: CursorShape,
    /// DEC Mode 1004: focus reporting (`\e[I` / `\e[O`).
    focus_events: bool,
    /// DEC Mode 2031: the program is told when the theme becomes dark or light.
    color_scheme_reports: bool,
    /// DEC Mode 2004: bracketed paste (`\e[200~` / `\e[201~`).
    bracketed_paste: bool,
    /// DEC Mode 1 (DECCKM): application cursor keys (`\eOA` vs `\e[A`).
    application_cursor_keys: bool,
    /// Set when stateful parser completes an OSC 1337 ClearScrollback (even split across chunks).
    clear_scrollback_seen: bool,
    /// OSC 4 changed a palette color.
    palette_changed: bool,
    /// Marks with their byte offset in the output of the current `process` call.
    screen_marks: Vec<(usize, ScreenMark)>,
    /// An image was shown, so erased screen parts have to be marked.
    track_images: bool,
    /// There was a link.
    seen_links: bool,
    /// The shell marks its prompts, so that something follows their rows.
    track_prompts: bool,
    /// The prompt being printed is not where a command starts.
    in_secondary_prompt: bool,
    /// The end of the main prompt is still to come.
    in_main_prompt: bool,
    /// Notifications (OSC 99) of which more is to come, oldest first.
    kitty_notifications: Vec<KittyNotification>,
    /// Kitty image IDs that can be displayed again, and whether they are from here.
    kitty_ids: HashMap<u32, bool>,
    /// The id of the newest image with each number that a program gave (I=).
    kitty_numbers: HashMap<u32, u32>,
    /// How many images got an id here, as they came with a number only.
    kitty_ids_given: u32,
    /// Record the marks that can invalidate links.
    track_links: bool,
    alt_screen: bool,
    scroll_region: ScrollRegion,
    /// DECLRMM (mode 69): `CSI s` sets left and right margins.
    left_right_margins: bool,
    /// IRM (`CSI 4 h`): text shifts the rest of the row to the right.
    insert_mode: bool,
    /// It was on at some time since `take_insert_mode_used`.
    insert_mode_used: bool,
    /// Rows and columns, to keep cursor moves and margins on the screen.
    screen_size: (u32, u32),
    /// Kitty keyboard flags and stack of the screen that is not active.
    other_screen_keyboard: (KittyKeyboardFlags, Vec<KittyKeyboardFlags>),
    /// Active OSC 7501 Program Status reports in oldest-to-newest update order
    /// (matches Emacs `vtermrs--program-status-map` eviction & reattach order).
    program_statuses: Vec<(Option<String>, ProgramStatus)>,
    /// True while discarding continuation chunks of a Kitty transfer rejected by the
    /// MAX_INFLIGHT_KITTY_CHUNKS cap so `m=1`/`m=0` continuations without `i=` are dropped.
    kitty_chunk_discarding_id: Option<(u32, u32)>,
    /// Remaining UTF-8 continuation bytes while discarding an overflowed OSC/APC/DCS payload
    /// so UTF-8 bytes containing 0x9C (e.g. Korean '한' = ED 95 9C) never trigger C1 ST.
    overflow_utf8_cont: u8,
}

impl Default for OscInterceptor {
    fn default() -> Self {
        Self::new()
    }
}

/// The name of the machine that this runs on.
fn host_name() -> Option<String> {
    #[cfg(unix)]
    {
        let mut name = [0u8; 256];
        // SAFETY: the buffer is as long as the call is told.
        if unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } != 0 {
            return None;
        }
        let len = name.iter().position(|&byte| byte == 0)?;
        String::from_utf8(name[..len].to_vec()).ok()
    }
    #[cfg(not(unix))]
    std::env::var("COMPUTERNAME").ok()
}

/// Whether HOST, with its domain or without, is the machine that this runs on.
fn is_this_host(host: &str) -> bool {
    let short = |name: &str| name.split('.').next().unwrap_or_default().to_ascii_lowercase();
    host.is_empty()
        || host == "localhost"
        || host_name().is_some_and(|name| short(&name) == short(host))
}

impl OscInterceptor {
    pub fn new() -> Self {
        Self::with_limits(ImageLimits::default())
    }

    pub fn with_limits(limits: ImageLimits) -> Self {
        Self {
            state: ParserState::Ground,
            osc_param: 0,
            osc_payload: Vec::with_capacity(65536),
            osc_overflowed: false,
            csi_params: Vec::with_capacity(16),
            csi_intermediate: Vec::with_capacity(4),
            csi_raw: Vec::with_capacity(32),
            csi_overflowed: false,
            apc_payload: Vec::with_capacity(65536),
            dcs_payload: Vec::with_capacity(65536),
            dcs_overflowed: false,
            apc_overflowed: false,
            passthrough: Vec::with_capacity(8192),
            event_sender: None,
            terminal_name: None,
            mouse_mode: MouseMode::default(),
            kitty_keyboard_flags: KittyKeyboardFlags::default(),
            kitty_keyboard_stack: Vec::new(),
            kitty_image_chunks: HashMap::new(),
            kitty_image_meta: HashMap::new(),
            kitty_image_chunk_times: HashMap::new(),
            active_kitty_chunk_id: None,
            image_limits: limits,
            sync_output: false,
            sync_output_since: None,
            cursor_visible: true,
            cursor_shape: CursorShape::Default,
            focus_events: false,
            color_scheme_reports: false,
            bracketed_paste: false,
            application_cursor_keys: false,
            clear_scrollback_seen: false,
            screen_marks: Vec::new(),
            track_images: false,
            track_prompts: false,
            seen_links: false,
            in_secondary_prompt: false,
            in_main_prompt: false,
            palette_changed: false,
            kitty_notifications: Vec::new(),
            kitty_ids: Default::default(),
            kitty_numbers: Default::default(),
            kitty_ids_given: 0,
            track_links: false,
            alt_screen: false,
            scroll_region: ScrollRegion::default(),
            left_right_margins: false,
            insert_mode: false,
            insert_mode_used: false,
            screen_size: (MAX_CSI_COUNT, MAX_CSI_COUNT),
            other_screen_keyboard: Default::default(),
            program_statuses: Vec::new(),
            kitty_chunk_discarding_id: None,
            overflow_utf8_cont: 0,
        }
    }

    /// Returns true when the stateful escape-sequence parser is in `ParserState::Ground`.
    pub fn is_in_ground(&self) -> bool {
        self.state == ParserState::Ground
    }

    /// Returns true when the stateful parser saw `ESC` (`0x1B`) at the end of the previous chunk.
    pub fn is_in_escape(&self) -> bool {
        self.state == ParserState::Escape
    }

    /// Returns true when the stateful parser is currently inside an incomplete CSI sequence.
    pub fn is_in_csi(&self) -> bool {
        matches!(
            self.state,
            ParserState::CsiEntry | ParserState::CsiParam | ParserState::CsiIntermediate
        )
    }

    #[inline]
    fn update_overflow_utf8(&mut self, byte: u8) {
        if self.overflow_utf8_cont > 0 && (0x80..=0xBF).contains(&byte) {
            self.overflow_utf8_cont -= 1;
        } else if (0xC2..=0xDF).contains(&byte) {
            self.overflow_utf8_cont = 1;
        } else if (0xE0..=0xEF).contains(&byte) {
            self.overflow_utf8_cont = 2;
        } else if (0xF0..=0xF4).contains(&byte) {
            self.overflow_utf8_cont = 3;
        } else {
            self.overflow_utf8_cont = 0;
        }
    }

    const SYNC_OUTPUT_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(160);

    /// Returns true while DEC Mode 2026 (Synchronized Output) is active and within
    /// the 160ms safety timeout (exceeding Alacritty's 150ms expiry so final output
    /// is never dropped while still preventing hung apps from freezing rendering).
    pub fn is_sync_output_active(&self) -> bool {
        if !self.sync_output {
            return false;
        }
        match self.sync_output_since {
            Some(since) => since.elapsed() < Self::SYNC_OUTPUT_TIMEOUT,
            None => false,
        }
    }

    pub fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    pub fn set_image_limits(&mut self, limits: ImageLimits) {
        self.image_limits = limits;
    }

    pub fn image_limits(&self) -> &ImageLimits {
        &self.image_limits
    }

    pub fn set_event_sender(&mut self, sender: EventSender) {
        self.event_sender = Some(sender);
    }

    /// Answer programs that ask for the name of the terminal with NAME.
    pub fn set_terminal_name(&mut self, name: &str) {
        self.terminal_name =
            (!name.is_empty() && !name.contains(|c: char| c.is_control())).then(|| name.to_string());
    }

    /// Release the cloned `EventSender` so finished sessions do not keep the
    /// bounded `EventChannel` allocation alive in memory (R15-H01).
    pub fn clear_event_sender(&mut self) {
        self.event_sender = None;
    }

    /// Drop in-progress image upload builders and parser scratch buffers on
    /// session finish so unfinished Kitty chunks delete their TempFiles via
    /// `ChunkedImageBuilder::drop()`, while preserving protocol mode flags for
    /// final screen resync (R17-H02).
    pub fn clear_transient_resources(&mut self) {
        self.kitty_image_chunks.clear();
        self.kitty_image_chunks.shrink_to_fit();
        self.kitty_image_meta.clear();
        self.kitty_image_meta.shrink_to_fit();
        self.kitty_image_chunk_times.clear();
        self.kitty_image_chunk_times.shrink_to_fit();
        self.active_kitty_chunk_id = None;
        self.kitty_chunk_discarding_id = None;
        self.osc_payload.clear();
        self.osc_payload.shrink_to_fit();
        self.apc_payload.clear();
        self.apc_payload.shrink_to_fit();
        self.dcs_payload.clear();
        self.dcs_payload.shrink_to_fit();
        self.passthrough.clear();
        self.passthrough.shrink_to_fit();
    }

    pub fn mouse_mode(&self) -> &MouseMode {
        &self.mouse_mode
    }

    pub fn color_scheme_reports(&self) -> bool {
        self.color_scheme_reports
    }

    pub fn kitty_keyboard_flags(&self) -> &KittyKeyboardFlags {
        &self.kitty_keyboard_flags
    }

    pub fn process(&mut self, input: &[u8]) -> Vec<u8> {
        // SIMD fast path: pure plain-text chunk with no ESC byte while in Ground state.
        if self.state == ParserState::Ground && memchr::memchr(0x1B, input).is_none() {
            return input.to_vec();
        }

        self.passthrough.clear();
        self.screen_marks.clear();
        self.passthrough.reserve(input.len());

        let mut i = 0;
        let len = input.len();
        while i < len {
            if self.state == ParserState::Ground {
                match memchr::memchr(0x1B, &input[i..]) {
                    Some(offset) => {
                        if offset > 0 {
                            self.passthrough.extend_from_slice(&input[i..i + offset]);
                        }
                        self.state = ParserState::Escape;
                        i += offset + 1;
                    }
                    None => {
                        self.passthrough.extend_from_slice(&input[i..]);
                        break;
                    }
                }
            } else {
                self.process_byte(input[i]);
                i += 1;
            }
        }

        // Do NOT flush Escape / EscapeIntermediate at chunk boundaries:
        // PTY reads split at arbitrary byte offsets, so ESC at the end of a
        // chunk must remain in ParserState::Escape for the next chunk.
        std::mem::take(&mut self.passthrough)
    }

    fn process_byte(&mut self, byte: u8) {
        match self.state {
            ParserState::Ground => self.handle_ground(byte),
            ParserState::Escape => self.handle_escape(byte),
            ParserState::EscapeIntermediate => self.handle_escape_intermediate(byte),
            ParserState::CsiEntry => self.handle_csi_entry(byte),
            ParserState::CsiParam => self.handle_csi_param(byte),
            ParserState::CsiIntermediate => self.handle_csi_intermediate(byte),
            ParserState::OscStart => self.handle_osc_start(byte),
            ParserState::OscParam => self.handle_osc_param(byte),
            ParserState::OscPayload => self.handle_osc_payload(byte),
            ParserState::OscEscape => self.handle_osc_escape(byte),
            ParserState::ApcStart => self.handle_apc_start(byte),
            ParserState::ApcPayload => self.handle_apc_payload(byte),
            ParserState::ApcEscape => self.handle_apc_escape(byte),
            ParserState::DcsEntry => self.handle_dcs_entry(byte),
            ParserState::DcsParam => self.handle_dcs_param(byte),
            ParserState::DcsPayload => self.handle_dcs_payload(byte),
            ParserState::DcsEscape => self.handle_dcs_escape(byte),
        }
    }

    fn handle_ground(&mut self, byte: u8) {
        if byte == 0x1B {
            self.state = ParserState::Escape;
        } else {
            self.passthrough.push(byte);
        }
    }

    fn handle_escape(&mut self, byte: u8) {
        match byte {
            b']' => {
                self.state = ParserState::OscStart;
                self.osc_param = 0;
                self.osc_payload.clear();
            }
            b'[' => {
                self.state = ParserState::CsiEntry;
                self.csi_params.clear();
                self.csi_intermediate.clear();
                self.csi_raw.clear();
                self.csi_overflowed = false;
            }
            b'_' => {
                self.state = ParserState::ApcStart;
                self.apc_payload.clear();
            }
            b'P' => {
                self.state = ParserState::DcsEntry;
                self.dcs_payload.clear();
            }
            b'c' => {
                // RIS (Full Terminal Reset): restore cursor visibility, clear mouse & sync_output
                self.reset_terminal_modes();
                if std::mem::take(&mut self.palette_changed) {
                    self.reset_palette();
                }
                self.alt_screen = false;
                self.passthrough.push(0x1B);
                self.passthrough.push(byte);
                self.mark_margins();
                self.mark_for_links(ScreenMark::RowsMoved);
                if self.follows_rows() {
                    self.screen_marks.push((
                        self.passthrough.len(),
                        ScreenMark::ImagesErased { whole_screen: true },
                    ));
                }
                self.state = ParserState::Ground;
            }
            0x1B => {
                // Consecutive ESC: emit previous ESC and remain in Escape state so a
                // following OSC/CSI/APC/DCS introducer is still intercepted.
                self.passthrough.push(0x1B);
            }
            0x20..=0x2F => {
                self.passthrough.push(0x1B);
                self.passthrough.push(byte);
                self.state = ParserState::EscapeIntermediate;
            }
            _ => {
                let shift = match byte {
                    b'M' => Some(RowShift::ReverseIndex),
                    b'D' | b'E' => Some(RowShift::Index),
                    _ => None,
                }
                .filter(|_| self.follows_rows());
                if let Some(shift) = shift {
                    self.mark_row_shift(shift);
                }
                self.passthrough.push(0x1B);
                self.passthrough.push(byte);
                if shift.is_some() {
                    self.screen_marks
                        .push((self.passthrough.len(), ScreenMark::RowsShifted));
                }
                if byte == b'8' {
                    self.mark_cursor_restored();
                }
                match byte {
                    b'8' | b'D' | b'E' => self.mark_for_links(ScreenMark::CursorMoved),
                    b'M' => self.mark_for_links(ScreenMark::RowsMoved),
                    _ => {}
                }
                self.state = ParserState::Ground;
            }
        }
    }

    /// Returns true if the interceptor is currently inside an incomplete OSC sequence.
    pub fn is_in_osc(&self) -> bool {
        matches!(
            self.state,
            ParserState::OscStart
                | ParserState::OscParam
                | ParserState::OscPayload
                | ParserState::OscEscape
        )
    }

    pub fn is_in_osc_escape(&self) -> bool {
        matches!(self.state, ParserState::OscEscape)
    }

    fn handle_escape_intermediate(&mut self, byte: u8) {
        if byte == 0x1B {
            self.state = ParserState::Escape;
        } else if (0x20..=0x2F).contains(&byte) {
            self.passthrough.push(byte);
        } else {
            let decaln = byte == b'8' && self.passthrough.last() == Some(&b'#');
            self.passthrough.push(byte);
            if decaln {
                // DECALN homes the cursor; some backends keep a pending wrap.
                self.passthrough.extend_from_slice(b"\x1b[H");
                self.mark_for_links(ScreenMark::RowsMoved);
            }
            self.state = ParserState::Ground;
        }
    }

    fn handle_csi_entry(&mut self, byte: u8) {
        match byte {
            b'0'..=b'9' => {
                self.csi_raw.push(byte);
                self.csi_params.push((byte - b'0') as u32);
                self.state = ParserState::CsiParam;
            }
            b';' | b':' => {
                self.csi_raw.push(byte);
                // Leading separator means omitted first param (0) followed by a new param slot (0)
                // so e.g. `CSI ;3J` parses as `[0, 3]` rather than `[3]`.
                self.csi_params.push(0);
                self.csi_params.push(0);
                self.state = ParserState::CsiParam;
            }
            b'<' | b'=' | b'>' | b'?' => {
                self.csi_raw.push(byte);
                self.csi_intermediate.push(byte);
                self.state = ParserState::CsiParam;
            }
            0x20..=0x2F => {
                self.csi_raw.push(byte);
                self.csi_intermediate.push(byte);
                self.state = ParserState::CsiIntermediate;
            }
            0x40..=0x7E => {
                self.handle_csi_complete(byte);
                self.state = ParserState::Ground;
            }
            0x1B => {
                // Aborted CSI followed immediately by ESC: flush partial CSI and enter Escape.
                self.passthrough.push(0x1B);
                self.passthrough.push(b'[');
                self.passthrough.extend_from_slice(&self.csi_raw);
                self.csi_raw.clear();
                self.csi_params.clear();
                self.csi_intermediate.clear();
                self.state = ParserState::Escape;
            }
            _ => {
                self.pass_through_csi(byte);
                self.state = ParserState::Ground;
            }
        }
    }

    fn handle_csi_param(&mut self, byte: u8) {
        if self.csi_overflowed {
            match byte {
                0x40..=0x7E | 0x18 | 0x1A => {
                    self.csi_overflowed = false;
                    self.state = ParserState::Ground;
                }
                0x1B => {
                    self.csi_overflowed = false;
                    self.state = ParserState::Escape;
                }
                0x20..=0x2F => {
                    self.state = ParserState::CsiIntermediate;
                }
                _ => {}
            }
            return;
        }
        if self.csi_raw.len() >= MAX_CSI_RAW_LEN {
            self.csi_raw.clear();
            self.csi_raw.shrink_to(256);
            self.csi_params.clear();
            self.csi_intermediate.clear();
            self.csi_overflowed = true;
            // Re-dispatch the current byte in overflowed mode so 0x1B / final byte / CAN/SUB
            // is never dropped or leaked as visible text.
            self.handle_csi_param(byte);
            return;
        }
        match byte {
            b'0'..=b'9' => {
                self.csi_raw.push(byte);
                if let Some(last) = self.csi_params.last_mut() {
                    *last = last.saturating_mul(10).saturating_add((byte - b'0') as u32);
                } else {
                    self.csi_params.push((byte - b'0') as u32);
                }
            }
            b';' | b':' => {
                self.csi_raw.push(byte);
                if self.csi_params.is_empty() {
                    self.csi_params.push(0);
                }
                self.csi_params.push(0);
            }
            0x20..=0x2F => {
                self.csi_raw.push(byte);
                self.csi_intermediate.push(byte);
                self.state = ParserState::CsiIntermediate;
            }
            0x40..=0x7E => {
                self.handle_csi_complete(byte);
                self.state = ParserState::Ground;
            }
            0x1B => {
                self.passthrough.push(0x1B);
                self.passthrough.push(b'[');
                self.passthrough.extend_from_slice(&self.csi_raw);
                self.csi_raw.clear();
                self.csi_params.clear();
                self.csi_intermediate.clear();
                self.state = ParserState::Escape;
            }
            _ => {
                self.pass_through_csi(byte);
                self.state = ParserState::Ground;
            }
        }
    }

    fn handle_csi_intermediate(&mut self, byte: u8) {
        if self.csi_overflowed {
            match byte {
                0x40..=0x7E | 0x18 | 0x1A => {
                    self.csi_overflowed = false;
                    self.state = ParserState::Ground;
                }
                0x1B => {
                    self.csi_overflowed = false;
                    self.state = ParserState::Escape;
                }
                _ => {}
            }
            return;
        }
        if byte == 0x1B {
            self.passthrough.push(0x1B);
            self.passthrough.push(b'[');
            self.passthrough.extend_from_slice(&self.csi_raw);
            self.csi_raw.clear();
            self.csi_params.clear();
            self.csi_intermediate.clear();
            self.state = ParserState::Escape;
        } else if (0x20..=0x2F).contains(&byte) {
            if self.csi_raw.len() >= MAX_CSI_RAW_LEN {
                self.csi_raw.clear();
                self.csi_raw.shrink_to(256);
                self.csi_params.clear();
                self.csi_intermediate.clear();
                self.csi_overflowed = true;
            } else {
                self.csi_raw.push(byte);
                self.csi_intermediate.push(byte);
            }
        } else if (0x40..=0x7E).contains(&byte) {
            self.handle_csi_complete(byte);
            self.state = ParserState::Ground;
        } else {
            self.pass_through_csi(byte);
            self.state = ParserState::Ground;
        }
    }

    fn handle_csi_complete(&mut self, final_byte: u8) {
        let intercepted = self.try_intercept_csi(final_byte);
        if !intercepted {
            self.pass_through_csi(final_byte);
        }
    }

    fn try_intercept_csi(&mut self, final_byte: u8) -> bool {
        match (final_byte, self.csi_intermediate.as_slice()) {
            // DEC private modes: CSI ? Ps h/l (mouse modes, etc.)
            (b'h' | b'l', b"?") => {
                let enable = final_byte == b'h';
                let modes: Vec<u32> = self.csi_params.clone();
                for mode in modes {
                    if let Ok(mode_u16) = u16::try_from(mode) {
                        self.handle_dec_mode(mode_u16, enable);
                    }
                }
                false
            }
            // Kitty keyboard protocol:
            // CSI ? u → Query current flags
            (b'u', b"?") => {
                self.handle_kitty_keyboard_query();
                true
            }
            // CSI > flags ; mode u → Push keyboard mode with flags
            (b'u', b">") => {
                self.handle_kitty_keyboard_push();
                true
            }
            // CSI = flags ; mode u → Set/update current flags without pushing
            (b'u', b"=") => {
                self.handle_kitty_keyboard_set();
                true
            }
            // CSI < count u → Pop keyboard mode (count times)
            (b'u', b"<") => {
                self.handle_kitty_keyboard_pop();
                true
            }
            // DECSCUSR - Set cursor style (CSI Ps SP q)
            (b'q', b" ") => {
                let ps = self.csi_params.first().copied().unwrap_or(0);
                let shape = match ps {
                    0 => CursorShape::Default,
                    1 | 2 => CursorShape::Block,
                    3 | 4 => CursorShape::Underline,
                    5 | 6 => CursorShape::Bar,
                    _ => CursorShape::Default,
                };
                self.cursor_shape = shape;
                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::CursorShapeChanged(shape));
                }
                false
            }
            // CSI 3 J - Erase saved scrollback lines (xterm / `clear` command)
            (b'J', b"") if self.csi_params.first() == Some(&3) => {
                self.clear_scrollback_seen = true;
                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::ScrollbackClear);
                }
                false
            }
            // DECSTBM - remember the margins; CSI 22 J has to lift them
            (b'r', b"") => {
                let param = |i: usize| self.csi_params.get(i).copied().unwrap_or(0);
                let (top, bottom) = (param(0), param(1));
                // Terminals ignore an empty region; libvterm-rs aborts on it.
                if !margins_valid(top, bottom, self.screen_size.0) {
                    return true;
                }
                self.scroll_region.margins =
                    (top > 1 || bottom > 0).then_some((top.max(1), bottom));
                self.pass_through_csi(b'r');
                // Not every backend moves the cursor home outside origin mode.
                self.passthrough.extend_from_slice(b"\x1b[H");
                self.mark_margins();
                self.mark_for_links(ScreenMark::CursorMoved);
                true
            }
            // IRM - insert mode
            (b'h' | b'l', b"") if self.csi_params.contains(&4) => {
                self.insert_mode = final_byte == b'h';
                self.insert_mode_used |= self.insert_mode;
                false
            }
            // DECSLRM - left and right margins, only in mode 69
            (b's', b"") if self.left_right_margins && !self.csi_params.is_empty() => {
                let param = |i: usize| self.csi_params.get(i).copied().unwrap_or(0);
                !margins_valid(param(0), param(1), self.screen_size.1)
            }
            // CSI 22 J - Move screen to scrollback (kitty extension)
            (b'J', b"") if self.csi_params.first() == Some(&22) => {
                self.handle_move_screen_to_scrollback();
                true
            }
            // XTVERSION (CSI > q / CSI > 0 q) → reply `DCS > | emacs-vtermrs <ver> ST`
            (b'q', b">")
                if self.csi_params.is_empty() || self.csi_params.as_slice() == [0] =>
            {
                if let Some(ref sender) = self.event_sender {
                    let own = concat!("emacs-vtermrs ", env!("CARGO_PKG_VERSION"));
                    let name = self.terminal_name.as_deref().unwrap_or(own);
                    sender.send(TermEvent::TerminalReply(format!("\x1bP>|{name}\x1b\\")));
                }
                true
            }
            // Whether the theme is dark or light, see `color_scheme_report`.
            (b'n', b"?") if self.csi_params.as_slice() == [996] => {
                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::ColorSchemeQuery);
                }
                true
            }
            // DECRQM - Request DEC Private Mode (CSI ? Pm $ p)
            (b'p', b"?$") => {
                if let Some(&mode) = self.csi_params.first() {
                    let status = match mode {
                        1 => if self.application_cursor_keys { 1 } else { 2 },
                        25 => if self.cursor_visible { 1 } else { 2 },
                        1000 => if self.mouse_mode.basic { 1 } else { 2 },
                        1002 => if self.mouse_mode.button_event { 1 } else { 2 },
                        1003 => if self.mouse_mode.any_event { 1 } else { 2 },
                        1004 => if self.focus_events { 1 } else { 2 },
                        1005 => if self.mouse_mode.utf8 { 1 } else { 2 },
                        1006 => if self.mouse_mode.sgr { 1 } else { 2 },
                        1015 => if self.mouse_mode.urxvt { 1 } else { 2 },
                        1016 => if self.mouse_mode.pixel { 1 } else { 2 },
                        2004 => if self.bracketed_paste { 1 } else { 2 },
                        2026 => if self.is_sync_output_active() { 1 } else { 2 },
                        2031 => if self.color_scheme_reports { 1 } else { 2 },
                        _ => 0, // unrecognized
                    };
                    if status != 0 {
                        if let Some(ref sender) = self.event_sender {
                            sender.send(TermEvent::TerminalReply(format!(
                                "\x1b[?{};{}$y",
                                mode, status
                            )));
                        }
                        return true;
                    }
                }
                false
            }
            // DECSTR - Soft Terminal Reset (CSI ! p)
            (b'p', b"!") => {
                self.reset_terminal_modes();
                self.pass_through_csi(final_byte);
                self.mark_margins();
                // Alacritty ignores DECSTR and would stay in insert mode.
                self.passthrough.extend_from_slice(b"\x1b[4l");
                true
            }
            // CSI 14/16/18 t - XTWINOPS Report the size of the text area or of a cell.
            // Backends do not know the pixels, and some do not answer at all.
            (b't', b"") if matches!(self.csi_params.as_slice(), [14 | 16 | 18]) => {
                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::WindowSizeQuery(self.csi_params[0] as u16));
                }
                true
            }
            // CSI # P / CSI # Q - save and restore the colors
            (b'P' | b'Q', b"#") => {
                if let Some(ref sender) = self.event_sender {
                    sender.send(if final_byte == b'P' {
                        TermEvent::ColorStackPush(Vec::new())
                    } else {
                        TermEvent::ColorStackPop(None)
                    });
                }
                true
            }
            // CSI n + T - Unscroll (restore lines from scrollback)
            (b'T', b"+") => {
                self.handle_unscroll();
                true
            }
            // Clamp huge counts and positions before forwarding to backends to prevent
            // multi-second CPU freezes (e.g., wezterm spinning 14s on CSI 999999999 b),
            // overflows, and a cursor beyond the last column.
            (
                b'b' | b'S' | b'T' | b'L' | b'M' | b'I' | b'Z' | b'X' | b'@' | b'P' | b'A' | b'B'
                | b'C' | b'D' | b'E' | b'F' | b'G' | b'H' | b'`' | b'a' | b'd' | b'e' | b'f',
                b"",
            ) if self
                .csi_params
                .iter()
                .enumerate()
                .any(|(idx, &p)| p > self.max_csi_param(final_byte, idx)) =>
            {
                let mut clamped = Vec::with_capacity(16);
                for (idx, &p) in self.csi_params.iter().enumerate() {
                    if idx > 0 {
                        clamped.push(b';');
                    }
                    let v = p.min(self.max_csi_param(final_byte, idx));
                    clamped.extend_from_slice(v.to_string().as_bytes());
                }
                self.csi_raw = clamped;
                false
            }
            _ => false,
        }
    }

    /// The largest useful value of parameter IDX of the CSI ending in FINAL_BYTE.
    fn max_csi_param(&self, final_byte: u8, idx: usize) -> u32 {
        let (rows, cols) = self.screen_size;
        match final_byte {
            b'A' | b'B' | b'E' | b'F' | b'd' | b'e' => rows,
            b'H' | b'f' if idx == 0 => rows,
            b'C' | b'D' | b'G' | b'`' | b'a' | b'H' | b'f' => cols,
            _ => MAX_CSI_COUNT,
        }
    }

    pub fn tracks_images(&self) -> bool {
        self.track_images
    }

    pub fn take_insert_mode_used(&mut self) -> bool {
        std::mem::replace(&mut self.insert_mode_used, self.insert_mode)
    }

    pub fn set_screen_size(&mut self, rows: u16, cols: u16) {
        self.screen_size = (rows.max(1).into(), cols.max(1).into());
    }

    fn handle_move_screen_to_scrollback(&mut self) {
        self.screen_marks
            .push((
                self.passthrough.len(),
                ScreenMark::MoveScreenToScrollback {
                    region: self.scroll_region,
                },
            ));
        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::MoveScreenToScrollback);
        }
    }

    fn reset_terminal_modes(&mut self) {
        if !self.cursor_visible {
            self.cursor_visible = true;
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::CursorVisibilityChanged(true));
            }
        }
        if self.cursor_shape != CursorShape::Default {
            self.cursor_shape = CursorShape::Default;
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::CursorShapeChanged(CursorShape::Default));
            }
        }
        self.color_scheme_reports = false;
        if self.focus_events {
            self.focus_events = false;
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::FocusEventsChanged(false));
            }
        }
        if self.bracketed_paste {
            self.bracketed_paste = false;
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::BracketedPasteChanged(false));
            }
        }
        if self.application_cursor_keys {
            self.application_cursor_keys = false;
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::ApplicationCursorKeysChanged(false));
            }
        }
        let active_mouse_modes: [(bool, u16); 7] = [
            (self.mouse_mode.basic, 1000),
            (self.mouse_mode.button_event, 1002),
            (self.mouse_mode.any_event, 1003),
            (self.mouse_mode.utf8, 1005),
            (self.mouse_mode.sgr, 1006),
            (self.mouse_mode.urxvt, 1015),
            (self.mouse_mode.pixel, 1016),
        ];
        self.mouse_mode = MouseMode::default();
        if let Some(ref sender) = self.event_sender {
            for (was_enabled, mode) in active_mouse_modes {
                if was_enabled {
                    sender.send(TermEvent::MouseModeChanged {
                        mode,
                        enabled: false,
                    });
                }
            }
        }
        self.kitty_image_chunks.clear();
        self.kitty_image_meta.clear();
        self.kitty_image_chunk_times.clear();
        self.active_kitty_chunk_id = None;
        self.kitty_chunk_discarding_id = None;
        self.sync_output = false;
        self.other_screen_keyboard = Default::default();
        self.scroll_region = ScrollRegion::default();
        self.left_right_margins = false;
        self.insert_mode = false;
        if self.kitty_keyboard_flags.to_bits() != 0 || !self.kitty_keyboard_stack.is_empty() {
            self.kitty_keyboard_flags = KittyKeyboardFlags::default();
            self.kitty_keyboard_stack.clear();
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::KittyKeyboardPop(
                    self.kitty_keyboard_flags.clone(),
                ));
            }
        }
    }

    /// The main and alternate screens keep independent Kitty keyboard state, so
    /// a program that dies on the alternate screen leaves the shell unaffected.
    fn switch_keyboard_screen(&mut self, alt_screen: bool) {
        if self.alt_screen == alt_screen {
            return;
        }
        self.alt_screen = alt_screen;
        let previous = self.kitty_keyboard_flags.to_bits();
        std::mem::swap(
            &mut self.kitty_keyboard_flags,
            &mut self.other_screen_keyboard.0,
        );
        std::mem::swap(
            &mut self.kitty_keyboard_stack,
            &mut self.other_screen_keyboard.1,
        );
        if self.kitty_keyboard_flags.to_bits() != previous {
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::KittyKeyboardPush(
                    self.kitty_keyboard_flags.clone(),
                ));
            }
        }
    }

    fn handle_unscroll(&mut self) {
        let lines = self
            .csi_params
            .first()
            .copied()
            .filter(|&n| n > 0)
            .unwrap_or(1)
            .min(u16::MAX as u32) as u16;
        // Scroll the screen down.  The new top lines stay blank: backends cannot
        // take lines back out of the scrollback.
        self.passthrough
            .extend_from_slice(format!("\x1b[{}T", lines.min(4096)).as_bytes());
        self.mark_for_links(ScreenMark::RowsMoved);
        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::Unscroll(lines));
        }
    }

    fn handle_dec_mode(&mut self, mode: u16, enable: bool) {
        match mode {
            6 => self.scroll_region.origin_mode = enable,
            69 => self.left_right_margins = enable,
            1000 => self.mouse_mode.basic = enable,
            1002 => self.mouse_mode.button_event = enable,
            1003 => self.mouse_mode.any_event = enable,
            1005 => self.mouse_mode.utf8 = enable,
            1006 => self.mouse_mode.sgr = enable,
            1015 => self.mouse_mode.urxvt = enable,
            1016 => self.mouse_mode.pixel = enable,
            25 => {
                if self.cursor_visible != enable {
                    self.cursor_visible = enable;
                    if let Some(ref sender) = self.event_sender {
                        sender.send(TermEvent::CursorVisibilityChanged(enable));
                    }
                }
                return;
            }
            1 => {
                // DECCKM: Application Cursor Keys mode (?1h / ?1l)
                if self.application_cursor_keys != enable {
                    self.application_cursor_keys = enable;
                    if let Some(ref sender) = self.event_sender {
                        sender.send(TermEvent::ApplicationCursorKeysChanged(enable));
                    }
                }
                return;
            }
            47 | 1047 | 1049 => {
                // Leaving alternate screen without explicit ?25h (e.g. crashed/killed TUI)
                // must restore cursor visibility so Emacs point tracking is never stuck.
                if !enable && !self.cursor_visible {
                    self.cursor_visible = true;
                    if let Some(ref sender) = self.event_sender {
                        sender.send(TermEvent::CursorVisibilityChanged(true));
                    }
                }
                self.switch_keyboard_screen(enable);
                return;
            }
            1004 => {
                if self.focus_events != enable {
                    self.focus_events = enable;
                    if let Some(ref sender) = self.event_sender {
                        sender.send(TermEvent::FocusEventsChanged(enable));
                    }
                }
                return;
            }
            2004 => {
                if self.bracketed_paste != enable {
                    self.bracketed_paste = enable;
                    if let Some(ref sender) = self.event_sender {
                        sender.send(TermEvent::BracketedPasteChanged(enable));
                    }
                }
                return;
            }
            2031 => {
                self.color_scheme_reports = enable;
                return;
            }
            2026 => {
                // Keep original sync_output_since while unexpired so repeated ?2026h
                // cannot postpone the shared SYNC_OUTPUT_TIMEOUT; only start a fresh
                // window once the previous sync window has actually expired.
                if enable {
                    let expired = self
                        .sync_output_since
                        .is_some_and(|t| t.elapsed() >= Self::SYNC_OUTPUT_TIMEOUT);
                    if !self.sync_output || expired {
                        self.sync_output = true;
                        self.sync_output_since = Some(std::time::Instant::now());
                    }
                } else {
                    self.sync_output = false;
                    self.sync_output_since = None;
                }
                return;
            }
            _ => return,
        }

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::MouseModeChanged {
                mode,
                enabled: enable,
            });
        }
    }

    fn handle_kitty_keyboard_query(&mut self) {
        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::KittyKeyboardQuery(
                self.kitty_keyboard_flags.to_bits(),
            ));
        }
    }

    fn apply_kitty_keyboard_mode(&mut self, flags: u32, mode: u32) {
        let new_flags = KittyKeyboardFlags::from_bits(flags);
        match mode {
            1 => self.kitty_keyboard_flags = new_flags,
            2 => {
                if new_flags.disambiguate_escape_codes {
                    self.kitty_keyboard_flags.disambiguate_escape_codes = true;
                }
                if new_flags.report_event_types {
                    self.kitty_keyboard_flags.report_event_types = true;
                }
                if new_flags.report_alternate_keys {
                    self.kitty_keyboard_flags.report_alternate_keys = true;
                }
                if new_flags.report_all_keys_as_escape_codes {
                    self.kitty_keyboard_flags.report_all_keys_as_escape_codes = true;
                }
                if new_flags.report_associated_text {
                    self.kitty_keyboard_flags.report_associated_text = true;
                }
            }
            3 => {
                // Per Kitty keyboard protocol spec, mode 3 resets (clears) the
                // bits that are SET in `flags` (current &= !new_flags).
                if new_flags.disambiguate_escape_codes {
                    self.kitty_keyboard_flags.disambiguate_escape_codes = false;
                }
                if new_flags.report_event_types {
                    self.kitty_keyboard_flags.report_event_types = false;
                }
                if new_flags.report_alternate_keys {
                    self.kitty_keyboard_flags.report_alternate_keys = false;
                }
                if new_flags.report_all_keys_as_escape_codes {
                    self.kitty_keyboard_flags.report_all_keys_as_escape_codes = false;
                }
                if new_flags.report_associated_text {
                    self.kitty_keyboard_flags.report_associated_text = false;
                }
            }
            _ => {}
        }
    }

    fn handle_kitty_keyboard_set(&mut self) {
        let flags = self.csi_params.first().copied().unwrap_or(0);
        let mode = self.csi_params.get(1).copied().unwrap_or(1);
        self.apply_kitty_keyboard_mode(flags, mode);

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::KittyKeyboardPush(
                self.kitty_keyboard_flags.clone(),
            ));
        }
    }

    fn handle_kitty_keyboard_push(&mut self) {
        const MAX_KITTY_KEYBOARD_STACK: usize = 64;
        let flags = self.csi_params.first().copied().unwrap_or(0);
        let mode = self.csi_params.get(1).copied().unwrap_or(1);

        if self.kitty_keyboard_stack.len() >= MAX_KITTY_KEYBOARD_STACK {
            self.kitty_keyboard_stack.remove(0);
        }
        self.kitty_keyboard_stack
            .push(self.kitty_keyboard_flags.clone());

        self.apply_kitty_keyboard_mode(flags, mode);

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::KittyKeyboardPush(
                self.kitty_keyboard_flags.clone(),
            ));
        }
    }

    fn handle_kitty_keyboard_pop(&mut self) {
        let count = self.csi_params.first().copied().unwrap_or(1).max(1) as usize;
        for _ in 0..count {
            if let Some(flags) = self.kitty_keyboard_stack.pop() {
                self.kitty_keyboard_flags = flags;
            } else {
                // Per Kitty keyboard protocol spec, popping past the bottom of
                // the stack resets all flags to 0.
                self.kitty_keyboard_flags = KittyKeyboardFlags::default();
                break;
            }
        }

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::KittyKeyboardPop(
                self.kitty_keyboard_flags.clone(),
            ));
        }
    }

    /// Whether there may be images or prompts that move with their rows.
    fn follows_rows(&self) -> bool {
        self.track_images || self.track_prompts
    }

    /// How the CSI ending in FINAL_BYTE moves rows, if something follows them.
    fn row_shift(&self, final_byte: u8) -> Option<RowShift> {
        if !self.follows_rows() || !self.csi_intermediate.is_empty() || self.csi_params.len() > 1 {
            return None;
        }
        let count = self.csi_params.first().copied().unwrap_or(1).max(1);
        match final_byte {
            b'L' => Some(RowShift::Insert(count)),
            b'M' => Some(RowShift::Delete(count)),
            b'S' => Some(RowShift::Up(count)),
            b'T' => Some(RowShift::Down(count)),
            _ => None,
        }
    }

    fn mark_margins(&mut self) {
        self.screen_marks.push((
            self.passthrough.len(),
            ScreenMark::MarginsChanged(self.scroll_region),
        ));
    }

    fn mark_row_shift(&mut self, shift: RowShift) {
        let region = self.scroll_region;
        self.screen_marks.push((
            self.passthrough.len(),
            ScreenMark::RowsShifting { shift, region },
        ));
    }

    /// Take DECCOLM (132 columns) out of a sequence that sets modes, as xterm ignores
    /// it by default. Some backends clear the screen, also for `tput init'.
    /// Returns whether nothing is left.
    fn drop_column_mode(&mut self, final_byte: u8) -> bool {
        if !matches!(final_byte, b'h' | b'l')
            || self.csi_intermediate != b"?"
            || self.csi_raw.contains(&b':')
            || !self.csi_params.contains(&3)
        {
            return false;
        }
        self.csi_params.retain(|&mode| mode != 3);
        let modes: Vec<_> = self.csi_params.iter().map(u32::to_string).collect();
        self.csi_raw = format!("?{}", modes.join(";")).into_bytes();
        modes.is_empty()
    }

    fn pass_through_csi(&mut self, final_byte: u8) {
        if self.drop_column_mode(final_byte) {
            return;
        }
        if final_byte == b'b' {
            // REP writes text without text bytes: marked before it happens.
            self.mark_for_links(ScreenMark::ScreenTailErased);
        }
        let row_shift = self.row_shift(final_byte);
        if let Some(shift) = row_shift {
            self.mark_row_shift(shift);
        }
        let switches_screen = (matches!(final_byte, b'h' | b'l')
            && self.csi_intermediate == b"?"
            && self.csi_params.iter().any(|p| matches!(p, 47 | 1047 | 1049)))
            // A soft reset shows the main screen on wezterm.
            || (final_byte == b'p' && self.csi_intermediate == b"!");
        if switches_screen {
            self.screen_marks
                .push((self.passthrough.len(), ScreenMark::ScreenSwitching));
        }
        self.passthrough.push(0x1B);
        self.passthrough.push(b'[');
        self.passthrough.extend_from_slice(&self.csi_raw);
        self.passthrough.push(final_byte);
        if final_byte == b'J'
            && self.csi_intermediate.is_empty()
            && self.csi_params.first() == Some(&3)
        {
            self.screen_marks
                .push((self.passthrough.len(), ScreenMark::ClearScrollback));
        }
        if row_shift.is_some() {
            self.screen_marks
                .push((self.passthrough.len(), ScreenMark::RowsShifted));
        }
        if switches_screen {
            self.screen_marks
                .push((self.passthrough.len(), ScreenMark::ScreenSwitched));
        }
        if self.track_images && switches_screen && final_byte == b'h' {
            // The alternate screen starts blank.
            self.screen_marks.push((
                self.passthrough.len(),
                ScreenMark::ImagesErased { whole_screen: true },
            ));
        }
        if self.follows_rows() && final_byte == b'J' && self.csi_intermediate.is_empty() {
            let whole_screen = match self.csi_params.first().copied().unwrap_or(0) {
                0 => Some(false),
                2 => Some(true),
                _ => None,
            };
            if let Some(whole_screen) = whole_screen {
                self.screen_marks.push((
                    self.passthrough.len(),
                    ScreenMark::ImagesErased { whole_screen },
                ));
            }
        }
        let restores_cursor = match (final_byte, self.csi_intermediate.as_slice()) {
            (b'u', b"") => true,
            (b'l', b"?") => self.csi_params.contains(&1048),
            _ => false,
        };
        if restores_cursor {
            self.mark_cursor_restored();
        }
        if self.track_links {
            let param = self.csi_params.first().copied().unwrap_or(0);
            let mark = match final_byte {
                b'A' | b'B' | b'C' | b'D' | b'E' | b'F' | b'G' | b'H' | b'I' | b'Z' | b'`'
                | b'a' | b'd' | b'e' | b'f' | b's' | b'u' | b'h' | b'l' => ScreenMark::CursorMoved,
                b'K' if param == 0 => ScreenMark::RowTailChanged,
                b'X' | b'@' | b'P' => ScreenMark::RowTailChanged,
                b'K' => ScreenMark::RowErased,
                b'J' if param == 0 => ScreenMark::ScreenTailErased,
                b'J' if matches!(param, 1 | 2) => ScreenMark::RowsMoved,
                b'J' => return,
                b'L' | b'M' | b'S' | b'T' | b'r' => ScreenMark::RowsMoved,
                _ => return,
            };
            self.mark_for_links(mark);
        }
    }

    fn handle_osc_start(&mut self, byte: u8) {
        if byte.is_ascii_digit() {
            self.osc_param = (byte - b'0') as u32;
            self.osc_overflowed = false;
            self.overflow_utf8_cont = 0;
            self.state = ParserState::OscParam;
        } else if byte == b';' {
            self.osc_overflowed = false;
            self.overflow_utf8_cont = 0;
            self.state = ParserState::OscPayload;
        } else if byte == 0x18 || byte == 0x1A {
            self.osc_param = 0;
            self.osc_payload.clear();
            self.state = ParserState::Ground;
        } else if byte == 0x1B {
            self.passthrough.push(0x1B);
            self.passthrough.push(b']');
            self.state = ParserState::Escape;
        } else {
            self.passthrough.push(0x1B);
            self.passthrough.push(b']');
            self.passthrough.push(byte);
            self.state = ParserState::Ground;
        }
    }

    fn handle_osc_param(&mut self, byte: u8) {
        if byte.is_ascii_digit() {
            self.osc_param = self
                .osc_param
                .saturating_mul(10)
                .saturating_add((byte - b'0') as u32);
        } else if byte == b';' {
            self.state = ParserState::OscPayload;
        } else if byte == 0x07 || byte == 0x9C {
            self.handle_osc_complete();
            self.state = ParserState::Ground;
        } else if byte == 0x18 || byte == 0x1A {
            // ECMA-48 CAN/SUB immediately aborts an in-progress OSC sequence
            self.osc_param = 0;
            self.osc_payload.clear();
            self.state = ParserState::Ground;
        } else if byte == 0x1B {
            self.state = ParserState::OscEscape;
        } else {
            self.pass_through_osc_raw();
            self.passthrough.push(byte);
            self.state = ParserState::Ground;
        }
    }

    /// Returns true if `buf` currently ends with an incomplete UTF-8 multi-byte sequence,
    /// meaning an incoming `0x9C` byte is a UTF-8 continuation byte (e.g. Korean '한' = ED 95 9C),
    /// NOT an 8-bit C1 ST terminator.
    #[inline]
    fn remaining_utf8_cont_in(buf: &[u8]) -> u8 {
        let len = buf.len();
        if len == 0 {
            return 0;
        }
        // Walk back up to 3 bytes looking for a UTF-8 lead byte
        let mut cont_count = 0usize;
        let mut idx = len;
        while idx > 0 && cont_count < 3 {
            idx -= 1;
            let b = buf[idx];
            if (b & 0xC0) == 0x80 {
                cont_count += 1;
            } else {
                let expected_cont: usize = if (0xC2..=0xDF).contains(&b) {
                    1
                } else if (0xE0..=0xEF).contains(&b) {
                    2
                } else if (0xF0..=0xF4).contains(&b) {
                    3
                } else {
                    0
                };
                return expected_cont.saturating_sub(cont_count) as u8;
            }
        }
        0
    }

    #[inline]
    fn is_utf8_continuation_in(buf: &[u8]) -> bool {
        Self::remaining_utf8_cont_in(buf) > 0
    }

    #[inline]
    fn clear_and_shrink_payload(buf: &mut Vec<u8>) {
        buf.clear();
        if buf.capacity() > SHRINK_THRESHOLD_BYTES {
            buf.shrink_to(SHRINK_TARGET_BYTES);
        }
    }

    fn handle_osc_payload(&mut self, byte: u8) {
        match byte {
            0x07 => {
                if !self.osc_overflowed {
                    self.handle_osc_complete();
                }
                self.osc_overflowed = false;
                self.overflow_utf8_cont = 0;
                Self::clear_and_shrink_payload(&mut self.osc_payload);
                self.state = ParserState::Ground;
            }
            0x18 | 0x1A => {
                // ECMA-48 CAN/SUB immediately aborts an in-progress OSC sequence
                self.osc_overflowed = false;
                self.overflow_utf8_cont = 0;
                Self::clear_and_shrink_payload(&mut self.osc_payload);
                self.state = ParserState::Ground;
            }
            0x1B => {
                if self.osc_overflowed {
                    self.overflow_utf8_cont = 0;
                }
                self.state = ParserState::OscEscape;
            }
            0x9C if (!self.osc_overflowed && !Self::is_utf8_continuation_in(&self.osc_payload))
                || (self.osc_overflowed && self.overflow_utf8_cont == 0) =>
            {
                if !self.osc_overflowed {
                    self.handle_osc_complete();
                }
                self.osc_overflowed = false;
                self.overflow_utf8_cont = 0;
                Self::clear_and_shrink_payload(&mut self.osc_payload);
                self.state = ParserState::Ground;
            }
            _ => {
                if self.osc_overflowed {
                    // Stay in OscPayload discarding until BEL/ST/CAN/SUB while tracking
                    // UTF-8 continuation bytes so 0x9C inside Korean/UTF-8 never terminates.
                    self.update_overflow_utf8(byte);
                } else if self.osc_payload.len() >= MAX_OSC_PAYLOAD_LEN {
                    self.osc_overflowed = true;
                    self.overflow_utf8_cont = Self::remaining_utf8_cont_in(&self.osc_payload);
                    self.update_overflow_utf8(byte);
                    Self::clear_and_shrink_payload(&mut self.osc_payload);
                } else {
                    self.osc_payload.push(byte);
                }
            }
        }
    }

    fn handle_osc_escape(&mut self, byte: u8) {
        if byte == b'\\' || byte == 0x07 || byte == 0x9C {
            if !self.osc_overflowed {
                self.handle_osc_complete();
            }
            self.osc_overflowed = false;
            self.overflow_utf8_cont = 0;
            Self::clear_and_shrink_payload(&mut self.osc_payload);
            self.state = ParserState::Ground;
        } else if byte == 0x18 || byte == 0x1A {
            self.osc_overflowed = false;
            self.overflow_utf8_cont = 0;
            Self::clear_and_shrink_payload(&mut self.osc_payload);
            self.state = ParserState::Ground;
        } else if byte == 0x1B {
            if self.osc_overflowed {
                // Stay in OscEscape waiting for '\\'
            } else if self.osc_payload.len() + 1 > MAX_OSC_PAYLOAD_LEN {
                self.osc_overflowed = true;
                self.overflow_utf8_cont = 0;
                Self::clear_and_shrink_payload(&mut self.osc_payload);
            } else {
                self.osc_payload.push(0x1B);
            }
        } else if self.osc_overflowed {
            self.update_overflow_utf8(byte);
            self.state = ParserState::OscPayload;
        } else if self.osc_payload.len() + 2 > MAX_OSC_PAYLOAD_LEN {
            self.osc_overflowed = true;
            self.overflow_utf8_cont = 0;
            self.update_overflow_utf8(byte);
            Self::clear_and_shrink_payload(&mut self.osc_payload);
            self.state = ParserState::OscPayload;
        } else {
            self.osc_payload.push(0x1B);
            self.osc_payload.push(byte);
            self.state = ParserState::OscPayload;
        }
    }

    fn handle_osc_complete(&mut self) {
        let intercepted = match self.osc_param {
            0 => self.handle_osc_0(),
            1 => self.handle_osc_1(),
            2 => self.handle_osc_2(),
            4 => self.handle_osc_4(),
            5 => self.handle_osc_5(),
            6 => self.handle_osc_6(),
            7 => self.handle_osc_7(),
            8 => self.handle_osc_8(),
            9 => self.handle_osc_9(),
            10 => self.handle_osc_color(ColorTarget::Foreground),
            11 => self.handle_osc_color(ColorTarget::Background),
            12 => self.handle_osc_color(ColorTarget::Cursor),
            13 => self.handle_osc_color(ColorTarget::MouseForeground),
            14 => self.handle_osc_color(ColorTarget::MouseBackground),
            17 => self.handle_osc_color(ColorTarget::SelectionBackground),
            19 => self.handle_osc_color(ColorTarget::SelectionForeground),
            21 => self.handle_osc_21(),
            22 => self.handle_osc_22(),
            52 => self.handle_osc_52(),
            99 => self.handle_osc_99_audio(),
            104 => self.handle_osc_104(),
            105 => self.handle_osc_105(),
            110 => self.handle_osc_reset_color(ColorTarget::Foreground),
            111 => self.handle_osc_reset_color(ColorTarget::Background),
            112 => self.handle_osc_reset_color(ColorTarget::Cursor),
            113 => self.handle_osc_reset_color(ColorTarget::MouseForeground),
            114 => self.handle_osc_reset_color(ColorTarget::MouseBackground),
            117 => self.handle_osc_reset_color(ColorTarget::SelectionBackground),
            119 => self.handle_osc_reset_color(ColorTarget::SelectionForeground),
            51 => self.handle_osc_51(),
            133 => self.handle_osc_133(),
            440 => self.handle_osc_440(),
            633 => self.handle_osc_633(),
            777 => self.handle_osc_777(),
            1337 => self.handle_osc_1337(),
            3008 => self.handle_osc_3008(),
            666 => self.handle_osc_666(),
            701 => self.handle_osc_701(),
            5522 => self.handle_osc_5522(),
            7501 => self.handle_osc_7501(),
            7750 => self.handle_osc_7750(),
            7770 => self.handle_osc_7770(),
            7777 => self.handle_osc_7777(),
            9001 => self.handle_osc_9001(),
            30001 => self.handle_osc_30001(),
            30101 => self.handle_osc_30101(),
            _ => false,
        };

        if !intercepted {
            self.pass_through_osc_complete();
        }
    }

    fn handle_osc_0(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s.to_string(),
            Err(_) => return false,
        };

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::IconNameChanged(payload.clone()));
            sender.send(TermEvent::WindowTitleChanged(payload));
            true
        } else {
            false
        }
    }

    fn handle_osc_1(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s.to_string(),
            Err(_) => return false,
        };

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::IconNameChanged(payload));
            true
        } else {
            false
        }
    }

    fn handle_osc_2(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s.to_string(),
            Err(_) => return false,
        };

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::WindowTitleChanged(payload));
            true
        } else {
            false
        }
    }

    fn handle_osc_4(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        let parts: Vec<&str> = payload.split(';').collect();
        if parts.len() < 2 {
            return false;
        }

        let mut i = 0;
        while i + 1 < parts.len() {
            let index: u8 = match parts[i].parse() {
                Ok(n) => n,
                Err(_) => {
                    i += 2;
                    continue;
                }
            };

            let color_str = parts[i + 1];

            if let Some(ref sender) = self.event_sender {
                if color_str == "?" {
                    sender.send(TermEvent::ColorQuery(ColorTarget::Palette(index)));
                } else if let Some(color) = ColorSpec::from_rgb_str(color_str) {
                    self.palette_changed = true;
                    sender.send(TermEvent::ColorChanged {
                        target: ColorTarget::Palette(index),
                        color: Some(color),
                    });
                }
            }
            i += 2;
        }
        true
    }

    fn handle_osc_5(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        let parts: Vec<&str> = payload.split(';').collect();
        if parts.len() < 2 {
            return false;
        }

        let mut i = 0;
        while i + 1 < parts.len() {
            let target = match parts[i] {
                "0" => ColorTarget::Bold,
                "1" => ColorTarget::Underline,
                "2" => ColorTarget::Blink,
                "3" => ColorTarget::ReverseVideo,
                "4" => ColorTarget::Italic,
                _ => {
                    i += 2;
                    continue;
                }
            };

            let color_str = parts[i + 1];

            if let Some(ref sender) = self.event_sender {
                if color_str == "?" {
                    sender.send(TermEvent::ColorQuery(target));
                } else if let Some(color) = ColorSpec::from_rgb_str(color_str) {
                    sender.send(TermEvent::ColorChanged {
                        target,
                        color: Some(color),
                    });
                }
            }
            i += 2;
        }
        true
    }

    fn handle_osc_6(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        for part in payload.split(';') {
            let target = match part {
                "0" => ColorTarget::Bold,
                "1" => ColorTarget::Underline,
                "2" => ColorTarget::Blink,
                "3" => ColorTarget::ReverseVideo,
                "4" => ColorTarget::Italic,
                _ => continue,
            };

            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::ColorChanged {
                    target,
                    color: None,
                });
            }
        }
        true
    }

    /// The colors of Kitty: `21;key=color;...`, where `?` asks for a color, nothing
    /// after the `=` makes it dynamic, and a key alone resets it.
    fn handle_osc_21(&mut self) -> bool {
        const MAX_ANSWERS: usize = 512;
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };
        let Some(ref sender) = self.event_sender else {
            return true;
        };
        let mut answers = Vec::new();
        for field in payload.split(';') {
            let (key, value) = match field.split_once('=') {
                Some((key, value)) => (key.trim(), Some(value.trim())),
                None => (field.trim(), None),
            };
            let target = match key {
                "foreground" => Some(ColorTarget::Foreground),
                "background" => Some(ColorTarget::Background),
                "cursor" => Some(ColorTarget::Cursor),
                "selection_foreground" => Some(ColorTarget::SelectionForeground),
                "selection_background" => Some(ColorTarget::SelectionBackground),
                _ => key.parse().ok().map(ColorTarget::Palette),
            };
            if value == Some("?") {
                let colorless = matches!(key, "cursor_text" | "visual_bell")
                    || matches!(key.strip_prefix("transparent_background_color"),
                                Some("1" | "2" | "3" | "4" | "5" | "6" | "7"));
                if answers.len() < MAX_ANSWERS && key.len() <= 128 {
                    // The answer is input of the shell if a file is printed, so that it
                    // repeats only keys that are known.
                    let text = if let Some(ColorTarget::Palette(index)) = target {
                        format!("{index}=")
                    } else if target.is_some() || colorless {
                        format!("{key}=")
                    } else {
                        format!("unknown={}", base64_simd::STANDARD_NO_PAD.encode_to_string(key))
                    };
                    answers.push((text, target));
                }
                continue;
            }
            let Some(target) = target else { continue };
            let color = match value {
                // These have no dynamic color.
                Some("")
                    if matches!(
                        target,
                        ColorTarget::Foreground | ColorTarget::Background | ColorTarget::Palette(_)
                    ) =>
                {
                    continue
                }
                Some("") | None => None,
                // Emacs does not draw them translucent.
                Some(value) => match ColorSpec::from_rgb_str(value.split('@').next().unwrap_or(value)) {
                    Some(color) => Some(color),
                    None => continue,
                },
            };
            if matches!(target, ColorTarget::Palette(_)) && color.is_some() {
                self.palette_changed = true;
            }
            // What was asked for before is not the new color.
            if answers.iter().any(|(_, asked)| *asked == Some(target)) {
                sender.send(TermEvent::KittyColorQuery(std::mem::take(&mut answers)));
            }
            sender.send(TermEvent::ColorChanged { target, color });
        }
        if !answers.is_empty() {
            sender.send(TermEvent::KittyColorQuery(answers));
        }
        true
    }

    fn handle_osc_105(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        if payload.is_empty() {
            if let Some(ref sender) = self.event_sender {
                for target in [
                    ColorTarget::Bold,
                    ColorTarget::Underline,
                    ColorTarget::Blink,
                    ColorTarget::ReverseVideo,
                    ColorTarget::Italic,
                ] {
                    sender.send(TermEvent::ColorChanged {
                        target,
                        color: None,
                    });
                }
            }
        } else {
            for part in payload.split(';') {
                let target = match part {
                    "0" => ColorTarget::Bold,
                    "1" => ColorTarget::Underline,
                    "2" => ColorTarget::Blink,
                    "3" => ColorTarget::ReverseVideo,
                    "4" => ColorTarget::Italic,
                    _ => continue,
                };

                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::ColorChanged {
                        target,
                        color: None,
                    });
                }
            }
        }
        true
    }

    fn handle_osc_color(&mut self, target: ColorTarget) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        // Per XTerm spec, OSC 10/11/12/13/14 accept semicolon-chained parameters
        // that step sequentially through Foreground -> Background -> Cursor ->
        // MouseForeground -> MouseBackground (e.g., `OSC 10;?;?;? BEL`).
        let chain: &[ColorTarget] = match target {
            ColorTarget::Foreground => &[
                ColorTarget::Foreground,
                ColorTarget::Background,
                ColorTarget::Cursor,
                ColorTarget::MouseForeground,
                ColorTarget::MouseBackground,
            ],
            ColorTarget::Background => &[
                ColorTarget::Background,
                ColorTarget::Cursor,
                ColorTarget::MouseForeground,
                ColorTarget::MouseBackground,
            ],
            ColorTarget::Cursor => &[
                ColorTarget::Cursor,
                ColorTarget::MouseForeground,
                ColorTarget::MouseBackground,
            ],
            ColorTarget::MouseForeground => &[
                ColorTarget::MouseForeground,
                ColorTarget::MouseBackground,
            ],
            _ => std::slice::from_ref(&target),
        };

        if let Some(ref sender) = self.event_sender {
            for (idx, part) in payload.split(';').enumerate() {
                if idx >= chain.len() {
                    break;
                }
                if part.is_empty() {
                    continue;
                }
                let t = chain[idx].clone();
                if part == "?" {
                    sender.send(TermEvent::ColorQuery(t));
                } else if let Some(color) = ColorSpec::from_rgb_str(part) {
                    sender.send(TermEvent::ColorChanged {
                        target: t,
                        color: Some(color),
                    });
                }
            }
            true
        } else {
            false
        }
    }

    fn handle_osc_22(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        if let Some(shape) = CursorShape::from_str(payload) {
            self.cursor_shape = shape;
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::CursorShapeChanged(shape));
                return true;
            }
        }
        false
    }

    fn reset_palette(&self) {
        if let Some(ref sender) = self.event_sender {
            for i in 0..=255u8 {
                sender.send(TermEvent::ColorChanged {
                    target: ColorTarget::Palette(i),
                    color: None,
                });
            }
        }
    }

    fn handle_osc_104(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        if let Some(ref sender) = self.event_sender {
            if payload.is_empty() {
                self.reset_palette();
            } else {
                for part in payload.split(';') {
                    if let Ok(index) = part.parse::<u8>() {
                        sender.send(TermEvent::ColorChanged {
                            target: ColorTarget::Palette(index),
                            color: None,
                        });
                    }
                }
            }
            true
        } else {
            false
        }
    }

    fn handle_osc_reset_color(&mut self, target: ColorTarget) -> bool {
        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::ColorChanged {
                target,
                color: None,
            });
            true
        } else {
            false
        }
    }

    /// No mark gets to the backends. That of wezterm uses them, see `MARK_WRITTEN` there.
    fn handle_osc_133(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return true,
        };

        let parts: Vec<&str> = payload.split(';').collect();
        if parts.is_empty() {
            return false;
        }

        let mark = match parts[0] {
            "A" => ShellIntegrationMark::PromptStart,
            "B" => ShellIntegrationMark::PromptEnd,
            "C" => ShellIntegrationMark::CommandStart,
            "D" => {
                let exit_code = parts.get(1).and_then(|s| s.parse().ok());
                ShellIntegrationMark::CommandFinished { exit_code }
            }
            "P" => ShellIntegrationMark::PromptStart,
            _ => return true,
        };
        // Prompts at the right edge and those that continue a command are no place
        // where a command starts.
        let kind = parts[1..].iter().find_map(|part| part.strip_prefix("k="));
        let marked = match mark {
            ShellIntegrationMark::PromptStart => {
                let main = !matches!(kind, Some("r" | "s" | "c"));
                // One at the right edge can be a part of the main one.
                self.in_main_prompt = main || (kind == Some("r") && self.in_main_prompt);
                self.in_secondary_prompt = !self.in_main_prompt;
                main
            }
            ShellIntegrationMark::PromptEnd => {
                self.in_main_prompt = false;
                !self.in_secondary_prompt
            }
            _ => false,
        };
        if marked {
            self.mark_prompt(&mark);
        }

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::ShellIntegration(mark));
            // Per OSC 7501 spec: fresh shell prompt (OSC 133;A) auto-clears stale
            // `working` or `blocked` program status records while preserving `done`/`error`.
            if matches!(mark, ShellIntegrationMark::PromptStart) {
                let mut stale_ids = Vec::new();
                self.program_statuses.retain(|(k, st)| {
                    if matches!(
                        st.state,
                        ProgramStatusState::Working | ProgramStatusState::Blocked
                    ) {
                        stale_ids.push(k.clone());
                        false
                    } else {
                        true
                    }
                });
                for key in stale_ids {
                    sender.send(TermEvent::ProgramStatus(ProgramStatus {
                        state: ProgramStatusState::Clear,
                        kind: None,
                        progress: None,
                        id: key,
                        app: None,
                        title: None,
                        msg: None,
                    }));
                }
            }
        }
        true
    }

    /// OSC 7501: Program Status Protocol.
    /// Wire format: `ESC ] 7501 ; key=value:key=value... ST` or query `ESC ] 7501 ; ? ST`.
    fn handle_osc_7501(&mut self) -> bool {
        const MAX_OSC_7501_LEN: usize = 4096;
        const MAX_APP_LEN: usize = 32;
        const MAX_ID_LEN: usize = 128;
        const MAX_ID_SEGMENTS: usize = 8;
        const MAX_ID_SEGMENT_LEN: usize = 32;
        const MAX_TITLE_DECODED: usize = 192;
        const MAX_MSG_DECODED: usize = 2048;

        if self.osc_payload.len() > MAX_OSC_7501_LEN {
            return true;
        }
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s.trim(),
            Err(_) => return true,
        };
        if payload.is_empty() {
            return true;
        }

        // Feature detection query: `OSC 7501 ; ? ST`
        if payload == "?" {
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::ProgramStatusQuery);
            }
            return true;
        }

        let decode_b64_utf8 = |raw: &str, max_bytes: usize| -> Option<String> {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Some(String::new());
            }
            let decoded = BASE64
                .decode_to_vec(trimmed.as_bytes())
                .or_else(|_| base64_simd::STANDARD_NO_PAD.decode_to_vec(trimmed.as_bytes()))
                .ok()?;
            if decoded.len() > max_bytes {
                return None;
            }
            String::from_utf8(decoded).ok()
        };

        let mut state: Option<ProgramStatusState> = None;
        let mut kind: Option<ProgramStatusBlockedKind> = None;
        let mut progress: Option<u8> = None;
        let mut id: Option<String> = None;
        let mut app: Option<String> = None;
        let mut title: Option<String> = None;
        let mut msg: Option<String> = None;

        for pair in payload.split(':') {
            let (k, v) = match pair.split_once('=') {
                Some((k, v)) if !k.is_empty() => (k, v),
                _ => return true,
            };
            match k {
                "state" => {
                    if state.is_some() {
                        return true;
                    }
                    state = Some(match v {
                        "idle" => ProgramStatusState::Idle,
                        "working" => ProgramStatusState::Working,
                        "blocked" => ProgramStatusState::Blocked,
                        "done" => ProgramStatusState::Done,
                        "error" | "failed" => ProgramStatusState::Error,
                        "clear" => ProgramStatusState::Clear,
                        _ => return true,
                    });
                }
                "kind" => {
                    if kind.is_some() {
                        return true;
                    }
                    kind = Some(match v {
                        "permission" => ProgramStatusBlockedKind::Permission,
                        "question" => ProgramStatusBlockedKind::Question,
                        "auth" => ProgramStatusBlockedKind::Auth,
                        _ => return true,
                    });
                }
                "progress" => {
                    if progress.is_some() {
                        return true;
                    }
                    let pct: u8 = match v.parse() {
                        Ok(n) if n <= 100 => n,
                        _ => return true,
                    };
                    progress = Some(pct);
                }
                "id" => {
                    if id.is_some() || v.is_empty() || v.len() > MAX_ID_LEN {
                        return true;
                    }
                    let mut seg_count = 0usize;
                    for seg in v.split('/') {
                        seg_count += 1;
                        if seg_count > MAX_ID_SEGMENTS
                            || seg.is_empty()
                            || seg.len() > MAX_ID_SEGMENT_LEN
                            || !seg
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-'))
                        {
                            return true;
                        }
                    }
                    id = Some(v.to_string());
                }
                "app" => {
                    if app.is_some()
                        || v.is_empty()
                        || v.len() > MAX_APP_LEN
                        || v.bytes().any(|b| b < 0x20 || b == 0x7f)
                    {
                        return true;
                    }
                    app = Some(v.to_string());
                }
                "title" => {
                    if title.is_some() {
                        return true;
                    }
                    match decode_b64_utf8(v, MAX_TITLE_DECODED) {
                        Some(s) => title = Some(s),
                        None => return true,
                    }
                }
                "msg" => {
                    if msg.is_some() {
                        return true;
                    }
                    match decode_b64_utf8(v, MAX_MSG_DECODED) {
                        Some(s) => msg = Some(s),
                        None => return true,
                    }
                }
                _ => {
                    // Forward-compatible: ignore unknown optional keys
                }
            }
        }

        let state = match state {
            Some(s) => s,
            None => return true,
        };

        // Spec semantic constraints:
        // - `kind` is only valid when `state=blocked`
        // - `progress` is only valid when `state=working` or `state=blocked`
        if kind.is_some() && state != ProgramStatusState::Blocked {
            return true;
        }
        if progress.is_some()
            && !matches!(state, ProgramStatusState::Working | ProgramStatusState::Blocked)
        {
            return true;
        }

        const MAX_PROGRAM_STATUS_ENTRIES: usize = 64;
        let status = ProgramStatus {
            state,
            kind,
            progress,
            id,
            app,
            title,
            msg,
        };
        if state == ProgramStatusState::Clear {
            if let Some(ref target_id) = status.id {
                self.program_statuses
                    .retain(|(k, _)| k.as_deref() != Some(target_id.as_str()));
            } else {
                self.program_statuses.clear();
            }
        } else {
            let key = status.id.clone();
            self.program_statuses.retain(|(k, _)| k != &key);
            if self.program_statuses.len() >= MAX_PROGRAM_STATUS_ENTRIES {
                // Evict oldest entry (index 0) to match Emacs FIFO cap
                self.program_statuses.remove(0);
            }
            self.program_statuses.push((key, status.clone()));
        }

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::ProgramStatus(status));
        }
        true
    }

    /// Snapshot active terminal protocol states so newly attached clients (e.g. after
    /// detach/reattach in server mode) immediately synchronize mouse, focus, bracketed
    /// paste, and OSC 7501 program status (oldest-to-newest) without waiting for a new escape sequence.
    pub fn snapshot_protocol_events(&self) -> Vec<TermEvent> {
        let mut events = Vec::new();
        if self.mouse_mode.basic {
            events.push(TermEvent::MouseModeChanged {
                mode: 1000,
                enabled: true,
            });
        }
        if self.mouse_mode.button_event {
            events.push(TermEvent::MouseModeChanged {
                mode: 1002,
                enabled: true,
            });
        }
        if self.mouse_mode.any_event {
            events.push(TermEvent::MouseModeChanged {
                mode: 1003,
                enabled: true,
            });
        }
        if self.focus_events {
            events.push(TermEvent::FocusEventsChanged(true));
        }
        if self.bracketed_paste {
            events.push(TermEvent::BracketedPasteChanged(true));
        }
        for (_, st) in &self.program_statuses {
            events.push(TermEvent::ProgramStatus(st.clone()));
        }
        events
    }

    /// Return a complete protocol state snapshot emitting BOTH enabled and disabled
    /// states for stateful input modes (mouse 1000/1002/1003/1006, focus 1004,
    /// bracketed paste 2004) plus active program statuses so Resync restores exact
    /// client input state even when a disable sequence was dropped (R13-H03).
    pub fn snapshot_full_protocol_events(&self) -> Vec<TermEvent> {
        let mut events = vec![
            TermEvent::MouseModeChanged {
                mode: 1000,
                enabled: self.mouse_mode.basic,
            },
            TermEvent::MouseModeChanged {
                mode: 1002,
                enabled: self.mouse_mode.button_event,
            },
            TermEvent::MouseModeChanged {
                mode: 1003,
                enabled: self.mouse_mode.any_event,
            },
            TermEvent::MouseModeChanged {
                mode: 1005,
                enabled: self.mouse_mode.utf8,
            },
            TermEvent::MouseModeChanged {
                mode: 1006,
                enabled: self.mouse_mode.sgr,
            },
            TermEvent::MouseModeChanged {
                mode: 1015,
                enabled: self.mouse_mode.urxvt,
            },
            TermEvent::MouseModeChanged {
                mode: 1016,
                enabled: self.mouse_mode.pixel,
            },
            TermEvent::FocusEventsChanged(self.focus_events),
            TermEvent::BracketedPasteChanged(self.bracketed_paste),
            TermEvent::ApplicationCursorKeysChanged(self.application_cursor_keys),
            TermEvent::KittyKeyboardPush(self.kitty_keyboard_flags.clone()),
            TermEvent::CursorVisibilityChanged(self.cursor_visible),
            TermEvent::CursorShapeChanged(self.cursor_shape),
        ];
        for (_, st) in &self.program_statuses {
            events.push(TermEvent::ProgramStatus(st.clone()));
        }
        events
    }

    fn handle_osc_51(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        let parts: Vec<&str> = payload.splitn(2, ';').collect();
        if parts.is_empty() {
            return false;
        }

        // Support both semicolon-separated `51;E;cmd;arg1;arg2` and standard
        // emacs-libvterm `51;Ecmd "arg1" "arg2"` format.
        if let Some(rest) = payload
            .strip_prefix("E;")
            .or_else(|| payload.strip_prefix("e;"))
        {
            const MAX_OSC_ARGS: usize = 64;
            let mut parts = rest.split(';');
            if let Some(cmd) = parts.next().filter(|s| !s.is_empty()) {
                let command = cmd.to_string();
                let args: Vec<String> = parts.take(MAX_OSC_ARGS).map(|s| s.to_string()).collect();
                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::EmacsShellCommand { command, args });
                    return true;
                }
            }
            return false;
        }
        if let Some(rest) = payload
            .strip_prefix('E')
            .or_else(|| payload.strip_prefix('e'))
        {
            let tokens = Self::parse_osc51_tokens(rest.trim());
            let mut iter = tokens.into_iter();
            if let Some(command) = iter.next() {
                let args: Vec<String> = iter.collect();
                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::EmacsShellCommand { command, args });
                    return true;
                }
            }
            return false;
        }

        // The shell files of emacs-libvterm send `51;Auser@host:/directory` at the
        // end of each prompt.
        if let Some(place) = payload.strip_prefix('A') {
            let directory = place
                .split_once(':')
                .filter(|(_, directory)| directory.starts_with('/'))
                .map(|(user_host, directory)| {
                    let host = user_host.rsplit('@').next().unwrap_or_default();
                    // After a plain `ssh` the directory is one of another machine.
                    if is_this_host(host) {
                        TermEvent::DirectoryChanged(directory.to_string())
                    } else {
                        TermEvent::HostDirectoryChanged(host.to_string(), directory.to_string())
                    }
                });
            self.mark_prompt(&ShellIntegrationMark::PromptStart);
            let Some(ref sender) = self.event_sender else {
                return false;
            };
            sender.send(TermEvent::ShellIntegration(ShellIntegrationMark::PromptStart));
            if let Some(directory) = directory {
                sender.send(directory);
            }
            return true;
        }

        match parts[0] {
            "B" => {
                self.mark_prompt(&ShellIntegrationMark::PromptEnd);
                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::ShellIntegration(ShellIntegrationMark::PromptEnd));
                    return true;
                }
            }
            "C" => {
                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::ShellIntegration(
                        ShellIntegrationMark::CommandStart,
                    ));
                    return true;
                }
            }
            "D" => {
                let exit_code = parts.get(1).and_then(|s| s.parse().ok());
                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::ShellIntegration(
                        ShellIntegrationMark::CommandFinished { exit_code },
                    ));
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    fn handle_osc_440(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        let parts: Vec<&str> = payload.splitn(2, ';').collect();
        if parts.len() < 2 {
            return false;
        }

        match parts[0] {
            "1" => {
                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::Notification(DesktopNotification {
                        title: Some("Terminal".to_string()),
                        body: parts[1].to_string(),
                        urgency: NotificationUrgency::Normal,
                    }));
                    return true;
                }
            }
            "2" => {
                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::Notification(DesktopNotification {
                        title: Some("Terminal".to_string()),
                        body: parts[1].to_string(),
                        urgency: NotificationUrgency::Critical,
                    }));
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    fn handle_osc_633(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        let parts: Vec<&str> = payload.split(';').collect();
        if parts.is_empty() {
            return false;
        }

        let mark = match parts[0] {
            "A" => ShellIntegrationMark::PromptStart,
            "B" => ShellIntegrationMark::PromptEnd,
            "C" => ShellIntegrationMark::CommandStart,
            "D" => {
                let exit_code = parts.get(1).and_then(|s| s.parse().ok());
                ShellIntegrationMark::CommandFinished { exit_code }
            }
            "E" => ShellIntegrationMark::CommandEnd,
            "P" => {
                if let Some(prop) = parts.get(1) {
                    if let Some((key, value)) = prop.split_once('=') {
                        if key == "Cwd" {
                            if let Some(ref sender) = self.event_sender {
                                sender.send(TermEvent::DirectoryChanged(value.to_string()));
                            }
                        }
                    }
                }
                return true;
            }
            _ => return false,
        };
        self.mark_prompt(&mark);

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::ShellIntegration(mark));
            // Per OSC 7501 spec: fresh shell prompt (OSC 133;A) auto-clears stale
            // `working` or `blocked` program status records while preserving `done`/`error`.
            if matches!(mark, ShellIntegrationMark::PromptStart) {
                let mut stale_ids = Vec::new();
                self.program_statuses.retain(|(k, st)| {
                    if matches!(
                        st.state,
                        ProgramStatusState::Working | ProgramStatusState::Blocked
                    ) {
                        stale_ids.push(k.clone());
                        false
                    } else {
                        true
                    }
                });
                for key in stale_ids {
                    sender.send(TermEvent::ProgramStatus(ProgramStatus {
                        state: ProgramStatusState::Clear,
                        kind: None,
                        progress: None,
                        id: key,
                        app: None,
                        title: None,
                        msg: None,
                    }));
                }
            }
            true
        } else {
            false
        }
    }

    fn handle_osc_666(&mut self) -> bool {
        const MAX_TERMPROP_NAME_BYTES: usize = 256;
        const MAX_TERMPROP_VALUE_BYTES: usize = 4096;
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        if let Some((name, value)) = payload.split_once('=') {
            if name.is_empty()
                || name.len() > MAX_TERMPROP_NAME_BYTES
                || value.len() > MAX_TERMPROP_VALUE_BYTES
            {
                return false;
            }
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::TermProp {
                    name: name.to_string(),
                    value: value.to_string(),
                });
                return true;
            }
        }
        false
    }

    fn handle_osc_701(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::LocaleChanged(payload.to_string()));
            true
        } else {
            false
        }
    }

    fn handle_osc_9001(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        const MAX_OSC_ARGS: usize = 64;
        let mut parts = payload.split(';');
        let Some(first) = parts.next() else {
            return false;
        };

        let action = first.to_string();
        let args: Vec<String> = parts.take(MAX_OSC_ARGS).map(|s| s.to_string()).collect();

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::WindowsTerminalAction { action, args });
            true
        } else {
            false
        }
    }

    fn handle_osc_7750(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::EmojiStyleChanged(payload.to_string()));
            true
        } else {
            false
        }
    }

    fn handle_osc_7770(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        if let Ok(size) = payload.parse::<i32>() {
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::FontSizeChanged(size));
                return true;
            }
        }
        false
    }

    fn handle_osc_7777(&mut self) -> bool {
        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::WindowSizeQuery(14));
            true
        } else {
            false
        }
    }

    fn handle_osc_30001(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        if payload.is_empty() {
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::ColorStackPush(Vec::new()));
                return true;
            }
            return false;
        }

        // Cap parsed color entries (at most 16) without collecting unbounded split slices (R22-H04).
        const MAX_COLOR_STACK_ENTRIES: usize = 16;
        let mut colors = Vec::new();
        let mut iter = payload.split(';');
        while colors.len() < MAX_COLOR_STACK_ENTRIES {
            let Some(part) = iter.next() else {
                break;
            };
            let target = match part {
                "10" => ColorTarget::Foreground,
                "11" => ColorTarget::Background,
                "12" => ColorTarget::Cursor,
                "13" => ColorTarget::MouseForeground,
                "14" => ColorTarget::MouseBackground,
                "17" => ColorTarget::SelectionBackground,
                "19" => ColorTarget::SelectionForeground,
                _ => continue,
            };

            let color = iter.next().and_then(ColorSpec::from_rgb_str);
            colors.push((target, color));
        }

        if !colors.is_empty() {
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::ColorStackPush(colors));
                return true;
            }
        }
        false
    }

    fn handle_osc_30101(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        let count = if payload.is_empty() {
            None
        } else {
            payload.parse::<u32>().ok().map(|n| n.clamp(1, 16))
        };

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::ColorStackPop(count));
            true
        } else {
            false
        }
    }

    fn handle_osc_777(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        let parts: Vec<&str> = payload.splitn(3, ';').collect();
        if parts.is_empty() {
            return false;
        }

        match parts[0] {
            "notify" => {
                let title = parts.get(1).map(|s| s.to_string());
                let body = parts.get(2).unwrap_or(&"").to_string();

                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::Notification(DesktopNotification {
                        title,
                        body,
                        urgency: NotificationUrgency::Normal,
                    }));
                    return true;
                }
            }
            _ => {}
        }
        false
    }

    fn handle_osc_3008(&mut self) -> bool {
        // Clone to owned String to avoid borrow checker issues
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s.to_string(),
            Err(_) => return false,
        };

        if let Some(rest) = payload.strip_prefix("start=") {
            return self.handle_osc_3008_start(rest);
        }
        if let Some(rest) = payload.strip_prefix("end=") {
            return self.handle_osc_3008_end(rest);
        }
        false
    }

    fn handle_osc_3008_start(&mut self, payload: &str) -> bool {
        let parts: Vec<&str> = payload.split(';').collect();
        if parts.is_empty() {
            return false;
        }

        let id = osc_3008_unescape(parts[0]);
        let mut metadata = ContextMetadata::default();

        for part in &parts[1..] {
            if let Some((key, value)) = part.split_once('=') {
                let value = osc_3008_unescape(value);
                match key {
                    "type" => metadata.context_type = Some(ContextType::from_str(&value)),
                    "user" => metadata.user = Some(value),
                    "hostname" => metadata.hostname = Some(value),
                    "machineid" => metadata.machine_id = Some(value),
                    "bootid" => metadata.boot_id = Some(value),
                    "pid" => metadata.pid = value.parse().ok(),
                    "pidfdid" => metadata.pidfd_id = value.parse().ok(),
                    "comm" => metadata.comm = Some(value),
                    "cwd" => metadata.cwd = Some(value),
                    "cmdline" => metadata.cmdline = Some(value),
                    "vm" => metadata.vm = Some(value),
                    "container" => metadata.container = Some(value),
                    "targetuser" => metadata.target_user = Some(value),
                    "targethost" => metadata.target_host = Some(value),
                    "sessionid" => metadata.session_id = Some(value),
                    _ => {}
                }
            }
        }

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::ContextStart(Context { id, metadata }));
            true
        } else {
            false
        }
    }

    fn handle_osc_3008_end(&mut self, payload: &str) -> bool {
        let parts: Vec<&str> = payload.split(';').collect();
        if parts.is_empty() {
            return false;
        }

        let id = osc_3008_unescape(parts[0]);
        let mut metadata = ContextMetadata::default();

        for part in &parts[1..] {
            if let Some((key, value)) = part.split_once('=') {
                let value = osc_3008_unescape(value);
                match key {
                    "exit" => metadata.exit_status = ContextExitStatus::from_str(&value),
                    "status" => metadata.exit_code = value.parse().ok(),
                    "signal" => metadata.signal = Some(value),
                    _ => {}
                }
            }
        }

        if let Some(ref sender) = self.event_sender {
            sender.send(TermEvent::ContextEnd(Context { id, metadata }));
            true
        } else {
            false
        }
    }

    fn handle_osc_7(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        if payload.is_empty() {
            return true;
        }
        if let Some(path) = payload.strip_prefix("file://") {
            if let Some(slash_pos) = path.find('/') {
                let dir = &path[slash_pos..];
                let decoded = url_decode(dir);
                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::DirectoryChanged(decoded));
                    return true;
                }
            }
        }
        false
    }

    fn handle_osc_8(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => {
                // Not to a place that can be opened, but the one before ends.
                self.screen_marks.push((self.passthrough.len(), ScreenMark::HyperlinkEnd));
                return true;
            }
        };

        let parts: Vec<&str> = payload.splitn(2, ';').collect();
        let params = parts.first().unwrap_or(&"");
        let uri = parts.get(1).unwrap_or(&"").to_string();

        let id = params
            .split(':')
            .find_map(|p| p.strip_prefix("id=").map(|s| s.to_string()));

        let mark = if uri.is_empty() {
            ScreenMark::HyperlinkEnd
        } else {
            self.track_links = true;
            self.seen_links = true;
            ScreenMark::HyperlinkStart(Hyperlink { id, uri })
        };
        self.screen_marks.push((self.passthrough.len(), mark));
        true
    }

    fn parse_osc51_tokens(input: &str) -> Vec<String> {
        // Bound parsed tokens to 1 command + 64 args during tokenization (R22-H02).
        const MAX_OSC51_TOKENS: usize = 65;
        let mut tokens = Vec::new();
        let mut current = String::new();
        let mut in_quotes = false;
        let mut escape = false;
        let mut has_token = false;

        for ch in input.chars() {
            if tokens.len() >= MAX_OSC51_TOKENS {
                break;
            }
            if escape {
                current.push(ch);
                escape = false;
                has_token = true;
            } else if ch == '\\' && in_quotes {
                escape = true;
            } else if ch == '"' {
                in_quotes = !in_quotes;
                has_token = true;
            } else if ch.is_whitespace() && !in_quotes {
                if has_token {
                    tokens.push(std::mem::take(&mut current));
                    has_token = false;
                }
            } else {
                current.push(ch);
                has_token = true;
            }
        }
        if has_token && tokens.len() < MAX_OSC51_TOKENS {
            tokens.push(current);
        }
        tokens
    }

    fn handle_osc_9(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        let sender = match self.event_sender {
            Some(ref s) => s,
            None => return false,
        };

        // OSC 9;4;<state>[;<progress>] — ConEmu / Windows Terminal / Ghostty progress bar
        if let Some(rest) = payload.strip_prefix("4;") {
            let mut parts = rest.split(';');
            if let Some(state_num) = parts.next().and_then(|s| s.parse::<u32>().ok()) {
                let pct = parts.next().and_then(|s| s.parse::<u32>().ok());
                sender.send(TermEvent::Progress(ProgressState::parse(state_num, pct)));
                return true;
            }
        }

        // OSC 9;9;<path> — Windows Terminal / ConEmu current working directory
        if let Some(path) = payload.strip_prefix("9;") {
            if !path.is_empty() {
                sender.send(TermEvent::WorkingDirectoryChanged(path.to_string()));
                return true;
            }
        }

        sender.send(TermEvent::Notification(DesktopNotification {
            title: None,
            body: payload.to_string(),
            urgency: NotificationUrgency::Normal,
        }));
        true
    }

    /// Kitty clipboard protocol: `5522;key=value:...;payload`.  Packets are
    /// consumed, never taken for OSC 52 data, and requests report ENOSYS.
    /// The plain `5522;c;<base64>` form is still handled like OSC 52.
    fn handle_osc_5522(&mut self) -> bool {
        let metadata = self.osc_payload.split(|&b| b == b';').next().unwrap_or(&[]);
        if !metadata.contains(&b'=') {
            return self.handle_osc_52();
        }
        let field = |name: &[u8]| {
            metadata.split(|&b| b == b':').find_map(|kv| {
                let value = kv.strip_prefix(name)?;
                is_harmless_id(value).then(|| String::from_utf8_lossy(value).into_owned())
            })
        };
        let request = field(b"type=").filter(|t| t == "read" || t == "write");
        if let (Some(request), Some(sender)) = (request, &self.event_sender) {
            let id = field(b"id=").map_or(String::new(), |id| format!(":id={id}"));
            sender.send(TermEvent::TerminalReply(format!(
                "\x1b]5522;type={request}:status=ENOSYS{id}\x1b\\"
            )));
        }
        true
    }

    fn handle_osc_52(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        let parts: Vec<&str> = payload.splitn(2, ';').collect();
        let Some(&data) = parts.get(1) else {
            // Malformed OSC 52 without second ';' field must NOT wipe clipboard.
            return false;
        };

        let selection = ClipboardSelection::from_str(parts[0]);

        if let Some(ref sender) = self.event_sender {
            if data == "?" {
                sender.send(TermEvent::ClipboardQuery(selection));
            } else if data.is_empty() {
                sender.send(TermEvent::ClipboardSet {
                    selection,
                    data: String::new(),
                });
            } else {
                // Tolerate embedded ASCII whitespace (e.g. `base64` without `-w 0`)
                // and missing `=` padding from tmux/osc52.sh clients.
                let raw_slice: std::borrow::Cow<'_, str> =
                    if data.bytes().any(|b| b.is_ascii_whitespace()) {
                        std::borrow::Cow::Owned(
                            data.chars().filter(|c| !c.is_ascii_whitespace()).collect(),
                        )
                    } else {
                        std::borrow::Cow::Borrowed(data)
                    };
                let decoded_res = if raw_slice.len() % 4 != 0 && !raw_slice.contains('=') {
                    base64_simd::STANDARD_NO_PAD.decode_to_vec(raw_slice.as_ref())
                } else {
                    BASE64.decode_to_vec(raw_slice.as_ref())
                };
                match decoded_res {
                    Ok(decoded) => {
                        if let Ok(text) = String::from_utf8(decoded) {
                            sender.send(TermEvent::ClipboardSet {
                                selection,
                                data: text,
                            });
                        }
                    }
                    Err(_) => {
                        // Consume malformed OSC 52 without leaking raw sequence to backend.
                    }
                }
            }
            true
        } else {
            false
        }
    }

    fn handle_osc_1337(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s.to_string(),
            Err(_) => return false,
        };

        if let Some(rest) = payload.strip_prefix("File=") {
            return self.handle_iterm2_file(rest);
        }

        if let Some(rest) = payload.strip_prefix("SetBadgeFormat=") {
            return self.handle_iterm2_badge(rest);
        }

        // Backends do not know the font.
        if payload == "ReportCellSize" {
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::WindowSizeQuery(1337));
            }
            return true;
        }

        if payload == "ClearScrollback" {
            self.clear_scrollback_seen = true;
            self.screen_marks
                .push((self.passthrough.len(), ScreenMark::ClearScrollback));
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::ScrollbackClear);
                return true;
            }
        }

        if let Some(rest) = payload.strip_prefix("CurrentDir=") {
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::DirectoryChanged(rest.to_string()));
                return true;
            }
        }

        if let Some(rest) = payload.strip_prefix("SetUserVar=") {
            return self.handle_iterm2_user_var(rest);
        }

        if let Some(rest) = payload.strip_prefix("RequestAttention=") {
            return self.handle_iterm2_attention(rest);
        }

        false
    }

    fn handle_iterm2_file(&mut self, params_and_data: &str) -> bool {
        let parts: Vec<&str> = params_and_data.splitn(2, ':').collect();
        if parts.len() != 2 {
            return false;
        }

        let params_str = parts[0];
        let base64_data = parts[1];

        let mut name: Option<String> = None;
        let mut width: Option<ImageDimension> = None;
        let mut height: Option<ImageDimension> = None;
        let mut preserve_aspect_ratio = true;
        let mut inline = true;
        let mut size: Option<u64> = None;

        for param in params_str.split(';') {
            if let Some((key, value)) = param.split_once('=') {
                match key {
                    "name" => {
                        if let Ok(decoded) = BASE64.decode_to_vec(value) {
                            name = String::from_utf8(decoded).ok();
                        }
                    }
                    "width" => width = ImageDimension::parse(value),
                    "height" => height = ImageDimension::parse(value),
                    "preserveAspectRatio" => preserve_aspect_ratio = value != "0",
                    "inline" => inline = value == "1",
                    "size" => size = value.parse().ok(),
                    _ => {}
                }
            }
        }

        let data = match BASE64.decode_to_vec(base64_data) {
            Ok(d) => d,
            Err(_) => return false,
        };

        if data.len() > self.image_limits.max_image_size {
            return false;
        }

        if self.event_sender.is_none() {
            return false;
        }

        let (event_data, source) = if inline {
            if data.len() > self.image_limits.inline_threshold {
                let mut builder = ChunkedImageBuilder::new(0, self.image_limits.clone());
                if builder.add_chunk(&data).is_err() {
                    return false;
                }
                // Drop raw Vec<u8> once persisted to TempFile so large images do not
                // occupy both RAM and disk simultaneously in copy mode (R19-H01).
                (Vec::new(), Some(builder.finalize()))
            } else {
                let src = ImageSource::Inline(data.clone());
                (data, Some(src))
            }
        } else {
            (data, None)
        };

        if let Some(ref sender) = self.event_sender {
            if inline {
                let delivered = sender.deliver(TermEvent::InlineImage(InlineImage {
                    name,
                    width,
                    height,
                    preserve_aspect_ratio,
                    data: event_data,
                    source,
                }));
                if delivered {
                    self.screen_marks
                        .push((self.passthrough.len(), ScreenMark::ImagePlaced));
                    self.track_images = true;
                }
            } else {
                sender.send(TermEvent::FileTransfer(FileTransfer {
                    name: name.unwrap_or_else(|| "download".to_string()),
                    size,
                    data: event_data,
                    inline: false,
                }));
            }
            true
        } else {
            false
        }
    }

    fn handle_iterm2_badge(&mut self, base64_format: &str) -> bool {
        if let Ok(decoded) = BASE64.decode_to_vec(base64_format) {
            if let Ok(format) = String::from_utf8(decoded) {
                if let Some(ref sender) = self.event_sender {
                    sender.send(TermEvent::BadgeChanged(format));
                    return true;
                }
            }
        }
        false
    }

    fn handle_iterm2_user_var(&mut self, params: &str) -> bool {
        if let Some((name, base64_value)) = params.split_once('=') {
            if let Ok(decoded) = BASE64.decode_to_vec(base64_value) {
                if let Ok(value) = String::from_utf8(decoded) {
                    if let Some(ref sender) = self.event_sender {
                        sender.send(TermEvent::UserVarChanged {
                            name: name.to_string(),
                            value,
                        });
                        return true;
                    }
                }
            }
        }
        false
    }

    fn handle_iterm2_attention(&mut self, value: &str) -> bool {
        if let Some(ref sender) = self.event_sender {
            let request = match value {
                "yes" | "true" | "1" => true,
                "fireworks" => true,
                _ => false,
            };
            sender.send(TermEvent::AttentionRequest(request));
            true
        } else {
            false
        }
    }

    fn handle_osc_99_audio(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.osc_payload) {
            Ok(s) => s,
            Err(_) => return false,
        };

        // 1. Audio transfer format: `name=...;type=...:<base64>`
        if let Some((params_str, base64_data)) = payload.split_once(':') {
            let mut name: Option<String> = None;
            let mut mime_type: Option<String> = None;
            let mut is_audio = false;

            for param in params_str.split(';') {
                if let Some((key, value)) = param.split_once('=') {
                    match key {
                        "name" => {
                            is_audio = true;
                            if let Ok(decoded) = BASE64.decode_to_vec(value) {
                                name = String::from_utf8(decoded).ok();
                            }
                        }
                        "type" => {
                            is_audio = true;
                            mime_type = Some(value.to_string());
                        }
                        _ => {}
                    }
                }
            }

            if is_audio {
                if let Ok(data) = BASE64.decode_to_vec(base64_data) {
                    if let Some(ref sender) = self.event_sender {
                        sender.send(TermEvent::AudioData(AudioData {
                            name,
                            mime_type,
                            data,
                        }));
                        return true;
                    }
                }
                return false;
            }
        }

        // 2. Kitty Desktop Notification format: `<k=v:k=v>;<payload>`
        match payload.split_once(';') {
            Some((keys, text)) => {
                let (keys, text) = (keys.to_string(), text.to_string());
                self.handle_kitty_notification(&keys, &text)
            }
            None => false,
        }
    }

    /// Collect a notification of Kitty, whose title and body come in parts with the
    /// same id until one without `d=0`.
    fn handle_kitty_notification(&mut self, keys: &str, text: &str) -> bool {
        // More is not shown, and must not add up.
        const MAX_TEXT_BYTES: usize = 64 * 1024;
        const MAX_UNFINISHED: usize = 8;
        let (mut id, mut kind, mut done, mut encoded) = ("", "title", true, false);
        let mut urgency = None;
        for (key, value) in keys.split(':').filter_map(|key| key.split_once('=')) {
            match key {
                "i" => id = value,
                "p" => kind = value,
                "d" => done = value != "0",
                "e" => encoded = value == "1",
                "u" => {
                    urgency = Some(match value {
                        "0" => NotificationUrgency::Low,
                        "2" => NotificationUrgency::Critical,
                        _ => NotificationUrgency::Normal,
                    });
                }
                _ => {}
            }
        }
        if kind == "?" {
            if let Some(ref sender) = self.event_sender {
                let id = if is_harmless_id(id.as_bytes()) { format!("i={id}:") } else { String::new() };
                sender.send(TermEvent::TerminalReply(format!(
                    "\x1b]99;{id}p=?;p=title,body:u=0,1,2\x1b\\"
                )));
            }
            return true;
        }
        if matches!(kind, "close" | "alive") {
            return true;
        }
        let text = if encoded {
            match BASE64.decode_to_vec(text) {
                Ok(bytes) => bytes,
                Err(_) => return false,
            }
        } else {
            text.as_bytes().to_vec()
        };
        let unfinished = self.kitty_notifications.iter().position(|other| other.id == id);
        let mut notification = match unfinished {
            Some(index) => self.kitty_notifications.remove(index),
            None => KittyNotification { id: id.to_string(), ..Default::default() },
        };
        let part = match kind {
            "title" => Some(&mut notification.title),
            "body" => Some(&mut notification.body),
            // Icons, buttons and sounds.
            _ => None,
        };
        if let Some(part) = part.filter(|part| part.len() + text.len() <= MAX_TEXT_BYTES) {
            part.extend_from_slice(&text);
        }
        if let Some(urgency) = urgency {
            notification.urgency = urgency;
        }
        if !done {
            if self.kitty_notifications.len() >= MAX_UNFINISHED {
                self.kitty_notifications.remove(0);
            }
            self.kitty_notifications.push(notification);
            return true;
        }
        let KittyNotification { title, body, urgency, .. } = notification;
        if !title.is_empty() || !body.is_empty() {
            if let Some(ref sender) = self.event_sender {
                sender.send(TermEvent::Notification(DesktopNotification {
                    title: (!title.is_empty())
                        .then(|| String::from_utf8_lossy(&title).into_owned()),
                    body: String::from_utf8_lossy(&body).into_owned(),
                    urgency,
                }));
            }
        }
        true
    }

    fn pass_through_osc_raw(&mut self) {
        self.passthrough.push(0x1B);
        self.passthrough.push(b']');
        if self.osc_param > 0 {
            for c in self.osc_param.to_string().bytes() {
                self.passthrough.push(c);
            }
        }
    }

    fn pass_through_osc_complete(&mut self) {
        self.passthrough.push(0x1B);
        self.passthrough.push(b']');
        for c in self.osc_param.to_string().bytes() {
            self.passthrough.push(c);
        }
        if !self.osc_payload.is_empty() {
            self.passthrough.push(b';');
            self.passthrough.extend_from_slice(&self.osc_payload);
        }
        self.passthrough.push(0x07);
    }

    fn handle_apc_start(&mut self, byte: u8) {
        if byte == 0x1B {
            self.state = ParserState::ApcEscape;
        } else if byte == 0x18 || byte == 0x1A {
            self.apc_overflowed = false;
            self.overflow_utf8_cont = 0;
            Self::clear_and_shrink_payload(&mut self.apc_payload);
            self.state = ParserState::Ground;
        } else if byte == 0x9C || byte == 0x07 {
            self.handle_apc_complete();
            self.state = ParserState::Ground;
        } else {
            self.apc_overflowed = false;
            self.overflow_utf8_cont = 0;
            self.apc_payload.push(byte);
            self.state = ParserState::ApcPayload;
        }
    }

    fn handle_apc_payload(&mut self, byte: u8) {
        match byte {
            0x1B => {
                if self.apc_overflowed {
                    self.overflow_utf8_cont = 0;
                }
                self.state = ParserState::ApcEscape;
            }
            0x18 | 0x1A => {
                // ECMA-48 CAN/SUB immediately aborts an in-progress APC sequence
                self.apc_overflowed = false;
                self.overflow_utf8_cont = 0;
                Self::clear_and_shrink_payload(&mut self.apc_payload);
                self.state = ParserState::Ground;
            }
            0x07 => {
                if !self.apc_overflowed {
                    self.handle_apc_complete();
                }
                self.apc_overflowed = false;
                self.overflow_utf8_cont = 0;
                Self::clear_and_shrink_payload(&mut self.apc_payload);
                self.state = ParserState::Ground;
            }
            0x9C if (!self.apc_overflowed && !Self::is_utf8_continuation_in(&self.apc_payload))
                || (self.apc_overflowed && self.overflow_utf8_cont == 0) =>
            {
                if !self.apc_overflowed {
                    self.handle_apc_complete();
                }
                self.apc_overflowed = false;
                self.overflow_utf8_cont = 0;
                Self::clear_and_shrink_payload(&mut self.apc_payload);
                self.state = ParserState::Ground;
            }
            _ => {
                if self.apc_overflowed {
                    self.update_overflow_utf8(byte);
                    return;
                }
                if self.apc_payload.len() >= MAX_APC_PAYLOAD_LEN {
                    self.overflow_utf8_cont = Self::remaining_utf8_cont_in(&self.apc_payload);
                    Self::clear_and_shrink_payload(&mut self.apc_payload);
                    self.apc_overflowed = true;
                    self.update_overflow_utf8(byte);
                } else {
                    self.apc_payload.push(byte);
                }
            }
        }
    }

    fn handle_apc_escape(&mut self, byte: u8) {
        if byte == b'\\' || byte == 0x07 || byte == 0x9C {
            if !self.apc_overflowed {
                self.handle_apc_complete();
            }
            self.apc_overflowed = false;
            self.overflow_utf8_cont = 0;
            Self::clear_and_shrink_payload(&mut self.apc_payload);
            self.state = ParserState::Ground;
        } else if byte == 0x18 || byte == 0x1A {
            self.apc_overflowed = false;
            self.overflow_utf8_cont = 0;
            Self::clear_and_shrink_payload(&mut self.apc_payload);
            self.state = ParserState::Ground;
        } else if byte == 0x1B {
            if self.apc_overflowed {
                return;
            }
            if self.apc_payload.len() + 1 > MAX_APC_PAYLOAD_LEN {
                Self::clear_and_shrink_payload(&mut self.apc_payload);
                self.apc_overflowed = true;
                self.overflow_utf8_cont = 0;
            } else {
                self.apc_payload.push(0x1B);
            }
        } else if self.apc_overflowed {
            self.update_overflow_utf8(byte);
            self.state = ParserState::ApcPayload;
        } else if self.apc_payload.len() + 2 > MAX_APC_PAYLOAD_LEN {
            Self::clear_and_shrink_payload(&mut self.apc_payload);
            self.apc_overflowed = true;
            self.overflow_utf8_cont = 0;
            self.update_overflow_utf8(byte);
            self.state = ParserState::ApcPayload;
        } else {
            self.apc_payload.push(0x1B);
            self.apc_payload.push(byte);
            self.state = ParserState::ApcPayload;
        }
    }

    fn handle_apc_complete(&mut self) {
        if self.apc_payload.starts_with(b"G") {
            if !self.handle_kitty_graphics_apc() {
                self.pass_through_apc();
            }
        } else {
            self.pass_through_apc();
        }
    }

    fn merge_kitty_chunk_meta(saved: &mut KittyImage, chunk: &KittyImage) {
        saved.quiet = saved.quiet.max(chunk.quiet);
        saved.placeholder |= chunk.placeholder;
        if saved.base_frame.is_none() {
            saved.base_frame = chunk.base_frame;
        }
        if saved.frame_number.is_none() {
            saved.frame_number = chunk.frame_number;
        }
        if saved.placement_id.is_none() {
            saved.placement_id = chunk.placement_id;
        }
    }

    fn handle_kitty_graphics_apc(&mut self) -> bool {
        let payload = match std::str::from_utf8(&self.apc_payload[1..]) {
            Ok(s) => s,
            Err(_) => return false,
        };

        let parts: Vec<&str> = payload.splitn(2, ';').collect();
        let params_str = parts.first().unwrap_or(&"");
        let base64_data = parts.get(1).unwrap_or(&"");

        let mut image = KittyImage {
            action: KittyImageAction::default(),
            image_id: None,
            image_number: None,
            placement_id: None,
            format: KittyImageFormat::default(),
            transmission: KittyTransmission::default(),
            compression: KittyCompression::default(),
            width: None,
            height: None,
            x_offset: None,
            y_offset: None,
            data: Vec::new(),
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

        for param in params_str.split(',') {
            if let Some((key, value)) = param.split_once('=') {
                if key == "a" {
                    image.action = match value {
                        "t" => KittyImageAction::Transmit,
                        "T" => KittyImageAction::TransmitAndDisplay,
                        "q" => KittyImageAction::Query,
                        "p" => KittyImageAction::Display,
                        "d" => KittyImageAction::Delete,
                        "f" => KittyImageAction::TransmitAnimation,
                        "a" => KittyImageAction::AnimationControl,
                        "c" => KittyImageAction::Compose,
                        _ => KittyImageAction::Transmit,
                    };
                    break;
                }
            }
        }

        let mut delete_selector = None;
        for param in params_str.split(',') {
            if let Some((key, value)) = param.split_once('=') {
                match key {
                    "a" => {}
                    "d" => delete_selector = value.chars().next(),
                    "q" => image.quiet = value.parse().unwrap_or(0),
                    "i" => image.image_id = value.parse().ok(),
                    "I" => image.image_number = value.parse().ok(),
                    "p" => image.placement_id = value.parse().ok(),
                    "f" => {
                        image.format = match value {
                            "24" => KittyImageFormat::Rgb,
                            "32" => KittyImageFormat::Rgba,
                            "100" => KittyImageFormat::Png,
                            _ => KittyImageFormat::Rgba,
                        }
                    }
                    "t" => {
                        image.transmission = match value {
                            "d" => KittyTransmission::Direct,
                            "f" => KittyTransmission::File,
                            "t" => KittyTransmission::TempFile,
                            "s" => KittyTransmission::SharedMemory,
                            _ => KittyTransmission::Direct,
                        }
                    }
                    "o" => {
                        image.compression = match value {
                            "z" => KittyCompression::Zlib,
                            _ => KittyCompression::None,
                        }
                    }
                    "s" => {
                        if image.action == KittyImageAction::AnimationControl {
                            image.anim_state = value.parse().ok();
                        } else {
                            image.width = value.parse().ok();
                        }
                    }
                    "v" => {
                        if image.action == KittyImageAction::AnimationControl {
                            image.loop_count = value.parse().ok();
                        } else {
                            image.height = value.parse().ok();
                        }
                    }
                    "x" => {
                        if image.action == KittyImageAction::Compose {
                            image.src_x = value.parse().ok();
                        } else {
                            image.x_offset = value.parse().ok();
                        }
                    }
                    "y" => {
                        if image.action == KittyImageAction::Compose {
                            image.src_y = value.parse().ok();
                        } else {
                            image.y_offset = value.parse().ok();
                        }
                    }
                    "m" => image.more_data = value == "1",
                    "S" => image.shm_size = value.parse().ok(),
                    "O" => image.shm_offset = value.parse().ok(),
                    "r" => {
                        if image.action == KittyImageAction::Compose {
                            image.src_frame = value.parse().ok();
                        } else {
                            image.frame_number = value.parse().ok();
                        }
                    }
                    "c" => {
                        if image.action == KittyImageAction::Compose
                            || image.action == KittyImageAction::AnimationControl
                        {
                            image.dst_frame = value.parse().ok();
                        } else {
                            image.base_frame = value.parse().ok();
                        }
                    }
                    "z" => image.frame_gap = value.parse().ok(),
                    "U" => image.placeholder = value == "1",
                    "Y" => {
                        if image.action == KittyImageAction::Compose {
                            image.dst_y = value.parse().ok();
                        } else {
                            image.background_color = value.parse().ok();
                        }
                    }
                    "X" => {
                        if image.action == KittyImageAction::Compose {
                            image.dst_x = value.parse().ok();
                        } else {
                            image.compose_mode = value.parse().ok();
                        }
                    }
                    "w" => image.compose_width = value.parse().ok(),
                    "h" => image.compose_height = value.parse().ok(),
                    "C" => image.compose_mode = value.parse().ok(),
                    _ => {}
                }
            }
        }

        let numbered_id = image
            .image_number
            .and_then(|number| self.kitty_numbers.get(&number).copied());
        if let (KittyImageAction::Delete, Some(selector)) = (image.action, delete_selector) {
            // By number is by the id of the newest image with it.
            let selector = match selector {
                'n' | 'N' => {
                    image.image_id = numbered_id;
                    if selector == 'n' { 'i' } else { 'I' }
                }
                other => other,
            };
            // Lowercase removes placements only; uppercase also frees the data,
            // which other placements still need if only one of them goes.
            let one_placement = matches!(selector, 'i' | 'I')
                && image.placement_id.is_some_and(|placement| placement > 0);
            image.free_data = selector.is_ascii_uppercase() && !one_placement;
            match (selector, image.image_id) {
                ('A', _) => {
                    self.kitty_ids.clear();
                    self.kitty_numbers.clear();
                }
                ('I', Some(id)) if image.free_data => {
                    self.kitty_ids.remove(&id);
                    self.kitty_numbers.retain(|_, other| *other != id);
                }
                _ => {}
            }
            match selector {
                'a' | 'A' => {
                    image.image_id = None;
                    image.image_number = None;
                    image.placement_id = None;
                }
                // No image has the id 0.
                'i' | 'I' if image.image_id.is_some_and(|id| id > 0) => {}
                'r' | 'R' => {
                    // Emacs keeps far fewer images.
                    const MAX_IDS: usize = 1024;
                    let (first, last) = (image.x_offset.unwrap_or(1), image.y_offset.unwrap_or(0));
                    let ids = self.kitty_ids.keys().copied();
                    let ids: Vec<u32> =
                        ids.filter(|id| (first..=last).contains(id)).take(MAX_IDS).collect();
                    for id in ids {
                        if image.free_data {
                            self.kitty_ids.remove(&id);
                            self.kitty_numbers.retain(|_, other| *other != id);
                        }
                        if let Some(ref sender) = self.event_sender {
                            sender.send(TermEvent::KittyImage(KittyImage {
                                image_id: Some(id),
                                image_number: None,
                                placement_id: None,
                                source: Some(ImageSource::Inline(Vec::new())),
                                ..image.clone()
                            }));
                        }
                    }
                    return true;
                }
                _ => {
                    // Cells count from 1.
                    let cell = |n: Option<u32>| n?.checked_sub(1)?.try_into().ok();
                    let (column, row) = (cell(image.x_offset), cell(image.y_offset));
                    let z = Some(image.frame_gap.unwrap_or(0));
                    let any = KittyDeletion::default();
                    let deletion = match selector.to_ascii_lowercase() {
                        'c' => KittyDeletion { at_cursor: true, ..any },
                        'p' if column.is_some() && row.is_some() => {
                            KittyDeletion { column, row, ..any }
                        }
                        'q' if column.is_some() && row.is_some() => {
                            KittyDeletion { column, row, z, ..any }
                        }
                        'x' if column.is_some() => KittyDeletion { column, ..any },
                        'y' if row.is_some() => KittyDeletion { row, ..any },
                        'z' => KittyDeletion { z, ..any },
                        // Frames, or something is missing. This must not delete everything.
                        _ => return true,
                    };
                    self.screen_marks
                        .push((self.passthrough.len(), ScreenMark::ImagesDeleted(deletion)));
                    return true;
                }
            }
        }
        let has_id = image.image_id.is_some_and(|id| id > 0);
        if let (KittyImageAction::Display, false, Some(number)) =
            (image.action, has_id, image.image_number)
        {
            if numbered_id.is_none() {
                if let (true, Some(sender)) = (image.quiet < 2, &self.event_sender) {
                    sender.send(TermEvent::TerminalReply(format!(
                        "\x1b_GI={number};ENOENT:image not found\x1b\\"
                    )));
                }
                return true;
            }
            image.image_id = numbered_id;
        }

        let mut base64_error = false;
        let decoded_data = if !base64_data.is_empty() {
            match BASE64.decode_to_vec(base64_data) {
                Ok(v) => Some(v),
                Err(_) => {
                    base64_error = true;
                    None
                }
            }
        } else {
            None
        };

        let is_transmit_action = matches!(
            image.action,
            KittyImageAction::Transmit
                | KittyImageAction::TransmitAndDisplay
                | KittyImageAction::TransmitAnimation
        );

        // If a previous chunked transfer was rejected by MAX_INFLIGHT_KITTY_CHUNKS,
        // drop its continuation chunks (both anonymous and explicit-ID matching the
        // rejected ID) until m=0 so they cannot leak a partial image or drop the next
        // unrelated anonymous image.
        if let Some(discard_id) = self.kitty_chunk_discarding_id {
            let explicit_id = (image.image_id.unwrap_or(0), image.image_number.unwrap_or(0));
            let is_anonymous = image.image_id.is_none() && image.image_number.is_none();
            if is_transmit_action && (is_anonymous || explicit_id == discard_id) {
                if !image.more_data {
                    self.kitty_chunk_discarding_id = None;
                }
                return true;
            }
        }

        // Per Kitty Graphics Protocol, continuation chunks (m=1/m=0) omit `i=<id>`.
        // Only transmit actions without explicit `i=` or `I=` inherit `active_kitty_chunk_id`
        // so interleaved Delete/Query/Display commands or `I=` uploads never hijack an
        // in-flight chunked transfer or collide with anonymous `(0, 0)` transfers.
        let id = if is_transmit_action && image.image_id.is_none() && image.image_number.is_none() {
            self.active_kitty_chunk_id.unwrap_or((0, 0))
        } else {
            (image.image_id.unwrap_or(0), image.image_number.unwrap_or(0))
        };

        if image.more_data && is_transmit_action {
            // Cap concurrent in-flight chunked transfers and evict stale
            // incomplete m=1 transfers (>30s idle) so abandoned TempFiles are
            // deleted and slots are never permanently exhausted.
            const MAX_INFLIGHT_KITTY_CHUNKS: usize = 64;
            const KITTY_CHUNK_TTL: std::time::Duration = std::time::Duration::from_secs(30);
            let now = std::time::Instant::now();
            if !self.kitty_image_chunks.is_empty() {
                let expired_ids: Vec<(u32, u32)> = self
                    .kitty_image_chunk_times
                    .iter()
                    .filter(|(k, ts)| **k != id && now.duration_since(**ts) >= KITTY_CHUNK_TTL)
                    .map(|(&k, _)| k)
                    .collect();
                for stale_id in expired_ids {
                    self.kitty_image_chunks.remove(&stale_id);
                    self.kitty_image_meta.remove(&stale_id);
                    self.kitty_image_chunk_times.remove(&stale_id);
                    if self.active_kitty_chunk_id == Some(stale_id) {
                        self.active_kitty_chunk_id = None;
                    }
                }
            }
            if !self.kitty_image_chunks.contains_key(&id)
                && self.kitty_image_chunks.len() >= MAX_INFLIGHT_KITTY_CHUNKS
            {
                self.active_kitty_chunk_id = None;
                self.kitty_chunk_discarding_id = Some(id);
                return true;
            }
            self.kitty_chunk_discarding_id = None;
            self.active_kitty_chunk_id = Some(id);
            self.kitty_image_chunk_times.insert(id, now);
            // Preserve first-chunk metadata (action, format, width, height, placement)
            // because Kitty continuation chunks (m=1/m=0) omit header keys, while also
            // merging late U=1/c/r/p/quiet metadata sent on intermediate chunks.
            self.kitty_image_meta
                .entry(id)
                .and_modify(|saved| Self::merge_kitty_chunk_meta(saved, &image))
                .or_insert_with(|| image.clone());
            let builder = self
                .kitty_image_chunks
                .entry(id)
                .or_insert_with(|| ChunkedImageBuilder::new(id.0 ^ id.1, self.image_limits.clone()));
            if base64_error {
                let _ = builder.reject("Invalid base64 in Kitty graphics chunk".to_string());
                return true;
            }
            if let Some(data) = decoded_data {
                let _ = builder.add_chunk(&data);
            }
            return true;
        }

        let mut pending_builder = if is_transmit_action {
            if self.active_kitty_chunk_id == Some(id) {
                self.active_kitty_chunk_id = None;
            }
            // Restore saved first-chunk metadata when completing a chunked transfer (m=0).
            if let Some(mut saved_meta) = self.kitty_image_meta.remove(&id) {
                saved_meta.more_data = false;
                Self::merge_kitty_chunk_meta(&mut saved_meta, &image);
                image = saved_meta;
            }
            self.kitty_image_chunk_times.remove(&id);
            // Always remove any in-flight chunk builder on m=0 (even for SharedMemory/File/TempFile).
            self.kitty_image_chunks.remove(&id)
        } else {
            None
        };

        let mut decoded_data = decoded_data;
        let source = if image.action == KittyImageAction::Query && base64_error {
            ImageSource::Rejected {
                reason: "Invalid base64 in Kitty graphics payload".to_string(),
            }
        } else if image.action == KittyImageAction::Query
            && !matches!(image.transmission, KittyTransmission::Direct)
        {
            // The medium cannot be confirmed without opening it (see below), and
            // a remote client would pick a path this host does not have.
            ImageSource::Rejected {
                reason: "only direct transmission can be queried".to_string(),
            }
        } else if !is_transmit_action {
            // Non-transmit actions (Query/Display/Delete/Animate/Compose) must never
            // read/unlink external files or POSIX shared memory segments.
            ImageSource::Inline(Vec::new())
        } else if base64_error && !matches!(image.transmission, KittyTransmission::Direct) {
            // Reject invalid base64 on non-Direct (t=s/t=f/t=t) final chunks so a
            // truncated path/shm prefix is never opened.
            ImageSource::Rejected {
                reason: "Invalid base64 in Kitty graphics payload".to_string(),
            }
        } else {
            // For chunked non-Direct transfers (t=s/t=f/t=t), reassemble the path/shm name
            // from pending_builder + final chunk instead of discarding earlier chunks.
            let combined_non_direct = if !matches!(image.transmission, KittyTransmission::Direct) {
                if let Some(mut builder) = pending_builder.take() {
                    if let Some(chunk) = decoded_data.take() {
                        let _ = builder.add_chunk(&chunk);
                    }
                    let finalized = builder.finalize();
                    let read_res = finalized.read_data_with_limit(4096).ok();
                    if let ImageSource::TempFile(ref p) = finalized {
                        let _ = std::fs::remove_file(p);
                    }
                    read_res
                } else {
                    decoded_data.take()
                }
            } else {
                None
            };
            match image.transmission {
                KittyTransmission::SharedMemory => {
                    if let Some(name_bytes) = combined_non_direct {
                        if let Ok(name) = String::from_utf8(name_bytes) {
                            let shm_source = ImageSource::SharedMemory {
                                name,
                                offset: image.shm_offset.unwrap_or(0),
                                size: image.shm_size.unwrap_or(0),
                            };
                            match shm_source.read_data_with_limit(self.image_limits.max_image_size)
                            {
                                Ok(data) => {
                                    if data.len() > self.image_limits.inline_threshold {
                                        let mut builder =
                                            ChunkedImageBuilder::new(id.0 ^ id.1, self.image_limits.clone());
                                        let _ = builder.add_chunk(&data);
                                        builder.finalize()
                                    } else {
                                        ImageSource::Inline(data)
                                    }
                                }
                                Err(e) => ImageSource::Rejected {
                                    reason: format!("Failed to read shared memory: {}", e),
                                },
                            }
                        } else {
                            ImageSource::Rejected {
                                reason: "Invalid shared memory name encoding".to_string(),
                            }
                        }
                    } else {
                        ImageSource::Rejected {
                            reason: "Missing shared memory name".to_string(),
                        }
                    }
                }
                t @ (KittyTransmission::File | KittyTransmission::TempFile) => {
                    if let Some(path_bytes) = combined_non_direct {
                    if let Ok(path_str) = String::from_utf8(path_bytes) {
                        let path_buf = std::path::PathBuf::from(&path_str);
                        // Validate temp-directory confinement BEFORE reading to prevent
                        // untrusted terminal output from exfiltrating arbitrary local files.
                        let has_parent_dir = path_buf
                            .components()
                            .any(|c| matches!(c, std::path::Component::ParentDir));
                        let parent_in_temp = !has_parent_dir
                            && path_buf
                                .parent()
                                .and_then(|p| std::fs::canonicalize(p).ok())
                                .map(|canon_parent| {
                                    let roots = [
                                        std::fs::canonicalize(std::env::temp_dir()).ok(),
                                        std::fs::canonicalize("/tmp").ok(),
                                        std::fs::canonicalize("/dev/shm").ok(),
                                    ];
                                    roots.iter().flatten().any(|r| canon_parent.starts_with(r))
                                })
                                .unwrap_or(false);
                        let is_regular_leaf = std::fs::symlink_metadata(&path_buf)
                            .map(|m| m.file_type().is_file())
                            .unwrap_or(false);
                        let is_safe_temp = path_str.contains("tty-graphics-protocol")
                            && parent_in_temp
                            && is_regular_leaf;
                        let allowed_to_read = if t == KittyTransmission::TempFile {
                            is_safe_temp
                        } else {
                            parent_in_temp && is_regular_leaf
                        };
                        if !allowed_to_read {
                            ImageSource::Rejected {
                                reason: "Refusing to read Kitty graphics file outside safe temp directory"
                                    .to_string(),
                            }
                        } else {
                            let file_source = ImageSource::LocalFile(path_buf.clone());
                            match file_source.read_data_with_limit(self.image_limits.max_image_size)
                            {
                                Ok(data) => {
                                    if t == KittyTransmission::TempFile && is_safe_temp {
                                        let _ = std::fs::remove_file(&path_buf);
                                    }
                                    if data.len() > self.image_limits.inline_threshold {
                                        let mut builder =
                                            ChunkedImageBuilder::new(id.0 ^ id.1, self.image_limits.clone());
                                        let _ = builder.add_chunk(&data);
                                        builder.finalize()
                                    } else {
                                        ImageSource::Inline(data)
                                    }
                                }
                                Err(e) => ImageSource::Rejected {
                                    reason: format!("Failed to read file: {}", e),
                                },
                            }
                        }
                    } else {
                        ImageSource::Rejected {
                            reason: "Invalid file path encoding".to_string(),
                        }
                    }
                } else {
                    ImageSource::Rejected {
                        reason: "Missing file path".to_string(),
                    }
                }
            }
            KittyTransmission::Direct => {
                if base64_error {
                    ImageSource::Rejected {
                        reason: "Invalid base64 in Kitty graphics payload".to_string(),
                    }
                } else if let Some(mut builder) = pending_builder {
                    if let Some(data) = decoded_data {
                        let _ = builder.add_chunk(&data);
                    }
                    builder.finalize()
                } else if let Some(data) = decoded_data {
                    if data.len() > self.image_limits.inline_threshold {
                        let mut builder = ChunkedImageBuilder::new(id.0 ^ id.1, self.image_limits.clone());
                        let _ = builder.add_chunk(&data);
                        builder.finalize()
                    } else {
                        ImageSource::Inline(data)
                    }
                } else {
                    ImageSource::Inline(Vec::new())
                }
            }
        }
        };

        if let ImageSource::Inline(ref data) = source {
            image.data = data.clone();
        }
        image.source = Some(source);

        if let Some(ref sender) = self.event_sender {
            let rejected = matches!(image.source, Some(ImageSource::Rejected { .. }));
            let has_id = image.image_id.is_some_and(|id| id > 0);
            let new_image = matches!(
                image.action,
                KittyImageAction::Transmit | KittyImageAction::TransmitAndDisplay
            );
            if let (true, false, false, Some(number)) =
                (new_image, has_id, rejected, image.image_number.filter(|&n| n > 0))
            {
                let id = loop {
                    let id = GIVEN_KITTY_IDS + self.kitty_ids_given;
                    self.kitty_ids_given = (self.kitty_ids_given + 1) % GIVEN_KITTY_IDS;
                    if !self.kitty_ids.contains_key(&id) {
                        break id;
                    }
                };
                self.kitty_numbers.insert(number, id);
                image.given_id = true;
                image.image_id = Some(id);
            }
            let id = image.image_id.unwrap_or(0);
            if !new_image {
                image.given_id = self.kitty_ids.get(&id).is_some_and(|&given| given);
            }
            let unknown = match image.action {
                KittyImageAction::Transmit | KittyImageAction::TransmitAndDisplay => {
                    if !rejected {
                        self.kitty_ids.insert(id, image.given_id);
                    }
                    false
                }
                KittyImageAction::Display => !self.kitty_ids.contains_key(&id),
                _ => false,
            };
            let shown = !image.placeholder
                && matches!(
                    image.action,
                    KittyImageAction::TransmitAndDisplay | KittyImageAction::Display
                );
            let wants_reply = image.action == KittyImageAction::Query
                || ((id > 0 || image.image_number.is_some_and(|number| number > 0))
                    && matches!(
                        image.action,
                        KittyImageAction::Transmit
                            | KittyImageAction::TransmitAndDisplay
                            | KittyImageAction::Display
                    ));
            let mut reply = None;
            if unknown && id > 0 {
                if image.quiet < 2 {
                    reply = Some(format!(
                        "\x1b_Gi={id};ENOENT:image not found\x1b\\"
                    ));
                }
            } else if wants_reply {
                let id_prefix = match (image.image_id, image.image_number) {
                    (Some(id), Some(num)) if id > 0 && num > 0 => format!("i={},I={}", id, num),
                    (Some(id), _) if id > 0 => format!("i={}", id),
                    (_, Some(num)) if num > 0 => format!("I={}", num),
                    _ => String::new(),
                };
                match &image.source {
                    Some(ImageSource::Rejected { reason }) => {
                        // Per Kitty Graphics spec, q=1 suppresses OK only; q=2 suppresses errors too.
                        if image.quiet < 2 {
                            reply = Some(format!(
                                "\x1b_G{};EINVAL:{}\x1b\\",
                                id_prefix, reason
                            ));
                        }
                    }
                    _ => {
                        if image.quiet == 0 {
                            reply = Some(format!(
                                "\x1b_G{};OK\x1b\\",
                                id_prefix
                            ));
                        }
                    }
                }
            }
            if sender.deliver(TermEvent::KittyImage(image)) && shown {
                self.screen_marks
                    .push((self.passthrough.len(), ScreenMark::ImagePlaced));
                self.track_images = true;
            }
            if let Some(reply) = reply {
                sender.send(TermEvent::TerminalReply(reply));
            }
            true
        } else {
            if let Some(ImageSource::TempFile(ref path)) = image.source {
                let _ = std::fs::remove_file(path);
            }
            false
        }
    }

    fn pass_through_apc(&mut self) {
        self.passthrough.push(0x1B);
        self.passthrough.push(b'_');
        self.passthrough.extend_from_slice(&self.apc_payload);
        self.passthrough.push(0x1B);
        self.passthrough.push(b'\\');
    }

    fn handle_dcs_entry(&mut self, byte: u8) {
        match byte {
            0x1B => self.state = ParserState::DcsEscape,
            0x18 | 0x1A => {
                // ECMA-48 CAN/SUB immediately aborts an in-progress DCS sequence
                self.dcs_payload.clear();
                self.state = ParserState::Ground;
            }
            0x9C if !Self::is_utf8_continuation_in(&self.dcs_payload) => {
                self.handle_dcs_complete();
                self.dcs_payload.clear();
                self.state = ParserState::Ground;
            }
            _ => {
                self.dcs_payload.push(byte);
                self.dcs_overflowed = false;
                self.state = ParserState::DcsParam;
            }
        }
    }

    fn handle_dcs_param(&mut self, byte: u8) {
        match byte {
            0x1B => self.state = ParserState::DcsEscape,
            0x18 | 0x1A => {
                // ECMA-48 CAN/SUB immediately aborts an in-progress DCS sequence
                self.dcs_payload.clear();
                self.state = ParserState::Ground;
            }
            0x9C if !Self::is_utf8_continuation_in(&self.dcs_payload) => {
                self.handle_dcs_complete();
                self.dcs_payload.clear();
                self.state = ParserState::Ground;
            }
            _ => {
                self.dcs_payload.push(byte);
                self.state = ParserState::DcsPayload;
            }
        }
    }

    fn handle_dcs_payload(&mut self, byte: u8) {
        match byte {
            0x1B => {
                if self.dcs_overflowed {
                    self.overflow_utf8_cont = 0;
                }
                self.state = ParserState::DcsEscape;
            }
            0x18 | 0x1A => {
                // ECMA-48 CAN/SUB immediately aborts an in-progress DCS sequence
                self.dcs_overflowed = false;
                self.overflow_utf8_cont = 0;
                Self::clear_and_shrink_payload(&mut self.dcs_payload);
                self.state = ParserState::Ground;
            }
            0x9C if (!self.dcs_overflowed && !Self::is_utf8_continuation_in(&self.dcs_payload))
                || (self.dcs_overflowed && self.overflow_utf8_cont == 0) =>
            {
                if !self.dcs_overflowed {
                    self.handle_dcs_complete();
                }
                self.dcs_overflowed = false;
                self.overflow_utf8_cont = 0;
                Self::clear_and_shrink_payload(&mut self.dcs_payload);
                self.state = ParserState::Ground;
            }
            _ => {
                if self.dcs_overflowed {
                    // Stay in DcsPayload discarding until ST/CAN/SUB while tracking
                    // UTF-8 continuation bytes so 0x9C inside Korean/UTF-8 never terminates.
                    self.update_overflow_utf8(byte);
                } else if self.dcs_payload.len() >= MAX_DCS_PAYLOAD_LEN {
                    self.dcs_overflowed = true;
                    self.overflow_utf8_cont = Self::remaining_utf8_cont_in(&self.dcs_payload);
                    self.update_overflow_utf8(byte);
                    Self::clear_and_shrink_payload(&mut self.dcs_payload);
                } else {
                    self.dcs_payload.push(byte);
                }
            }
        }
    }

    fn handle_dcs_escape(&mut self, byte: u8) {
        if byte == b'\\' || byte == 0x9C {
            if !self.dcs_overflowed {
                self.handle_dcs_complete();
            }
            self.dcs_overflowed = false;
            self.overflow_utf8_cont = 0;
            Self::clear_and_shrink_payload(&mut self.dcs_payload);
            self.state = ParserState::Ground;
        } else if byte == 0x18 || byte == 0x1A {
            self.dcs_overflowed = false;
            self.overflow_utf8_cont = 0;
            Self::clear_and_shrink_payload(&mut self.dcs_payload);
            self.state = ParserState::Ground;
        } else if byte == 0x1B {
            if self.dcs_overflowed {
                // Stay in DcsEscape waiting for '\\'
            } else if self.dcs_payload.len() + 1 > MAX_DCS_PAYLOAD_LEN {
                self.dcs_overflowed = true;
                self.overflow_utf8_cont = 0;
                Self::clear_and_shrink_payload(&mut self.dcs_payload);
            } else {
                self.dcs_payload.push(0x1B);
            }
        } else if self.dcs_overflowed {
            self.update_overflow_utf8(byte);
            self.state = ParserState::DcsPayload;
        } else if self.dcs_payload.len() + 2 > MAX_DCS_PAYLOAD_LEN {
            self.dcs_overflowed = true;
            self.overflow_utf8_cont = 0;
            self.update_overflow_utf8(byte);
            Self::clear_and_shrink_payload(&mut self.dcs_payload);
            self.state = ParserState::DcsPayload;
        } else {
            self.dcs_payload.push(0x1B);
            self.dcs_payload.push(byte);
            self.state = ParserState::DcsPayload;
        }
    }

    fn handle_dcs_complete(&mut self) {
        // Legacy Synchronized Output (iTerm2 / Zellij): DCS =1s (begin) / DCS =2s (end)
        if self.dcs_payload.as_slice() == b"=1s" {
            let expired = self
                .sync_output_since
                .is_some_and(|t| t.elapsed() >= Self::SYNC_OUTPUT_TIMEOUT);
            if !self.sync_output || expired {
                self.sync_output = true;
                self.sync_output_since = Some(std::time::Instant::now());
            }
            return;
        }
        if self.dcs_payload.as_slice() == b"=2s" {
            self.sync_output = false;
            self.sync_output_since = None;
            return;
        }
        if self.is_sixel_sequence() {
            self.handle_sixel();
        } else {
            self.pass_through_dcs();
        }
    }

    fn is_sixel_sequence(&self) -> bool {
        if self.dcs_payload.is_empty() {
            return false;
        }
        let mut i = 0;
        while i < self.dcs_payload.len() {
            let b = self.dcs_payload[i];
            if b == b'q' {
                return true;
            }
            if b.is_ascii_digit() || b == b';' {
                i += 1;
            } else {
                return false;
            }
        }
        false
    }

    fn handle_sixel(&mut self) {
        let payload = &self.dcs_payload;
        let q_pos = payload.iter().position(|&b| b == b'q');
        if q_pos.is_none() {
            self.pass_through_dcs();
            return;
        }

        let sixel_data = &payload[q_pos.unwrap() + 1..];
        if sixel_data.is_empty() {
            self.pass_through_dcs();
            return;
        }

        match self.parse_sixel(sixel_data) {
            Some(image) => {
                if let Some(ref sender) = self.event_sender {
                    if sender.deliver(TermEvent::SixelImage(image)) {
                        self.screen_marks
                            .push((self.passthrough.len(), ScreenMark::ImagePlaced));
                        self.track_images = true;
                    }
                }
            }
            None => {
                self.pass_through_dcs();
            }
        }
    }

    fn scan_sixel_bounds(data: &[u8]) -> (u32, u32) {
        const MAX_SIXEL_DIM: u32 = 4096;
        let mut x: u32 = 0;
        let mut y: u32 = 0;
        let mut max_x: u32 = 0;
        let mut max_y: u32 = 0;
        let mut i = 0;
        while i < data.len() {
            match data[i] {
                b'"' | b'#' => {
                    i += 1;
                    while i < data.len() && (data[i].is_ascii_digit() || data[i] == b';') {
                        i += 1;
                    }
                }
                b'!' => {
                    i += 1;
                    let mut count = 0u32;
                    while i < data.len() && data[i].is_ascii_digit() {
                        count = count
                            .saturating_mul(10)
                            .saturating_add((data[i] - b'0') as u32);
                        i += 1;
                    }
                    if i < data.len() && data[i] >= 0x3F && data[i] <= 0x7E {
                        let repeat = count.max(1).min(MAX_SIXEL_DIM);
                        x = x.saturating_add(repeat).min(MAX_SIXEL_DIM);
                        max_x = max_x.max(x);
                        max_y = max_y.max(y.saturating_add(6).min(MAX_SIXEL_DIM));
                        i += 1;
                    }
                }
                b'$' => {
                    x = 0;
                    i += 1;
                }
                b'-' => {
                    x = 0;
                    y = y.saturating_add(6).min(MAX_SIXEL_DIM);
                    i += 1;
                }
                0x3F..=0x7E => {
                    x = x.saturating_add(1).min(MAX_SIXEL_DIM);
                    max_x = max_x.max(x);
                    max_y = max_y.max(y.saturating_add(6).min(MAX_SIXEL_DIM));
                    i += 1;
                }
                _ => {
                    i += 1;
                }
            }
        }
        (max_x.min(MAX_SIXEL_DIM), max_y.min(MAX_SIXEL_DIM))
    }

    fn parse_sixel(&self, data: &[u8]) -> Option<SixelImage> {
        let (scan_w, scan_h) = Self::scan_sixel_bounds(data);
        let mut width: u32 = scan_w;
        let mut height: u32 = scan_h;
        let mut pixels: Vec<u8> = if width > 0 && height > 0 {
            vec![
                0u8;
                (width as usize)
                    .saturating_mul(height as usize)
                    .saturating_mul(4)
            ]
        } else {
            Vec::new()
        };
        let mut palette: [(u8, u8, u8); 256] = [(0, 0, 0); 256];
        let mut current_color: usize = 0;
        let mut x: u32 = 0;
        let mut y: u32 = 0;
        let mut has_drawn_pixels = false;

        for (entry, (r, g, b)) in palette.iter_mut().zip(SIXEL_DEFAULT_COLORS) {
            let to_u8 = |percent: u32| (percent * 255 / 100) as u8;
            *entry = (to_u8(r), to_u8(g), to_u8(b));
        }

        let mut i = 0;
        while i < data.len() {
            let b = data[i];
            match b {
                b'"' => {
                    i += 1;
                    let mut params = [0u32; 4];
                    let mut param_idx = 0;
                    while i < data.len() {
                        if data[i].is_ascii_digit() {
                            if param_idx < 4 {
                                params[param_idx] = params[param_idx]
                                    .saturating_mul(10)
                                    .saturating_add((data[i] - b'0') as u32);
                            }
                            i += 1;
                        } else if data[i] == b';' {
                            param_idx = param_idx.saturating_add(1);
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    if param_idx >= 2 {
                        // Cap Sixel dimensions to prevent OOM bombs (max 4096x4096).
                        // Grow monotonically and re-stride existing pixels so late `"`
                        // raster attributes never corrupt or clip already-drawn rows.
                        const MAX_SIXEL_DIM: u32 = 4096;
                        let new_w = if params[2] > 0 {
                            let capped = params[2].min(MAX_SIXEL_DIM);
                            if has_drawn_pixels {
                                width.max(capped)
                            } else {
                                capped
                            }
                        } else {
                            width
                        };
                        let new_h = if param_idx >= 3 && params[3] > 0 {
                            let capped = params[3].min(MAX_SIXEL_DIM);
                            if has_drawn_pixels {
                                height.max(capped)
                            } else {
                                capped
                            }
                        } else {
                            height
                        };
                        if new_w != width || new_h != height {
                            let byte_len = (new_w as usize)
                                .saturating_mul(new_h as usize)
                                .saturating_mul(4);
                            if !has_drawn_pixels || pixels.is_empty() {
                                pixels = vec![0u8; byte_len];
                            } else if new_w == width {
                                pixels.resize(byte_len, 0);
                            } else {
                                let mut new_pixels = vec![0u8; byte_len];
                                let old_stride = (width as usize).saturating_mul(4);
                                let new_stride = (new_w as usize).saturating_mul(4);
                                for row in 0..(height as usize) {
                                    let src_start = row * old_stride;
                                    let dst_start = row * new_stride;
                                    if src_start + old_stride <= pixels.len()
                                        && dst_start + old_stride <= new_pixels.len()
                                    {
                                        new_pixels[dst_start..dst_start + old_stride]
                                            .copy_from_slice(&pixels[src_start..src_start + old_stride]);
                                    }
                                }
                                pixels = new_pixels;
                            }
                            width = new_w;
                            height = new_h;
                        }
                    }
                }
                b'#' => {
                    i += 1;
                    let mut color_num = 0u32;
                    while i < data.len() && data[i].is_ascii_digit() {
                        color_num = color_num
                            .saturating_mul(10)
                            .saturating_add((data[i] - b'0') as u32);
                        i += 1;
                    }
                    if i < data.len() && data[i] == b';' {
                        i += 1;
                        let mut params = [0u32; 5];
                        let mut param_idx = 0;
                        while i < data.len() && param_idx < 5 {
                            if data[i].is_ascii_digit() {
                                params[param_idx] = params[param_idx]
                                    .saturating_mul(10)
                                    .saturating_add((data[i] - b'0') as u32);
                                i += 1;
                            } else if data[i] == b';' {
                                param_idx += 1;
                                i += 1;
                            } else {
                                break;
                            }
                        }
                        if params[0] == 2 && color_num < 256 {
                            let r = (params[1].min(100) * 255 / 100) as u8;
                            let g = (params[2].min(100) * 255 / 100) as u8;
                            let b = (params[3].min(100) * 255 / 100) as u8;
                            palette[color_num as usize] = (r, g, b);
                            current_color = color_num as usize;
                        } else if params[0] == 1 && color_num < 256 {
                            // DEC Sixel HLS color model: H in degrees (0=Blue, 120=Red, 240=Green),
                            // L in 0..100, S in 0..100. Convert to standard HSL (0=Red) via (H + 240) % 360.
                            let h = ((params[1] % 360) + 240) % 360;
                            let l = (params[2].min(100) as f64) / 100.0;
                            let s = (params[3].min(100) as f64) / 100.0;
                            let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
                            let x_val = c * (1.0 - (((h as f64) / 60.0) % 2.0 - 1.0).abs());
                            let m = l - c / 2.0;
                            let (rf, gf, bf) = match h {
                                0..=59 => (c, x_val, 0.0),
                                60..=119 => (x_val, c, 0.0),
                                120..=179 => (0.0, c, x_val),
                                180..=239 => (0.0, x_val, c),
                                240..=299 => (x_val, 0.0, c),
                                _ => (c, 0.0, x_val),
                            };
                            let to_u8 = |v: f64| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
                            palette[color_num as usize] = (to_u8(rf), to_u8(gf), to_u8(bf));
                            current_color = color_num as usize;
                        }
                    } else {
                        current_color = (color_num as usize).min(255);
                    }
                }
                b'!' => {
                    i += 1;
                    let mut repeat = 0u32;
                    while i < data.len() && data[i].is_ascii_digit() {
                        repeat = repeat
                            .saturating_mul(10)
                            .saturating_add((data[i] - b'0') as u32);
                        i += 1;
                    }
                    if i < data.len() && data[i] >= 0x3F && data[i] <= 0x7E {
                        let sixel = data[i] - 0x3F;
                        i += 1;
                        // Cap repeat count to remaining image width (max 4096) to prevent CPU freeze bombs.
                        // Per DEC Sixel spec, omitted/zero Pn repeats once.
                        let capped_repeat = repeat.max(1).min(width.saturating_sub(x)).min(4096);
                        if capped_repeat > 0 {
                            has_drawn_pixels = true;
                        }
                        for _ in 0..capped_repeat {
                            self.draw_sixel_column(
                                &mut pixels,
                                width,
                                height,
                                x,
                                y,
                                sixel,
                                &palette,
                                current_color,
                            );
                            x = x.saturating_add(1);
                        }
                    }
                }
                b'$' => {
                    x = 0;
                    i += 1;
                }
                b'-' => {
                    x = 0;
                    y = y.saturating_add(6);
                    i += 1;
                }
                0x3F..=0x7E => {
                    has_drawn_pixels = true;
                    let sixel = b - 0x3F;
                    self.draw_sixel_column(
                        &mut pixels,
                        width,
                        height,
                        x,
                        y,
                        sixel,
                        &palette,
                        current_color,
                    );
                    x = x.saturating_add(1);
                    i += 1;
                }
                _ => {
                    i += 1;
                }
            }
        }

        if width == 0 || height == 0 || pixels.is_empty() {
            return None;
        }

        Some(SixelImage {
            width,
            height,
            data: pixels,
        })
    }

    fn draw_sixel_column(
        &self,
        pixels: &mut [u8],
        width: u32,
        height: u32,
        x: u32,
        y: u32,
        sixel: u8,
        palette: &[(u8, u8, u8); 256],
        color: usize,
    ) {
        if x >= width {
            return;
        }
        let (r, g, b) = palette[color];
        for bit in 0..6 {
            if (sixel >> bit) & 1 != 0 {
                let Some(py) = y.checked_add(bit as u32) else {
                    continue;
                };
                if py < height {
                    let idx = ((py * width + x) * 4) as usize;
                    if idx + 3 < pixels.len() {
                        pixels[idx] = r;
                        pixels[idx + 1] = g;
                        pixels[idx + 2] = b;
                        pixels[idx + 3] = 255;
                    }
                }
            }
        }
    }

    fn pass_through_dcs(&mut self) {
        self.passthrough.push(0x1B);
        self.passthrough.push(b'P');
        self.passthrough.extend_from_slice(&self.dcs_payload);
        self.passthrough.push(0x1B);
        self.passthrough.push(b'\\');
    }

    fn flush_incomplete(&mut self) {
        match self.state {
            ParserState::Ground => {}
            ParserState::Escape => {
                self.passthrough.push(0x1B);
                self.state = ParserState::Ground;
            }
            ParserState::EscapeIntermediate => {
                self.state = ParserState::Ground;
            }
            _ => {}
        }
    }

    pub fn reset(&mut self) {
        self.state = ParserState::Ground;
        self.osc_param = 0;
        self.osc_payload.clear();
        self.csi_params.clear();
        self.csi_intermediate.clear();
        self.csi_raw.clear();
        self.apc_payload.clear();
        self.dcs_payload.clear();
        self.passthrough.clear();
        self.kitty_image_chunks.clear();
        self.kitty_image_meta.clear();
        self.kitty_image_chunk_times.clear();
        self.active_kitty_chunk_id = None;
        self.kitty_chunk_discarding_id = None;
        self.application_cursor_keys = false;
        self.clear_scrollback_seen = false;
    }

    /// Stop recording link marks until the next link starts.
    pub fn stop_tracking_links(&mut self) {
        self.track_links = false;
    }

    pub fn scroll_region(&self) -> ScrollRegion {
        self.scroll_region
    }

    fn mark_prompt(&mut self, mark: &ShellIntegrationMark) {
        let mark = match mark {
            ShellIntegrationMark::PromptStart => ScreenMark::PromptStart,
            ShellIntegrationMark::PromptEnd => ScreenMark::PromptEnd,
            _ => return,
        };
        self.track_prompts = true;
        self.screen_marks.push((self.passthrough.len(), mark));
    }

    fn mark_cursor_restored(&mut self) {
        if self.seen_links {
            self.screen_marks.push((self.passthrough.len(), ScreenMark::CursorRestored));
        }
    }

    fn mark_for_links(&mut self, mark: ScreenMark) {
        if self.track_links {
            self.screen_marks.push((self.passthrough.len(), mark));
        }
    }

    /// Backends drop the scroll margins when the screen is resized.
    pub fn forget_margins(&mut self) {
        self.scroll_region.margins = None;
    }

    /// Marks recorded by the last `process` call, in stream order.
    pub fn take_screen_marks(&mut self) -> Vec<(usize, ScreenMark)> {
        std::mem::take(&mut self.screen_marks)
    }

    pub fn take_clear_scrollback_seen(&mut self) -> bool {
        std::mem::replace(&mut self.clear_scrollback_seen, false)
    }

    pub fn set_mouse_mode(&mut self, mode: u16, enable: bool) {
        self.handle_dec_mode(mode, enable);
    }

    pub fn encode_mouse_event(&self, event: &MouseEvent) -> Vec<u8> {
        self.encode_mouse_event_px(event, None)
    }

    pub fn encode_mouse_event_px(&self, event: &MouseEvent, pixel_xy: Option<(u32, u32)>) -> Vec<u8> {
        if !self.mouse_mode.is_enabled() {
            return Vec::new();
        }
        // Respect requested motion tracking modes:
        // - Drag (motion while button pressed) requires 1002 (button_event) or 1003 (any_event)
        // - Move (hover motion without button) requires 1003 (any_event)
        match event.event_type {
            MouseEventType::Drag
                if !(self.mouse_mode.button_event || self.mouse_mode.any_event) =>
            {
                return Vec::new();
            }
            MouseEventType::Move if !self.mouse_mode.any_event => {
                return Vec::new();
            }
            _ => {}
        }

        let button_code = match event.button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            MouseButton::Right => 2,
            MouseButton::Release => 3,
            MouseButton::WheelUp => 64,
            MouseButton::WheelDown => 65,
            MouseButton::WheelLeft => 66,
            MouseButton::WheelRight => 67,
            MouseButton::Button4 => 128,
            MouseButton::Button5 => 129,
            MouseButton::Button6 => 130,
            MouseButton::Button7 => 131,
        };

        let mut modifiers = 0u8;
        if event.shift {
            modifiers |= 4;
        }
        if event.meta {
            modifiers |= 8;
        }
        if event.ctrl {
            modifiers |= 16;
        }

        let motion = match event.event_type {
            MouseEventType::Drag | MouseEventType::Move => 32,
            _ => 0,
        };

        // - Move (no button held in 1003 mode) always uses button code 3 (cb = 35 + modifiers).
        // - In X10/UTF-8/URXVT modes (non-SGR), button release always uses button code 3;
        //   SGR 1006 and SGR-Pixels 1016 keep the original button code and use lowercase 'm'.
        let is_sgr_family = self.mouse_mode.sgr || self.mouse_mode.pixel;
        let effective_button: u8 = if matches!(event.event_type, MouseEventType::Move)
            || (!is_sgr_family && matches!(event.event_type, MouseEventType::Release))
        {
            3
        } else {
            button_code
        };

        let cb = effective_button
            .saturating_add(modifiers)
            .saturating_add(motion);
        let col = event.col.saturating_add(1);
        let row = event.row.saturating_add(1);

        if self.mouse_mode.pixel {
            // DEC 1016 (SGR-Pixels): prefer real host pixel coordinates when provided,
            // falling back to nominal 8x16 cell metrics when unavailable.
            const DEFAULT_CELL_PX_W: u32 = 8;
            const DEFAULT_CELL_PX_H: u32 = 16;
            let (px_x, px_y) = match pixel_xy {
                Some((x, y)) => (x.max(1), y.max(1)),
                None => (
                    (event.col as u32)
                        .saturating_mul(DEFAULT_CELL_PX_W)
                        .saturating_add(DEFAULT_CELL_PX_W / 2)
                        .max(1),
                    (event.row as u32)
                        .saturating_mul(DEFAULT_CELL_PX_H)
                        .saturating_add(DEFAULT_CELL_PX_H / 2)
                        .max(1),
                ),
            };
            let suffix = match event.event_type {
                MouseEventType::Release => 'm',
                _ => 'M',
            };
            format!("\x1b[<{};{};{}{}", cb, px_x, px_y, suffix).into_bytes()
        } else if self.mouse_mode.sgr {
            let suffix = match event.event_type {
                MouseEventType::Release => 'm',
                _ => 'M',
            };
            format!("\x1b[<{};{};{}{}", cb, col, row, suffix).into_bytes()
        } else if self.mouse_mode.urxvt {
            format!("\x1b[{};{};{}M", (cb as u16) + 32, col, row).into_bytes()
        } else if self.mouse_mode.utf8 {
            // DEC 1005 (UTF-8 extended mouse): encode (value + 32) as UTF-8 code points up to 2047.
            let mut result = String::from("\x1b[M");
            let push_utf8_coord = |out: &mut String, val: u32| {
                if let Some(ch) = char::from_u32(val.min(2047)) {
                    out.push(ch);
                }
            };
            push_utf8_coord(&mut result, (cb as u32) + 32);
            push_utf8_coord(&mut result, (col.min(2015) as u32) + 32);
            push_utf8_coord(&mut result, (row.min(2015) as u32) + 32);
            result.into_bytes()
        } else {
            let mut result = vec![0x1b, b'[', b'M'];
            result.push(cb.saturating_add(32));
            result.push((col.min(223) + 32) as u8);
            result.push((row.min(223) + 32) as u8);
            result
        }
    }

    pub fn encode_clipboard_response(&self, selection: &ClipboardSelection, data: &str) -> Vec<u8> {
        let encoded = BASE64.encode_to_string(data.as_bytes());
        format!("\x1b]52;{};{}\x07", selection.as_str(), encoded).into_bytes()
    }

    pub fn encode_kitty_keyboard_response(&self) -> Vec<u8> {
        format!("\x1b[?{}u", self.kitty_keyboard_flags.to_bits()).into_bytes()
    }
}

fn url_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Some(byte) = hex_to_u8(hex) {
                    out.push(byte);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }

    String::from_utf8_lossy(&out).into_owned()
}

fn osc_3008_unescape(input: &str) -> String {
    input.replace("\\x3b", ";").replace("\\x5c", "\\")
}

/// Locate the first 7-bit `CSI 3 J` (including ECMA-48 leading-zero forms such as
/// `\x1b[03J`) in `bytes`, returning `(start, end)` byte offsets.
pub fn find_csi_3j(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut offset = 0;
    while let Some(rel) = memchr::memmem::find(&bytes[offset..], b"\x1b[") {
        let start = offset + rel;
        let mut i = start + 2;
        while i < bytes.len() && bytes[i] == b'0' {
            i += 1;
        }
        if i + 1 < bytes.len() && bytes[i] == b'3' && bytes[i + 1] == b'J' {
            return Some((start, i + 2));
        }
        offset = start + 2;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_interceptor_with_sender() -> (OscInterceptor, crossbeam_channel::Receiver<TermEvent>) {
        let (tx, rx) = crossbeam_channel::unbounded();
        let sender = EventSender::new_for_test(tx);
        let mut interceptor = OscInterceptor::new();
        interceptor.set_event_sender(sender);
        (interceptor, rx)
    }

    #[test]
    fn test_passthrough_normal_text() {
        let mut interceptor = OscInterceptor::new();
        let input = b"Hello, World!";
        let output = interceptor.process(input);
        assert_eq!(output, input.to_vec());
    }

    #[test]
    fn test_passthrough_csi_sequences() {
        let mut interceptor = OscInterceptor::new();
        let input = b"\x1b[10;20H";
        let output = interceptor.process(input);
        assert_eq!(output, input.to_vec());
    }

    #[test]
    fn test_passthrough_unhandled_osc() {
        let mut interceptor = OscInterceptor::new();
        let input = b"\x1b]0;My Title\x07";
        let output = interceptor.process(input);
        assert_eq!(output, input.to_vec());
    }

    #[test]
    fn test_osc_52_set_clipboard() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]52;c;SGVsbG8=\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ClipboardSet { selection, data } => {
                assert_eq!(selection, ClipboardSelection::Clipboard);
                assert_eq!(data, "Hello");
            }
            _ => panic!("Expected ClipboardSet event"),
        }
    }

    #[test]
    fn test_osc_52_query_clipboard() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]52;c;?\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        assert!(matches!(
            event,
            TermEvent::ClipboardQuery(ClipboardSelection::Clipboard)
        ));
    }

    #[test]
    fn test_osc_7_directory_change() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]7;file://localhost/home/user/projects\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::DirectoryChanged(dir) => {
                assert_eq!(dir, "/home/user/projects");
            }
            _ => panic!("Expected DirectoryChanged event"),
        }
    }

    #[test]
    fn test_osc_8_hyperlink() {
        let (mut interceptor, _rx) = make_interceptor_with_sender();
        let input = b"\x1b]8;id=link1;https://example.com\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let (_, event) = interceptor.take_screen_marks().remove(0);
        match event {
            ScreenMark::HyperlinkStart(link) => {
                assert_eq!(link.id, Some("link1".to_string()));
                assert_eq!(link.uri, "https://example.com");
            }
            _ => panic!("Expected HyperlinkStart event"),
        }
    }

    #[test]
    fn test_osc_8_hyperlink_end() {
        let (mut interceptor, _rx) = make_interceptor_with_sender();
        let input = b"\x1b]8;;\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let (_, event) = interceptor.take_screen_marks().remove(0);
        assert!(matches!(event, ScreenMark::HyperlinkEnd));
    }

    #[test]
    fn test_osc_9_notification() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]9;Build complete!\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::Notification(notif) => {
                assert_eq!(notif.body, "Build complete!");
            }
            _ => panic!("Expected Notification event"),
        }
    }

    #[test]
    fn test_osc_1337_inline_image() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let name_b64 = BASE64.encode_to_string(b"test.png");
        let data_b64 = BASE64.encode_to_string(b"\x89PNG\r\n\x1a\n");
        let input = format!(
            "\x1b]1337;File=name={};inline=1;width=100px;height=50:{}\x07",
            name_b64, data_b64
        );
        let output = interceptor.process(input.as_bytes());

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::InlineImage(img) => {
                assert_eq!(img.name, Some("test.png".to_string()));
                assert_eq!(img.width, Some(ImageDimension::Pixels(100)));
                assert_eq!(img.height, Some(ImageDimension::Cells(50)));
                assert_eq!(img.data, b"\x89PNG\r\n\x1a\n");
            }
            _ => panic!("Expected InlineImage event"),
        }
    }

    #[test]
    fn test_osc_1337_file_download() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let name_b64 = BASE64.encode_to_string(b"document.pdf");
        let data_b64 = BASE64.encode_to_string(b"%PDF-1.4");
        let input = format!(
            "\x1b]1337;File=name={};inline=0;size=1024:{}\x07",
            name_b64, data_b64
        );
        let output = interceptor.process(input.as_bytes());

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::FileTransfer(file) => {
                assert_eq!(file.name, "document.pdf");
                assert_eq!(file.size, Some(1024));
                assert!(!file.inline);
            }
            _ => panic!("Expected FileTransfer event"),
        }
    }

    #[test]
    fn test_osc_99_audio() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let name_b64 = BASE64.encode_to_string(b"alert.mp3");
        let data_b64 = BASE64.encode_to_string(b"ID3\x04\x00\x00");
        let input = format!("\x1b]99;name={};type=audio/mpeg:{}\x07", name_b64, data_b64);
        let output = interceptor.process(input.as_bytes());

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::AudioData(audio) => {
                assert_eq!(audio.name, Some("alert.mp3".to_string()));
                assert_eq!(audio.mime_type, Some("audio/mpeg".to_string()));
                assert_eq!(audio.data, b"ID3\x04\x00\x00");
            }
            _ => panic!("Expected AudioData event"),
        }
    }

    #[test]
    fn test_kitty_graphics_apc() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let data_b64 = BASE64.encode_to_string(b"\x89PNG");
        let input = format!("\x1b_Ga=T,f=100,s=10,v=10;{}\x1b\\", data_b64);
        let output = interceptor.process(input.as_bytes());

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::KittyImage(img) => {
                assert_eq!(img.action, KittyImageAction::TransmitAndDisplay);
                assert_eq!(img.format, KittyImageFormat::Png);
                assert_eq!(img.width, Some(10));
                assert_eq!(img.height, Some(10));
            }
            _ => panic!("Expected KittyImage event"),
        }
    }

    #[test]
    fn test_kitty_graphics_chunked() {
        let (mut interceptor, rx) = make_interceptor_with_sender();

        let chunk1 = BASE64.encode_to_string(b"CHUNK1");
        let input1 = format!("\x1b_Ga=t,i=1,m=1;{}\x1b\\", chunk1);
        interceptor.process(input1.as_bytes());
        assert!(rx.try_recv().is_err());

        let chunk2 = BASE64.encode_to_string(b"CHUNK2");
        let input2 = format!("\x1b_Ga=t,i=1,m=0;{}\x1b\\", chunk2);
        interceptor.process(input2.as_bytes());

        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::KittyImage(img) => {
                assert_eq!(img.data, b"CHUNK1CHUNK2");
            }
            _ => panic!("Expected KittyImage event"),
        }
    }

    #[test]
    fn test_kitty_reply_to_chunks_as_the_first_says() {
        // The keys come with the first chunk; the others have only m, and maybe q.
        let replies = |first: &str, last: &str, data: &str| -> Vec<String> {
            let (mut interceptor, rx) = make_interceptor_with_sender();
            interceptor.process(
                format!("\x1b_Ga=T,f=100,i=7,m=1{first};YWJj\x1b\\\x1b_Gm=0{last};{data}\x1b\\").as_bytes(),
            );
            rx.try_iter()
                .filter_map(|event| match event {
                    TermEvent::TerminalReply(reply) => Some(reply),
                    _ => None,
                })
                .collect()
        };
        let ok = ["\x1b_Gi=7;OK\x1b\\"];
        assert_eq!(replies("", "", "YWJj"), ok);
        assert_eq!(replies(",q=2", "", "YWJj"), [""; 0]);
        assert_eq!(replies(",q=1", "", "YWJj"), [""; 0]);
        assert_eq!(replies("", ",q=2", "YWJj"), [""; 0]);
        // An error is still told with q=1, not with q=2.
        assert_eq!(replies(",q=1", "", "!").len(), 1);
        assert_eq!(replies(",q=2", "", "!"), [""; 0]);
    }

    #[test]
    fn test_kitty_images_by_number() {
        // A program that gives a number gets an id, and the number means the newest.
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let mut run = |keys: &str| -> (Vec<(KittyImageAction, u32)>, Vec<String>) {
            interceptor.process(format!("\x1b_G{keys}\x1b\\").as_bytes());
            let (mut images, mut replies) = (Vec::new(), Vec::new());
            for event in rx.try_iter() {
                match event {
                    TermEvent::KittyImage(img) => images.push((img.action, img.image_id.unwrap_or(0))),
                    TermEvent::TerminalReply(reply) => replies.push(reply),
                    _ => {}
                }
            }
            (images, replies)
        };
        let (images, replies) = run("a=t,f=100,I=13;YWJj");
        let first = images[0].1;
        assert!(first > 0);
        assert_eq!(replies, [format!("\x1b_Gi={first},I=13;OK\x1b\\")]);
        assert_eq!(run("a=p,I=13,q=2").0, [(KittyImageAction::Display, first)]);
        // In chunks.
        assert_eq!(run("a=T,f=100,I=13,m=1,q=2;YWJj").0, []);
        let second = run("m=0;YWJj").0[0].1;
        assert!(second > 0 && second != first);
        assert_eq!(run("a=p,I=13,q=2").0, [(KittyImageAction::Display, second)]);
        assert_eq!(run("a=d,d=n,I=13").0, [(KittyImageAction::Delete, second)]);
        assert_eq!(run("a=d,d=N,I=13").0, [(KittyImageAction::Delete, second)]);
        // Nothing has the number now, and nothing else is shown or deleted for it.
        let (images, replies) = run("a=p,I=14");
        assert_eq!(images, []);
        assert_eq!(replies, ["\x1b_GI=14;ENOENT:image not found\x1b\\"]);
        assert_eq!(run("a=d,d=N,I=14").0, []);
        // Ids of the program are not given again, and errors are told too.
        let next = second + 1;
        assert_eq!(run(&format!("a=t,f=100,i={next},q=2;YWJj")).0, [(KittyImageAction::Transmit, next)]);
        assert_eq!(run("a=t,f=100,I=15,q=2;YWJj").0, [(KittyImageAction::Transmit, next + 1)]);
        let (_, replies) = run("a=t,f=100,I=16;!");
        assert_eq!(replies.len(), 1);
        assert!(replies[0].starts_with("\x1b_GI=16;EINVAL:"), "{replies:?}");
    }

    #[test]
    fn test_osc_52_answer_repeats_no_text() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        for (field, name) in [
            ("s0", "s0"),
            ("q", "q"),
            ("\ntouch x\n", "c"),
            ("c\r", "c"),
            ("$(x)", "c"),
            ("ccccccccccccccccc", "c"),
        ] {
            interceptor.process(format!("\x1b]52;{field};?\x1b\\").as_bytes());
            let Ok(TermEvent::ClipboardQuery(selection)) = rx.try_recv() else {
                panic!("no query for {field:?}");
            };
            let answer = interceptor.encode_clipboard_response(&selection, "a");
            assert_eq!(answer, format!("\x1b]52;{name};YQ==\x07").into_bytes(), "{field:?}");
        }
    }

    #[test]
    fn test_osc_99_notification_in_parts() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let mut run = |keys: &str| -> Vec<(String, String)> {
            interceptor.process(format!("\x1b]99;{keys}\x1b\\").as_bytes());
            rx.try_iter()
                .filter_map(|event| match event {
                    TermEvent::Notification(n) => Some((n.title.unwrap_or_default(), n.body)),
                    TermEvent::TerminalReply(reply) => Some(("reply".into(), reply)),
                    _ => None,
                })
                .collect()
        };
        let one = |title: &str, body: &str| vec![(title.to_string(), body.to_string())];
        assert_eq!(run(";Hello"), one("Hello", ""));
        // The title and the body are one notification, in as many parts as needed.
        assert_eq!(run("i=1:d=0;Hel"), []);
        assert_eq!(run("i=1:d=0;lo"), []);
        assert_eq!(run("i=1:d=1:p=body;World"), one("Hello", "World"));
        assert_eq!(run("i=1:p=body;Next"), one("", "Next"));
        // Another id starts anew, and what is not text is not shown.
        assert_eq!(run("i=2:d=0;Lost"), []);
        assert_eq!(run("i=3;Three"), one("Three", ""));
        assert_eq!(run("i=4:d=0;Icon"), []);
        assert_eq!(run("i=4:d=0:p=icon:e=1;QUJD"), []);
        assert_eq!(run("i=4:d=1:p=buttons;Yes"), one("Icon", ""));
        assert_eq!(run("i=4:p=close;"), []);
        // What can be shown.
        assert_eq!(run("i=5:p=?;"), one("reply", "\x1b]99;i=5:p=?;p=title,body:u=0,1,2\x1b\\"));
        // The answer is input of the shell: it must not repeat what would run there.
        let long = "a".repeat(200);
        for id in ["\ntouch x\n", "\x03", "\r", "a b", "$(x)", "é", long.as_str()] {
            let reply = one("reply", "\x1b]99;p=?;p=title,body:u=0,1,2\x1b\\");
            assert_eq!(run(&format!("i={id}:p=?;")), reply, "{id:?}");
        }
        // Two at the same time, and a character in two parts.
        assert_eq!(run("i=6:d=0;Six"), []);
        assert_eq!(run("i=7:d=0;Seven"), []);
        assert_eq!(run("i=6:p=body;6"), one("Six", "6"));
        assert_eq!(run("i=7:p=body;7"), one("Seven", "7"));
        assert_eq!(run("i=8:d=0:e=1;7ZU="), []);
        assert_eq!(run("i=8:e=1;nA=="), one("\u{d55c}", ""));
    }

    #[test]
    fn test_mouse_mode_csi() {
        let (mut interceptor, rx) = make_interceptor_with_sender();

        let input = b"\x1b[?1000;1006h";
        interceptor.process(input);

        assert!(interceptor.mouse_mode().basic);
        assert!(interceptor.mouse_mode().sgr);

        let events: Vec<_> = rx.try_iter().collect();
        assert!(events.iter().any(|e| matches!(
            e,
            TermEvent::MouseModeChanged {
                mode: 1000,
                enabled: true
            }
        )));
        assert!(events.iter().any(|e| matches!(
            e,
            TermEvent::MouseModeChanged {
                mode: 1006,
                enabled: true
            }
        )));
    }

    #[test]
    fn test_kitty_keyboard_push_pop() {
        let (mut interceptor, rx) = make_interceptor_with_sender();

        let input = b"\x1b[>1u";
        interceptor.process(input);

        assert!(interceptor.kitty_keyboard_flags().disambiguate_escape_codes);

        let event = rx.try_recv().unwrap();
        assert!(matches!(event, TermEvent::KittyKeyboardPush(_)));

        let input2 = b"\x1b[<u";
        interceptor.process(input2);

        assert!(!interceptor.kitty_keyboard_flags().disambiguate_escape_codes);

        let event2 = rx.try_recv().unwrap();
        assert!(matches!(event2, TermEvent::KittyKeyboardPop(_)));
    }

    #[test]
    fn test_encode_mouse_sgr() {
        let mut interceptor = OscInterceptor::new();
        interceptor.set_mouse_mode(1000, true);
        interceptor.set_mouse_mode(1006, true);

        let event = MouseEvent {
            button: MouseButton::Left,
            event_type: MouseEventType::Press,
            row: 10,
            col: 20,
            shift: false,
            meta: false,
            ctrl: false,
        };

        let encoded = interceptor.encode_mouse_event(&event);
        assert_eq!(encoded, b"\x1b[<0;21;11M".to_vec());
    }

    #[test]
    fn test_encode_clipboard_response() {
        let interceptor = OscInterceptor::new();
        let response =
            interceptor.encode_clipboard_response(&ClipboardSelection::Clipboard, "Hello");
        assert_eq!(response, b"\x1b]52;c;SGVsbG8=\x07".to_vec());
    }

    #[test]
    fn test_mixed_content() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"Hello\x1b[32m\x1b]52;c;V29ybGQ=\x07World";
        let output = interceptor.process(input);

        assert_eq!(output, b"Hello\x1b[32mWorld".to_vec());

        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ClipboardSet { data, .. } => {
                assert_eq!(data, "World");
            }
            _ => panic!("Expected ClipboardSet event"),
        }
    }

    #[test]
    fn test_url_decode() {
        assert_eq!(url_decode("/path/to/file"), "/path/to/file");
        assert_eq!(url_decode("/path%20with%20spaces"), "/path with spaces");
        assert_eq!(url_decode("/path%2Fwith%2Fslashes"), "/path/with/slashes");
    }

    #[test]
    fn test_image_dimension_parse() {
        assert_eq!(
            ImageDimension::parse("100px"),
            Some(ImageDimension::Pixels(100))
        );
        assert_eq!(
            ImageDimension::parse("50%"),
            Some(ImageDimension::Percent(50))
        );
        assert_eq!(ImageDimension::parse("10"), Some(ImageDimension::Cells(10)));
        assert_eq!(ImageDimension::parse("auto"), Some(ImageDimension::Auto));
        assert_eq!(ImageDimension::parse(""), Some(ImageDimension::Auto));
    }

    #[test]
    fn test_clipboard_selection() {
        assert_eq!(
            ClipboardSelection::from_str("c"),
            ClipboardSelection::Clipboard
        );
        assert_eq!(
            ClipboardSelection::from_str("p"),
            ClipboardSelection::Primary
        );
        assert_eq!(ClipboardSelection::from_str("pc"), ClipboardSelection::Both);
        assert_eq!(ClipboardSelection::from_str(""), ClipboardSelection::Both);
        assert_eq!(
            ClipboardSelection::from_str("s0"),
            ClipboardSelection::Custom("s0".to_string())
        );
    }

    #[test]
    fn test_osc_0_title_and_icon() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]0;My Window Title\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event1 = rx.try_recv().unwrap();
        let event2 = rx.try_recv().unwrap();

        match event1 {
            TermEvent::IconNameChanged(name) => assert_eq!(name, "My Window Title"),
            _ => panic!("Expected IconNameChanged"),
        }
        match event2 {
            TermEvent::WindowTitleChanged(title) => assert_eq!(title, "My Window Title"),
            _ => panic!("Expected WindowTitleChanged"),
        }
    }

    #[test]
    fn test_osc_1_icon_name() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]1;My Icon\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::IconNameChanged(name) => assert_eq!(name, "My Icon"),
            _ => panic!("Expected IconNameChanged"),
        }
    }

    #[test]
    fn test_osc_2_window_title() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]2;My Title\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::WindowTitleChanged(title) => assert_eq!(title, "My Title"),
            _ => panic!("Expected WindowTitleChanged"),
        }
    }

    #[test]
    fn test_osc_4_palette_color() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]4;1;rgb:ff/00/00\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::Palette(1));
                assert_eq!(color, Some(ColorSpec { r: 255, g: 0, b: 0 }));
            }
            _ => panic!("Expected ColorChanged"),
        }
    }

    #[test]
    fn test_osc_4_palette_query() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]4;5;?\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorQuery(target) => {
                assert_eq!(target, ColorTarget::Palette(5));
            }
            _ => panic!("Expected ColorQuery"),
        }
    }

    #[test]
    fn test_osc_10_foreground_color() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]10;rgb:ff/ff/ff\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::Foreground);
                assert_eq!(
                    color,
                    Some(ColorSpec {
                        r: 255,
                        g: 255,
                        b: 255
                    })
                );
            }
            _ => panic!("Expected ColorChanged"),
        }
    }

    #[test]
    fn test_osc_11_background_color() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]11;rgb:00/00/00\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::Background);
                assert_eq!(color, Some(ColorSpec { r: 0, g: 0, b: 0 }));
            }
            _ => panic!("Expected ColorChanged"),
        }
    }

    #[test]
    fn test_osc_12_cursor_color() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]12;?\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorQuery(target) => {
                assert_eq!(target, ColorTarget::Cursor);
            }
            _ => panic!("Expected ColorQuery"),
        }
    }

    #[test]
    fn test_osc_22_cursor_shape() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]22;bar\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::CursorShapeChanged(shape) => {
                assert_eq!(shape, CursorShape::Bar);
            }
            _ => panic!("Expected CursorShapeChanged"),
        }
    }

    #[test]
    fn test_osc_104_reset_palette() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]104;5\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::Palette(5));
                assert_eq!(color, None);
            }
            _ => panic!("Expected ColorChanged with None"),
        }
    }

    #[test]
    fn test_osc_110_reset_foreground() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]110\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::Foreground);
                assert_eq!(color, None);
            }
            _ => panic!("Expected ColorChanged with None"),
        }
    }

    #[test]
    fn test_osc_133_shell_integration() {
        let (mut interceptor, rx) = make_interceptor_with_sender();

        interceptor.process(b"\x1b]133;A\x07");
        let event = rx.try_recv().unwrap();
        assert!(matches!(
            event,
            TermEvent::ShellIntegration(ShellIntegrationMark::PromptStart)
        ));

        interceptor.process(b"\x1b]133;B\x07");
        let event = rx.try_recv().unwrap();
        assert!(matches!(
            event,
            TermEvent::ShellIntegration(ShellIntegrationMark::PromptEnd)
        ));

        interceptor.process(b"\x1b]133;C\x07");
        let event = rx.try_recv().unwrap();
        assert!(matches!(
            event,
            TermEvent::ShellIntegration(ShellIntegrationMark::CommandStart)
        ));

        interceptor.process(b"\x1b]133;D;0\x07");
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ShellIntegration(ShellIntegrationMark::CommandFinished { exit_code }) => {
                assert_eq!(exit_code, Some(0));
            }
            _ => panic!("Expected CommandFinished"),
        }
    }

    #[test]
    fn test_osc_777_notification() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]777;notify;Build;Completed successfully\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::Notification(notif) => {
                assert_eq!(notif.title, Some("Build".to_string()));
                assert_eq!(notif.body, "Completed successfully");
            }
            _ => panic!("Expected Notification"),
        }
    }

    #[test]
    fn test_osc_3008_context_start() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]3008;start=ctx123;type=shell;user=testuser;hostname=myhost;pid=1234\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ContextStart(ctx) => {
                assert_eq!(ctx.id, "ctx123");
                assert_eq!(ctx.metadata.context_type, Some(ContextType::Shell));
                assert_eq!(ctx.metadata.user, Some("testuser".to_string()));
                assert_eq!(ctx.metadata.hostname, Some("myhost".to_string()));
                assert_eq!(ctx.metadata.pid, Some(1234));
            }
            _ => panic!("Expected ContextStart"),
        }
    }

    #[test]
    fn test_osc_3008_context_end() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]3008;end=ctx123;exit=success;status=0\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ContextEnd(ctx) => {
                assert_eq!(ctx.id, "ctx123");
                assert_eq!(ctx.metadata.exit_status, Some(ContextExitStatus::Success));
                assert_eq!(ctx.metadata.exit_code, Some(0));
            }
            _ => panic!("Expected ContextEnd"),
        }
    }

    #[test]
    fn test_osc_3008_context_with_escape() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]3008;start=ctx456;cmdline=echo\\x3bhello\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ContextStart(ctx) => {
                assert_eq!(ctx.id, "ctx456");
                assert_eq!(ctx.metadata.cmdline, Some("echo;hello".to_string()));
            }
            _ => panic!("Expected ContextStart"),
        }
    }

    #[test]
    fn test_osc_3008_full_example() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]3008;start=bed86fab93af4328bbed0a1224af6d40;type=container;user=lennart;hostname=zeta;machineid=3deb5353d3ba43d08201c136a47ead7b;bootid=d4a3d0fdf2e24fdea6d971ce73f4fbf2;pid=1062862;pidfdid=1063162;comm=systemd-nspawn;container=foobar\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ContextStart(ctx) => {
                assert_eq!(ctx.id, "bed86fab93af4328bbed0a1224af6d40");
                assert_eq!(ctx.metadata.context_type, Some(ContextType::Container));
                assert_eq!(ctx.metadata.user, Some("lennart".to_string()));
                assert_eq!(ctx.metadata.hostname, Some("zeta".to_string()));
                assert_eq!(
                    ctx.metadata.machine_id,
                    Some("3deb5353d3ba43d08201c136a47ead7b".to_string())
                );
                assert_eq!(
                    ctx.metadata.boot_id,
                    Some("d4a3d0fdf2e24fdea6d971ce73f4fbf2".to_string())
                );
                assert_eq!(ctx.metadata.pid, Some(1062862));
                assert_eq!(ctx.metadata.pidfd_id, Some(1063162));
                assert_eq!(ctx.metadata.comm, Some("systemd-nspawn".to_string()));
                assert_eq!(ctx.metadata.container, Some("foobar".to_string()));
            }
            _ => panic!("Expected ContextStart"),
        }
    }

    #[test]
    fn test_color_spec_from_rgb_str() {
        assert_eq!(
            ColorSpec::from_rgb_str("rgb:ff/00/00"),
            Some(ColorSpec { r: 255, g: 0, b: 0 })
        );
        assert_eq!(
            ColorSpec::from_rgb_str("rgb:00/ff/00"),
            Some(ColorSpec { r: 0, g: 255, b: 0 })
        );
        assert_eq!(
            ColorSpec::from_rgb_str("#ff0000"),
            Some(ColorSpec { r: 255, g: 0, b: 0 })
        );
        assert_eq!(ColorSpec::from_rgb_str("invalid"), None);
        for (text, hex) in [
            ("#3a7", "#30a070"),
            ("#123456789", "#124578"),
            ("#1234567890ab", "#125690"),
            ("rgbi:1.0/0.5/-1", "#ff8000"),
            ("Navy Blue", "#000080"),
            ("grey50", "#7f7f7f"),
            ("gray100", "#ffffff"),
            ("lightgoldenrod1", "#ffec8b"),
        ] {
            assert_eq!(ColorSpec::from_rgb_str(text).map(|c| c.to_hex()).as_deref(), Some(hex), "{text}");
        }
        for text in ["#12", "#12345", "#ggg", "gray101", "gray-1", "rgbi:x/0/0", "rgbi:1/1", ""] {
            assert_eq!(ColorSpec::from_rgb_str(text), None, "{text}");
        }
    }

    #[test]
    fn test_context_type_from_str() {
        assert_eq!(ContextType::from_str("boot"), ContextType::Boot);
        assert_eq!(ContextType::from_str("container"), ContextType::Container);
        assert_eq!(ContextType::from_str("vm"), ContextType::Vm);
        assert_eq!(ContextType::from_str("elevate"), ContextType::Elevate);
        assert_eq!(ContextType::from_str("shell"), ContextType::Shell);
        assert_eq!(ContextType::from_str("command"), ContextType::Command);
        assert_eq!(ContextType::from_str("unknown_type"), ContextType::Unknown);
    }

    #[test]
    fn test_cursor_shape_from_str() {
        assert_eq!(CursorShape::from_str("block"), Some(CursorShape::Block));
        assert_eq!(
            CursorShape::from_str("underline"),
            Some(CursorShape::Underline)
        );
        assert_eq!(CursorShape::from_str("bar"), Some(CursorShape::Bar));
        assert_eq!(CursorShape::from_str("ibeam"), Some(CursorShape::Bar));
        assert_eq!(CursorShape::from_str("default"), Some(CursorShape::Default));
        assert_eq!(CursorShape::from_str(""), Some(CursorShape::Default));
    }

    #[test]
    fn test_osc_111_reset_background() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]111\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::Background);
                assert_eq!(color, None);
            }
            _ => panic!("Expected ColorChanged with None for background"),
        }
    }

    #[test]
    fn test_osc_112_reset_cursor_color() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]112\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::Cursor);
                assert_eq!(color, None);
            }
            _ => panic!("Expected ColorChanged with None for cursor"),
        }
    }

    #[test]
    fn test_osc_117_reset_selection_bg() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]117\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::SelectionBackground);
                assert_eq!(color, None);
            }
            _ => panic!("Expected ColorChanged with None for selection bg"),
        }
    }

    #[test]
    fn test_osc_119_reset_selection_fg() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]119\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::SelectionForeground);
                assert_eq!(color, None);
            }
            _ => panic!("Expected ColorChanged with None for selection fg"),
        }
    }

    #[test]
    fn test_osc_104_reset_all_palette() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]104\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let mut count = 0;
        while let Ok(event) = rx.try_recv() {
            match event {
                TermEvent::ColorChanged {
                    target: ColorTarget::Palette(_),
                    color: None,
                } => {
                    count += 1;
                }
                _ => panic!("Expected ColorChanged for palette"),
            }
        }
        assert_eq!(count, 256);
    }

    #[test]
    fn test_osc_104_reset_multiple_palette() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]104;1;5;10\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let indices: Vec<u8> = rx
            .try_iter()
            .filter_map(|e| match e {
                TermEvent::ColorChanged {
                    target: ColorTarget::Palette(i),
                    color: None,
                } => Some(i),
                _ => None,
            })
            .collect();
        assert_eq!(indices, vec![1, 5, 10]);
    }

    #[test]
    fn test_osc_17_selection_bg_color() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]17;rgb:ff/00/ff\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::SelectionBackground);
                assert_eq!(
                    color,
                    Some(ColorSpec {
                        r: 255,
                        g: 0,
                        b: 255
                    })
                );
            }
            _ => panic!("Expected ColorChanged for selection bg"),
        }
    }

    #[test]
    fn test_osc_19_selection_fg_color() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]19;rgb:00/ff/00\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::SelectionForeground);
                assert_eq!(color, Some(ColorSpec { r: 0, g: 255, b: 0 }));
            }
            _ => panic!("Expected ColorChanged for selection fg"),
        }
    }

    #[test]
    fn test_osc_17_selection_bg_query() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]17;?\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorQuery(target) => {
                assert_eq!(target, ColorTarget::SelectionBackground);
            }
            _ => panic!("Expected ColorQuery for selection bg"),
        }
    }

    #[test]
    fn test_osc_19_selection_fg_query() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]19;?\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorQuery(target) => {
                assert_eq!(target, ColorTarget::SelectionForeground);
            }
            _ => panic!("Expected ColorQuery for selection fg"),
        }
    }

    #[test]
    fn test_osc_133_with_exit_code() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]133;D;127\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ShellIntegration(ShellIntegrationMark::CommandFinished { exit_code }) => {
                assert_eq!(exit_code, Some(127));
            }
            _ => panic!("Expected CommandFinished with exit code 127"),
        }
    }

    #[test]
    fn test_osc_133_prompt_kinds() {
        let marks = |input: &[u8]| {
            let (mut interceptor, _rx) = make_interceptor_with_sender();
            interceptor.process(input);
            interceptor.take_screen_marks().into_iter().map(|(_, mark)| mark).collect::<Vec<_>>()
        };
        let whole = [ScreenMark::PromptStart, ScreenMark::PromptEnd];
        assert_eq!(marks(b"\x1b]133;A;k=i\x07$ \x1b]133;B\x07"), whole);
        // A prompt at the right edge, printed inside the main one.
        assert_eq!(marks(b"\x1b]133;A\x07$ \x1b]133;P;k=r\x07time\x1b]133;B\x07"), whole);
        // Or after it: its end is not that of the main one.
        let after = marks(b"\x1b]133;A\x07$ \x1b]133;B\x07\x1b[30G\x1b]133;P;k=r\x07time\x1b]133;B\x07");
        assert_eq!(after, whole);
        assert_eq!(marks(b"\x1b]133;P;k=s\x07> \x1b]133;B\x07"), []);
    }

    #[test]
    fn test_osc_51_directory() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        interceptor.process(b"\x1b]51;Ame@elsewhere.invalid:/etc\x1b\\");
        interceptor.take_screen_marks();
        assert!(matches!(rx.try_recv(), Ok(TermEvent::ShellIntegration(_))));
        match rx.try_recv() {
            Ok(TermEvent::HostDirectoryChanged(host, directory)) => {
                assert_eq!((host.as_str(), directory.as_str()), ("elsewhere.invalid", "/etc"));
            }
            other => panic!("{other:?}"),
        }
        interceptor.process(format!("\x1b]51;Ame@{}:/tmp/a b;c\x1b\\", host_name().unwrap()).as_bytes());
        assert_eq!(interceptor.take_screen_marks(), [(0, ScreenMark::PromptStart)]);
        assert!(matches!(
            rx.try_recv(),
            Ok(TermEvent::ShellIntegration(ShellIntegrationMark::PromptStart))
        ));
        match rx.try_recv() {
            Ok(TermEvent::DirectoryChanged(directory)) => assert_eq!(directory, "/tmp/a b;c"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn test_osc_133_prompt_marker() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]133;P\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        assert!(matches!(
            event,
            TermEvent::ShellIntegration(ShellIntegrationMark::PromptStart)
        ));
    }

    #[test]
    fn test_osc_1337_badge() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]1337;SetBadgeFormat=dGVzdA==\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::BadgeChanged(badge) => {
                assert_eq!(badge, "test");
            }
            _ => panic!("Expected BadgeChanged"),
        }
    }

    #[test]
    fn test_osc_1337_user_var() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]1337;SetUserVar=myvar=dGVzdHZhbHVl\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::UserVarChanged { name, value } => {
                assert_eq!(name, "myvar");
                assert_eq!(value, "testvalue");
            }
            _ => panic!("Expected UserVarChanged"),
        }
    }

    #[test]
    fn test_osc_1337_request_attention() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]1337;RequestAttention=yes\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::AttentionRequest(urgent) => {
                assert!(urgent);
            }
            _ => panic!("Expected AttentionRequest"),
        }
    }

    #[test]
    fn test_osc_1337_request_attention_fireworks() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]1337;RequestAttention=fireworks\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::AttentionRequest(urgent) => {
                assert!(urgent);
            }
            _ => panic!("Expected AttentionRequest"),
        }
    }

    #[test]
    fn test_osc_52_primary_selection() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]52;p;dGVzdA==\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ClipboardSet { selection, data } => {
                assert_eq!(selection, ClipboardSelection::Primary);
                assert_eq!(data, "test");
            }
            _ => panic!("Expected ClipboardSet for primary"),
        }
    }

    #[test]
    fn test_osc_52_both_selections() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]52;pc;dGVzdA==\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ClipboardSet { selection, data } => {
                assert_eq!(selection, ClipboardSelection::Both);
                assert_eq!(data, "test");
            }
            _ => panic!("Expected ClipboardSet for both"),
        }
    }

    #[test]
    fn test_osc_52_clear_clipboard() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]52;c;\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ClipboardSet { selection, data } => {
                assert_eq!(selection, ClipboardSelection::Clipboard);
                assert_eq!(data, "");
            }
            _ => panic!("Expected ClipboardSet with empty data"),
        }
    }

    #[test]
    fn test_osc_8_hyperlink_with_params() {
        let (mut interceptor, _rx) = make_interceptor_with_sender();
        let input = b"\x1b]8;id=link1;https://example.com\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let (_, event) = interceptor.take_screen_marks().remove(0);
        match event {
            ScreenMark::HyperlinkStart(link) => {
                assert_eq!(link.id, Some("link1".to_string()));
                assert_eq!(link.uri, "https://example.com");
            }
            _ => panic!("Expected HyperlinkStart"),
        }
    }

    #[test]
    fn test_osc_9_notification_simple() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]9;Hello World\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::Notification(notif) => {
                assert_eq!(notif.body, "Hello World");
            }
            _ => panic!("Expected Notification"),
        }
    }

    #[test]
    fn test_kitty_graphics_display() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b_Ga=p,i=1\x1b\\";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::KittyImage(img) => {
                assert_eq!(img.action, KittyImageAction::Display);
                assert_eq!(img.image_id, Some(1));
            }
            _ => panic!("Expected KittyImage with display action"),
        }
    }

    #[test]
    fn test_kitty_graphics_delete() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b_Ga=d,i=5\x1b\\";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::KittyImage(img) => {
                assert_eq!(img.action, KittyImageAction::Delete);
                assert_eq!(img.image_id, Some(5));
            }
            _ => panic!("Expected KittyImage with delete action"),
        }
    }

    #[test]
    fn test_mouse_mode_1000() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b[?1000h";
        let output = interceptor.process(input);

        assert_eq!(output, input);
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::MouseModeChanged { mode, enabled } => {
                assert_eq!(mode, 1000);
                assert!(enabled);
            }
            _ => panic!("Expected MouseModeChanged"),
        }
    }

    #[test]
    fn test_mouse_mode_1006_disable() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b[?1006l";
        let output = interceptor.process(input);

        assert_eq!(output, input);
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::MouseModeChanged { mode, enabled } => {
                assert_eq!(mode, 1006);
                assert!(!enabled);
            }
            _ => panic!("Expected MouseModeChanged"),
        }
    }

    #[test]
    fn test_non_mouse_dec_modes_do_not_emit_mouse_event() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        // DECCKM (?1h), DECAWM (?7h), DECTCEM (?25l), AltScreen (?1049h), BracketedPaste (?2004h)
        let input = b"\x1b[?1h\x1b[?7h\x1b[?25l\x1b[?1049h\x1b[?2004h\x1b[?2004l\x1b[?1l";
        let output = interceptor.process(input);
        assert_eq!(output, input);
        let events: Vec<_> = rx.try_iter().collect();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, TermEvent::MouseModeChanged { .. })),
            "non-mouse DEC modes must not emit MouseModeChanged"
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, TermEvent::CursorVisibilityChanged(false))),
            "DECTCEM ?25l must emit CursorVisibilityChanged(false)"
        );
    }

    #[test]
    fn test_csi_verbatim_passthrough_preserves_colons_and_intermediates() {
        let (mut interceptor, _rx) = make_interceptor_with_sender();
        // Colon subparams (curly underline, ITU T.416 RGB fg & underline color) + DECSCUSR intermediate
        let input = b"\x1b[4:3m\x1b[38:2::255:128:64m\x1b[58:2::255:85:85m\x1b[2 q\x1b[;5H";
        let output = interceptor.process(input);
        assert_eq!(output, input);
    }

    #[test]
    fn test_dec_mode_2026_synchronized_output() {
        let (mut interceptor, _rx) = make_interceptor_with_sender();
        assert!(!interceptor.is_sync_output_active());
        interceptor.process(b"\x1b[?2026h\x1b[H\x1b[2J");
        assert!(interceptor.is_sync_output_active());
        interceptor.process(b"hello\x1b[?2026l");
        assert!(!interceptor.is_sync_output_active());
    }

    #[test]
    fn test_column_mode_is_taken_out() {
        let (mut interceptor, _rx) = make_interceptor_with_sender();
        for (input, output) in [
            ("a\x1b[?3lb", "ab"),
            ("\x1b[?3;4l", "\x1b[?4l"),
            ("\x1b[?7;03;25h", "\x1b[?7;25h"),
            // Neither two modes nor private ones.
            ("\x1b[?3:7l", "\x1b[?3:7l"),
            ("\x1b[3h", "\x1b[3h"),
        ] {
            assert_eq!(interceptor.process(input.as_bytes()), output.as_bytes(), "{input:?}");
        }
    }

    #[test]
    fn test_kitty_keyboard_query() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b[?u";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        assert!(matches!(event, TermEvent::KittyKeyboardQuery(_)));
    }

    #[test]
    fn test_osc_with_st_terminator() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]2;Test Title\x1b\\";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::WindowTitleChanged(title) => {
                assert_eq!(title, "Test Title");
            }
            _ => panic!("Expected WindowTitleChanged"),
        }
    }

    #[test]
    fn test_osc_7_file_url_with_hostname() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]7;file://myhost/home/user/projects\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::DirectoryChanged(dir) => {
                assert_eq!(dir, "/home/user/projects");
            }
            _ => panic!("Expected DirectoryChanged"),
        }
    }

    #[test]
    fn test_osc_7_file_url_encoded() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]7;file:///home/user/my%20folder\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::DirectoryChanged(dir) => {
                assert_eq!(dir, "/home/user/my folder");
            }
            _ => panic!("Expected DirectoryChanged with decoded path"),
        }
    }

    #[test]
    fn test_osc_10_foreground_query() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]10;?\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorQuery(target) => {
                assert_eq!(target, ColorTarget::Foreground);
            }
            _ => panic!("Expected ColorQuery for foreground"),
        }
    }

    #[test]
    fn test_osc_11_background_query() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]11;?\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorQuery(target) => {
                assert_eq!(target, ColorTarget::Background);
            }
            _ => panic!("Expected ColorQuery for background"),
        }
    }

    #[test]
    fn test_osc_12_cursor_query() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]12;?\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorQuery(target) => {
                assert_eq!(target, ColorTarget::Cursor);
            }
            _ => panic!("Expected ColorQuery for cursor"),
        }
    }

    #[test]
    fn test_osc_4_multiple_colors() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]4;0;rgb:00/00/00;1;rgb:ff/ff/ff\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let events: Vec<_> = rx.try_iter().collect();
        assert_eq!(events.len(), 2);

        match &events[0] {
            TermEvent::ColorChanged {
                target: ColorTarget::Palette(0),
                color: Some(c),
            } => {
                assert_eq!(*c, ColorSpec { r: 0, g: 0, b: 0 });
            }
            _ => panic!("Expected palette 0 color"),
        }
        match &events[1] {
            TermEvent::ColorChanged {
                target: ColorTarget::Palette(1),
                color: Some(c),
            } => {
                assert_eq!(
                    *c,
                    ColorSpec {
                        r: 255,
                        g: 255,
                        b: 255
                    }
                );
            }
            _ => panic!("Expected palette 1 color"),
        }
    }

    #[test]
    fn test_osc_22_cursor_shapes() {
        let shapes = [
            ("block", CursorShape::Block),
            ("underline", CursorShape::Underline),
            ("bar", CursorShape::Bar),
            ("ibeam", CursorShape::Bar),
            ("", CursorShape::Default),
        ];

        for (input_shape, expected) in shapes {
            let (mut interceptor, rx) = make_interceptor_with_sender();
            let input = format!("\x1b]22;{}\x07", input_shape);
            interceptor.process(input.as_bytes());

            let event = rx.try_recv().unwrap();
            match event {
                TermEvent::CursorShapeChanged(shape) => {
                    assert_eq!(shape, expected, "Failed for input: {}", input_shape);
                }
                _ => panic!("Expected CursorShapeChanged for {}", input_shape),
            }
        }
    }

    #[test]
    fn test_color_spec_hex_format() {
        assert_eq!(
            ColorSpec::from_rgb_str("#000000"),
            Some(ColorSpec { r: 0, g: 0, b: 0 })
        );
        assert_eq!(
            ColorSpec::from_rgb_str("#ffffff"),
            Some(ColorSpec {
                r: 255,
                g: 255,
                b: 255
            })
        );
        assert_eq!(
            ColorSpec::from_rgb_str("#AABBCC"),
            Some(ColorSpec {
                r: 170,
                g: 187,
                b: 204
            })
        );
    }

    #[test]
    fn test_color_spec_rgb_4digit() {
        assert_eq!(
            ColorSpec::from_rgb_str("rgb:ffff/0000/0000"),
            Some(ColorSpec { r: 255, g: 0, b: 0 })
        );
    }

    #[test]
    fn test_osc_5_special_color_set() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]5;0;rgb:ff/00/00\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::Bold);
                assert_eq!(color, Some(ColorSpec { r: 255, g: 0, b: 0 }));
            }
            _ => panic!("Expected ColorChanged event"),
        }
    }

    #[test]
    fn test_osc_5_special_color_query() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]5;1;?\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorQuery(target) => {
                assert_eq!(target, ColorTarget::Underline);
            }
            _ => panic!("Expected ColorQuery event"),
        }
    }

    #[test]
    fn test_osc_6_disable_special_color() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]6;0;2\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event1 = rx.try_recv().unwrap();
        match event1 {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::Bold);
                assert!(color.is_none());
            }
            _ => panic!("Expected ColorChanged event"),
        }
        let event2 = rx.try_recv().unwrap();
        match event2 {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::Blink);
                assert!(color.is_none());
            }
            _ => panic!("Expected ColorChanged event"),
        }
    }

    #[test]
    fn test_osc_13_mouse_foreground() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]13;rgb:00/ff/00\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::MouseForeground);
                assert_eq!(color, Some(ColorSpec { r: 0, g: 255, b: 0 }));
            }
            _ => panic!("Expected ColorChanged event"),
        }
    }

    #[test]
    fn test_osc_14_mouse_background() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]14;?\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorQuery(target) => {
                assert_eq!(target, ColorTarget::MouseBackground);
            }
            _ => panic!("Expected ColorQuery event"),
        }
    }

    #[test]
    fn test_osc_21_kitty_colors() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let mut run = |payload: &str| -> Vec<String> {
            assert!(interceptor.process(format!("\x1b]21;{payload}\x1b\\").as_bytes()).is_empty());
            rx.try_iter()
                .map(|event| match event {
                    TermEvent::ColorChanged { target, color } => {
                        format!("{target:?} {}", color.map_or("reset".into(), |c| c.to_hex()))
                    }
                    TermEvent::KittyColorQuery(fields) => fields
                        .iter()
                        .map(|(text, target)| format!("{text}{target:?}"))
                        .collect::<Vec<_>>()
                        .join(" "),
                    other => panic!("{other:?}"),
                })
                .collect()
        };
        // Set, make dynamic, and reset, as in the documentation of Kitty.
        assert_eq!(
            run("foreground=green;cursor=;background"),
            ["Foreground #00ff00", "Cursor reset", "Background reset"]
        );
        assert_eq!(run("7=#102030@0.5; 8 ;300=red;-1"), ["Palette(7) #102030", "Palette(8) reset"]);
        // These have no dynamic color.
        assert_eq!(run("foreground=;9="), [""; 0]);
        // One answer, after what is set before it.
        assert_eq!(
            run("selection_background=white;selection_background=?;3=?;cursor_text=?;nonsense=?"),
            [
                "SelectionBackground #ffffff",
                "selection_background=Some(SelectionBackground) 3=Some(Palette(3)) \
                 cursor_text=None unknown=bm9uc2Vuc2UNone"
            ]
        );
        // What is asked for before a change is answered before it.
        assert_eq!(
            run("cursor=?;3=?;cursor=red"),
            ["cursor=Some(Cursor) 3=Some(Palette(3))", "Cursor #ff0000"]
        );
        // The answer is input of the shell: no text of the program as it is.
        assert_eq!(run("\ntouch x\n=?"), ["unknown=dG91Y2ggeANone"]);
        assert_eq!(run(&format!("{}=?", "a".repeat(200))), [""; 0]);
    }

    #[test]
    fn test_osc_105_reset_special_colors() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]105;0;1\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let events: Vec<_> = rx.try_iter().collect();
        assert_eq!(events.len(), 2);
        match &events[0] {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(*target, ColorTarget::Bold);
                assert!(color.is_none());
            }
            _ => panic!("Expected ColorChanged event"),
        }
        match &events[1] {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(*target, ColorTarget::Underline);
                assert!(color.is_none());
            }
            _ => panic!("Expected ColorChanged event"),
        }
    }

    #[test]
    fn test_osc_105_reset_all_special_colors() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]105;\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let events: Vec<_> = rx.try_iter().collect();
        assert_eq!(events.len(), 5);
    }

    #[test]
    fn test_osc_113_reset_mouse_foreground() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]113;\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::MouseForeground);
                assert!(color.is_none());
            }
            _ => panic!("Expected ColorChanged event"),
        }
    }

    #[test]
    fn test_osc_114_reset_mouse_background() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]114;\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorChanged { target, color } => {
                assert_eq!(target, ColorTarget::MouseBackground);
                assert!(color.is_none());
            }
            _ => panic!("Expected ColorChanged event"),
        }
    }

    #[test]
    fn test_osc_51_emacs_shell_command() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]51;e;find-file;/tmp/test.txt\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::EmacsShellCommand { command, args } => {
                assert_eq!(command, "find-file");
                assert_eq!(args, vec!["/tmp/test.txt"]);
            }
            _ => panic!("Expected EmacsShellCommand event"),
        }
    }

    #[test]
    fn test_osc_51_shell_integration() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]51;A\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        assert!(matches!(
            event,
            TermEvent::ShellIntegration(ShellIntegrationMark::PromptStart)
        ));
    }

    #[test]
    fn test_osc_440_mintty_notification() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]440;1;Build complete\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::Notification(notif) => {
                assert_eq!(notif.body, "Build complete");
                assert_eq!(notif.urgency, NotificationUrgency::Normal);
            }
            _ => panic!("Expected Notification event"),
        }
    }

    #[test]
    fn test_osc_440_mintty_critical() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]440;2;Error occurred\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::Notification(notif) => {
                assert_eq!(notif.body, "Error occurred");
                assert_eq!(notif.urgency, NotificationUrgency::Critical);
            }
            _ => panic!("Expected Notification event"),
        }
    }

    #[test]
    fn test_osc_633_vscode_shell_integration() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]633;A\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        assert!(matches!(
            event,
            TermEvent::ShellIntegration(ShellIntegrationMark::PromptStart)
        ));
    }

    #[test]
    fn test_osc_633_vscode_cwd() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]633;P;Cwd=/home/user\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::DirectoryChanged(dir) => {
                assert_eq!(dir, "/home/user");
            }
            _ => panic!("Expected DirectoryChanged event"),
        }
    }

    #[test]
    fn test_osc_633_command_finished() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]633;D;0\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ShellIntegration(ShellIntegrationMark::CommandFinished { exit_code }) => {
                assert_eq!(exit_code, Some(0));
            }
            _ => panic!("Expected ShellIntegration CommandFinished event"),
        }
    }

    #[test]
    fn test_osc_5522_kitty_clipboard() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]5522;c;SGVsbG8=\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ClipboardSet { selection, data } => {
                assert_eq!(selection, ClipboardSelection::Clipboard);
                assert_eq!(data, "Hello");
            }
            _ => panic!("Expected ClipboardSet event"),
        }
    }

    #[test]
    fn test_osc_30001_color_stack_push() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]30001;10;rgb:ff/00/00;11;rgb:00/ff/00\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorStackPush(colors) => {
                assert_eq!(colors.len(), 2);
                assert_eq!(colors[0].0, ColorTarget::Foreground);
                assert_eq!(colors[0].1, Some(ColorSpec { r: 255, g: 0, b: 0 }));
                assert_eq!(colors[1].0, ColorTarget::Background);
                assert_eq!(colors[1].1, Some(ColorSpec { r: 0, g: 255, b: 0 }));
            }
            _ => panic!("Expected ColorStackPush event"),
        }
    }

    #[test]
    fn test_osc_30101_color_stack_pop() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]30101;2\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorStackPop(count) => {
                assert_eq!(count, Some(2));
            }
            _ => panic!("Expected ColorStackPop event"),
        }
    }

    #[test]
    fn test_osc_30101_color_stack_pop_default() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]30101;\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::ColorStackPop(count) => {
                assert!(count.is_none());
            }
            _ => panic!("Expected ColorStackPop event"),
        }
    }

    #[test]
    fn test_osc_666_termprop() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]666;current-file=/home/user/test.txt\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::TermProp { name, value } => {
                assert_eq!(name, "current-file");
                assert_eq!(value, "/home/user/test.txt");
            }
            _ => panic!("Expected TermProp event"),
        }
    }

    #[test]
    fn test_osc_701_locale() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]701;en_US.UTF-8\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::LocaleChanged(locale) => {
                assert_eq!(locale, "en_US.UTF-8");
            }
            _ => panic!("Expected LocaleChanged event"),
        }
    }

    #[test]
    fn test_osc_9001_windows_terminal_action() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]9001;SetMark;arg1;arg2\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::WindowsTerminalAction { action, args } => {
                assert_eq!(action, "SetMark");
                assert_eq!(args, vec!["arg1", "arg2"]);
            }
            _ => panic!("Expected WindowsTerminalAction event"),
        }
    }

    #[test]
    fn test_osc_7750_emoji_style() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]7750;text\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::EmojiStyleChanged(style) => {
                assert_eq!(style, "text");
            }
            _ => panic!("Expected EmojiStyleChanged event"),
        }
    }

    #[test]
    fn test_osc_7770_font_size() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]7770;14\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::FontSizeChanged(size) => {
                assert_eq!(size, 14);
            }
            _ => panic!("Expected FontSizeChanged event"),
        }
    }

    #[test]
    fn test_osc_7777_window_size_query() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]7777;\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        assert!(matches!(event, TermEvent::WindowSizeQuery(14)));
    }

    #[test]
    fn test_csi_size_queries() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        assert!(interceptor.process(b"\x1b[14t\x1b[16t\x1b[18t").is_empty());
        for want in [14, 16, 18] {
            assert!(matches!(rx.try_recv().unwrap(), TermEvent::WindowSizeQuery(kind) if kind == want));
        }
        // Other window operations are not questions about the size.
        assert_eq!(interceptor.process(b"\x1b[22;0t"), b"\x1b[22;0t");
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn test_csi_22_j_move_screen_to_scrollback() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b[22J";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        assert!(matches!(event, TermEvent::MoveScreenToScrollback));
    }

    #[test]
    fn test_csi_unscroll_default() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b[+T";
        let output = interceptor.process(input);

        assert_eq!(output, b"\x1b[1T");
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::Unscroll(lines) => {
                assert_eq!(lines, 1);
            }
            _ => panic!("Expected Unscroll event"),
        }
    }

    #[test]
    fn test_csi_unscroll_with_count() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b[5+T";
        let output = interceptor.process(input);

        assert_eq!(output, b"\x1b[5T");
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::Unscroll(lines) => {
                assert_eq!(lines, 5);
            }
            _ => panic!("Expected Unscroll event"),
        }
    }

    #[test]
    fn test_osc_51_emacs_shell_command_no_args() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]51;e;save-buffer\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::EmacsShellCommand { command, args } => {
                assert_eq!(command, "save-buffer");
                assert!(args.is_empty());
            }
            _ => panic!("Expected EmacsShellCommand event"),
        }
    }

    #[test]
    fn test_osc_701_locale_changed() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]701;en_US.UTF-8\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::LocaleChanged(locale) => {
                assert_eq!(locale, "en_US.UTF-8");
            }
            _ => panic!("Expected LocaleChanged event"),
        }
    }

    #[test]
    fn test_osc_666_term_prop() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1b]666;mykey=myvalue\x07";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::TermProp { name, value } => {
                assert_eq!(name, "mykey");
                assert_eq!(value, "myvalue");
            }
            _ => panic!("Expected TermProp event"),
        }
    }

    #[test]
    fn test_sixel_basic() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let input = b"\x1bP0;0;0q\"1;1;2;2#0;2;100;0;0??-??$\x1b\\";
        let output = interceptor.process(input);

        assert!(output.is_empty());
        let event = rx.try_recv().unwrap();
        match event {
            TermEvent::SixelImage(img) => {
                assert_eq!(img.width, 2);
                assert_eq!(img.height, 2);
                assert!(!img.data.is_empty());
            }
            _ => panic!("Expected SixelImage event"),
        }
    }

    #[test]
    fn test_sixel_detection() {
        let mut interceptor = OscInterceptor::new();
        let input = b"\x1bPq\x1b\\";
        let output = interceptor.process(input);
        assert!(!output.is_empty());
    }

    #[test]
    fn test_kitty_keyboard_mode3_pop_underflow_cap_and_ris() {
        let mut interceptor = OscInterceptor::new();
        // Set flags = 3 (disambiguate | report_event_types)
        interceptor.process(b"\x1b[>3u");
        assert_eq!(interceptor.kitty_keyboard_flags().to_bits(), 3);

        // Mode 3 with flags = 1 must clear bit 0 while keeping bit 1
        interceptor.process(b"\x1b[>1;3u");
        assert_eq!(interceptor.kitty_keyboard_flags().to_bits(), 2);

        // Popping more than stack depth must reset flags to 0
        interceptor.process(b"\x1b[<10u");
        assert_eq!(interceptor.kitty_keyboard_flags().to_bits(), 0);

        // Stack depth must remain bounded under flood
        for _ in 0..100 {
            interceptor.process(b"\x1b[>1u");
        }
        assert!(interceptor.kitty_keyboard_stack.len() <= 64);

        // RIS (ESC c) must reset both flags and stack
        interceptor.process(b"\x1bc");
        assert_eq!(interceptor.kitty_keyboard_flags().to_bits(), 0);
        assert!(interceptor.kitty_keyboard_stack.is_empty());
    }

    #[test]
    fn test_audit_h1_h2_h3_m1_m3_protocol_hardening() {
        // H1: UTF-8 multibyte in ColorSpec::from_rgb_str must never panic
        assert!(ColorSpec::from_rgb_str("#한글").is_none());
        assert!(ColorSpec::from_rgb_str("rgb:한/0/0").is_none());
        assert_eq!(
            ColorSpec::from_rgb_str("#ff00aa"),
            Some(ColorSpec {
                r: 255,
                g: 0,
                b: 170
            })
        );

        let mut interceptor = OscInterceptor::new();
        let ch = crate::event::create_event_channel();
        interceptor.set_event_sender(ch.sender());

        // H1 via OSC 10 PTY stream: must not panic
        interceptor.process("\x1b]10;#한글\x07".as_bytes());

        // H2: Kitty continuation chunk omitting i=<id> reuses active_kitty_chunk_id and cleans up,
        // while an interleaved Delete (`a=d`) must NOT hijack or prematurely finalize the upload.
        interceptor.process(b"\x1b_Ga=T,f=100,i=42,m=1;SGVs\x1b\\");
        interceptor.process(b"\x1b_Ga=d\x1b\\");
        assert_eq!(interceptor.active_kitty_chunk_id, Some((42, 0)));
        assert!(interceptor.kitty_image_chunks.contains_key(&(42, 0)));
        interceptor.process(b"\x1b_Gm=0;bG8=\x1b\\");
        assert!(interceptor.kitty_image_chunks.is_empty());
        assert!(interceptor.kitty_image_meta.is_empty());
        assert!(interceptor.active_kitty_chunk_id.is_none());
        let events = ch.drain();
        assert!(
            events.iter().any(|e| matches!(
                e,
                TermEvent::KittyImage(img) if img.action == KittyImageAction::TransmitAndDisplay && img.image_id == Some(42)
            )),
            "chunked Kitty transfer omitting i= on continuation must emit KittyImage even after interleaved a=d"
        );

        // H3: Unbounded CSI intermediate bytes must be capped and discarded until CSI final byte
        let mut flood = vec![0x1B, b'['];
        flood.extend(std::iter::repeat_n(b' ', 5000));
        flood.extend_from_slice(b"mOK");
        let out = interceptor.process(&flood);
        assert_eq!(out, b"OK");
        assert!(interceptor.csi_raw.len() <= MAX_CSI_RAW_LEN);

        // M1: ESC ESC \ inside OSC must terminate properly at ST
        let out_m1 = interceptor.process(b"\x1b]2;Title\x1b\x1b\\AFTER");
        assert_eq!(out_m1, b"AFTER");

        // M3: Malformed OSC 52;c (missing second ';') must NOT emit empty ClipboardSet
        let _ = ch.drain();
        interceptor.process(b"\x1b]52;c\x07");
        let evs_52 = ch.drain();
        assert!(
            !evs_52
                .iter()
                .any(|e| matches!(e, TermEvent::ClipboardSet { .. })),
            "malformed OSC 52;c must not wipe clipboard"
        );
    }

    #[test]
    fn test_osc_7501_program_status_protocol() {
        let ch = crate::event::EventChannel::new();
        let mut interceptor = OscInterceptor::new();
        interceptor.set_event_sender(ch.sender());

        // 1. Feature detection query
        let out = interceptor.process(b"\x1b]7501;?\x1b\\");
        assert!(out.is_empty());
        let events = ch.drain();
        assert!(matches!(events.as_slice(), [TermEvent::ProgramStatusQuery]));

        // 2. Working with progress, id, app, base64 title & msg
        // title="Build" (QnVpbGQ=), msg="Running tests" (UnVubmluZyB0ZXN0cw==)
        let _ = interceptor.process(
            b"\x1b]7501;state=working:progress=42:id=ci/unit-tests:app=cargo:title=QnVpbGQ=:msg=UnVubmluZyB0ZXN0cw==\x1b\\",
        );
        let events = ch.drain();
        assert_eq!(events.len(), 1);
        match &events[0] {
            TermEvent::ProgramStatus(st) => {
                assert_eq!(st.state, ProgramStatusState::Working);
                assert_eq!(st.kind, None);
                assert_eq!(st.progress, Some(42));
                assert_eq!(st.id.as_deref(), Some("ci/unit-tests"));
                assert_eq!(st.app.as_deref(), Some("cargo"));
                assert_eq!(st.title.as_deref(), Some("Build"));
                assert_eq!(st.msg.as_deref(), Some("Running tests"));
            }
            other => panic!("Expected ProgramStatus, got {:?}", other),
        }

        // 3. Fresh shell prompt (OSC 133;A) auto-clears stale `working` state
        let _ = interceptor.process(b"\x1b]133;A\x07");
        let events = ch.drain();
        assert!(events.iter().any(|e| matches!(
            e,
            TermEvent::ProgramStatus(st) if st.state == ProgramStatusState::Clear
        )));

        // 4. `done` state persists across OSC 133;A
        let _ = interceptor.process(b"\x1b]7501;state=done:app=cargo\x07");
        let _ = ch.drain();
        let _ = interceptor.process(b"\x1b]133;A\x07");
        let events = ch.drain();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, TermEvent::ProgramStatus(_))),
            "done state must persist across OSC 133;A"
        );

        // 5. Blocked with kind=permission
        let _ = interceptor
            .process(b"\x1b]7501;state=blocked:kind=permission:app=terraform\x1b\\");
        let events = ch.drain();
        assert!(matches!(
            events.as_slice(),
            [TermEvent::ProgramStatus(ProgramStatus {
                state: ProgramStatusState::Blocked,
                kind: Some(ProgramStatusBlockedKind::Permission),
                ..
            })]
        ));

        // 6. Spec rejections: kind on non-blocked, progress on done, >100 progress, unknown state, bad id
        let _ = interceptor.process(b"\x1b]7501;state=working:kind=permission\x07");
        let _ = interceptor.process(b"\x1b]7501;state=done:progress=50\x07");
        let _ = interceptor.process(b"\x1b]7501;state=working:progress=101\x07");
        let _ = interceptor.process(b"\x1b]7501;state=bogus\x07");
        let _ = interceptor.process(b"\x1b]7501;state=working:id=bad/seg/with spaces\x07");
        assert!(ch.drain().is_empty(), "invalid OSC 7501 reports must be discarded");
    }

    #[test]
    fn programs_get_the_name_that_is_set() {
        let ch = crate::event::EventChannel::new();
        let mut interceptor = OscInterceptor::new();
        interceptor.set_event_sender(ch.sender());
        let mut answer = |name: Option<&str>| {
            if let Some(name) = name {
                interceptor.set_terminal_name(name);
            }
            let _ = interceptor.process(b"\x1b[>q");
            match ch.drain().pop() {
                Some(TermEvent::TerminalReply(reply)) => reply,
                other => panic!("no reply: {other:?}"),
            }
        };
        assert!(answer(None).starts_with("\x1bP>|emacs-vtermrs "));
        assert_eq!(answer(Some("ghostty 1.2.0")), "\x1bP>|ghostty 1.2.0\x1b\\");
        // Nothing that ends the answer and types something.
        assert!(answer(Some("x\x1b\\rm\r")).starts_with("\x1bP>|emacs-vtermrs "));
    }

    #[test]
    fn test_zellij_protocols_focus_paste_sync_decrqm_xtversion() {
        let ch = crate::event::EventChannel::new();
        let mut interceptor = OscInterceptor::new();
        interceptor.set_event_sender(ch.sender());

        // 1. DEC ?1004 (Focus Events) & DEC ?2004 (Bracketed Paste)
        let _ = interceptor.process(b"\x1b[?1004h\x1b[?2004h");
        let evs = ch.drain();
        assert!(evs.iter().any(|e| matches!(e, TermEvent::FocusEventsChanged(true))));
        assert!(evs.iter().any(|e| matches!(e, TermEvent::BracketedPasteChanged(true))));

        // 2. DECRQM (CSI ? Pm $ p) reports status=1 (set) for 1004/2004 and status=2 (reset) for 2026
        let _ = interceptor.process(b"\x1b[?1004$p\x1b[?2004$p\x1b[?2026$p");
        let evs = ch.drain();
        assert!(evs.iter().any(|e| matches!(e, TermEvent::TerminalReply(s) if s == "\x1b[?1004;1$y")));
        assert!(evs.iter().any(|e| matches!(e, TermEvent::TerminalReply(s) if s == "\x1b[?2004;1$y")));
        assert!(evs.iter().any(|e| matches!(e, TermEvent::TerminalReply(s) if s == "\x1b[?2026;2$y")));

        // 3. Legacy DCS =1s / =2s Synchronized Output
        assert!(!interceptor.is_sync_output_active());
        let _ = interceptor.process(b"\x1bP=1s\x1b\\");
        assert!(interceptor.is_sync_output_active());
        let _ = interceptor.process(b"\x1bP=2s\x1b\\");
        assert!(!interceptor.is_sync_output_active());

        // 4. XTVERSION (CSI > q)
        let _ = interceptor.process(b"\x1b[>q");
        let evs = ch.drain();
        assert!(evs.iter().any(|e| matches!(
            e,
            TermEvent::TerminalReply(s) if s.starts_with("\x1bP>|emacs-vtermrs ") && s.ends_with("\x1b\\")
        )));

        // 5. DECSTR resets focus_events & bracketed_paste
        let _ = interceptor.process(b"\x1b[!p");
        let evs = ch.drain();
        assert!(evs.iter().any(|e| matches!(e, TermEvent::FocusEventsChanged(false))));
        assert!(evs.iter().any(|e| matches!(e, TermEvent::BracketedPasteChanged(false))));

        // 6. snapshot_protocol_events captures active modes & per-ID program status for reattach
        let _ = interceptor.process(
            b"\x1b[?1000h\x1b[?1004h\x1b[?2004h\x1b]7501;state=working:progress=50:id=job/a:app=cargo\x07\x1b]7501;state=done:id=job/b:app=lint\x07",
        );
        let _ = ch.drain();
        // Selective clear of job/a must preserve job/b (P-01 / P-02)
        let _ = interceptor.process(b"\x1b]7501;state=clear:id=job/a\x07");
        let _ = ch.drain();
        let snap = interceptor.snapshot_protocol_events();
        assert!(snap.iter().any(|e| matches!(e, TermEvent::MouseModeChanged { mode: 1000, enabled: true })));
        assert!(snap.iter().any(|e| matches!(e, TermEvent::FocusEventsChanged(true))));
        assert!(snap.iter().any(|e| matches!(e, TermEvent::BracketedPasteChanged(true))));
        assert!(!snap.iter().any(|e| matches!(
            e,
            TermEvent::ProgramStatus(ProgramStatus { id: Some(ref id), .. }) if id == "job/a"
        )));
        assert!(snap.iter().any(|e| matches!(
            e,
            TermEvent::ProgramStatus(ProgramStatus { state: ProgramStatusState::Done, id: Some(ref id), .. }) if id == "job/b"
        )));
    }

    #[test]
    fn test_v0150_protocol_parity_osc_fixes() {
        let (mut interceptor, rx) = make_interceptor_with_sender();

        // 1. Kitty Graphics a=q emits TerminalReply OK (suppressed when q=1)
        let out = interceptor.process(b"\x1b_Ga=q,i=31,s=1,v=1,f=24;AAAA\x1b\\");
        assert!(out.is_empty());
        let events: Vec<_> = rx.try_iter().collect();
        assert!(
            events.iter().any(|e| matches!(e, TermEvent::TerminalReply(s) if s == "\x1b_Gi=31;OK\x1b\\")),
            "a=q must emit Kitty OK reply, got: {:?}",
            events
        );
        let out_q1 = interceptor.process(b"\x1b_Ga=q,i=32,q=1,s=1,v=1,f=24;AAAA\x1b\\");
        assert!(out_q1.is_empty());
        let events_q1: Vec<_> = rx.try_iter().collect();
        assert!(
            !events_q1.iter().any(|e| matches!(e, TermEvent::TerminalReply(_))),
            "a=q with q=1 must suppress OK reply"
        );

        // 2. XTerm OSC 17/117 = SelectionBackground, OSC 19/119 = SelectionForeground
        let _ = interceptor.process(b"\x1b]17;?\x07\x1b]19;?\x07\x1b]117\x07\x1b]119\x07");
        let sel_events: Vec<_> = rx.try_iter().collect();
        assert!(matches!(sel_events.first(), Some(TermEvent::ColorQuery(ColorTarget::SelectionBackground))));
        assert!(matches!(sel_events.get(1), Some(TermEvent::ColorQuery(ColorTarget::SelectionForeground))));
        assert!(matches!(sel_events.get(2), Some(TermEvent::ColorChanged { target: ColorTarget::SelectionBackground, color: None })));
        assert!(matches!(sel_events.get(3), Some(TermEvent::ColorChanged { target: ColorTarget::SelectionForeground, color: None })));

        // 3. OSC 13 chains MouseForeground -> MouseBackground
        let _ = interceptor.process(b"\x1b]13;?;?\x07");
        let mouse_events: Vec<_> = rx.try_iter().collect();
        assert_eq!(mouse_events.len(), 2);
        assert!(matches!(mouse_events[0], TermEvent::ColorQuery(ColorTarget::MouseForeground)));
        assert!(matches!(mouse_events[1], TermEvent::ColorQuery(ColorTarget::MouseBackground)));

        // 4. Empty-payload OSC 30001 pushes current colors
        let out_push = interceptor.process(b"\x1b]30001\x07");
        assert!(out_push.is_empty());
        let push_events: Vec<_> = rx.try_iter().collect();
        assert!(matches!(push_events.first(), Some(TermEvent::ColorStackPush(v)) if v.is_empty()));

        // 5. DECRQM CSI ? 1 $ p tracks DECCKM (?1h / ?1l)
        let _ = interceptor.process(b"\x1b[?1$p\x1b[?1h\x1b[?1$p");
        let decrqm: Vec<String> = rx
            .try_iter()
            .filter_map(|e| match e {
                TermEvent::TerminalReply(s) => Some(s),
                _ => None,
            })
            .collect();
        assert_eq!(decrqm, vec!["\x1b[?1;2$y", "\x1b[?1;1$y"]);
    }

    fn replies(rx: &crossbeam_channel::Receiver<TermEvent>) -> Vec<String> {
        rx.try_iter()
            .filter_map(|e| match e {
                TermEvent::TerminalReply(s) => Some(s),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn test_kitty_query_non_direct_medium_is_not_confirmed() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        for medium in ["f", "t", "s"] {
            let seq = format!("\x1b_Gi=1,a=q,t={medium},f=24,s=1,v=1;L25vbmV4aXN0ZW50\x1b\\");
            interceptor.process(seq.as_bytes());
            let got = replies(&rx);
            assert_eq!(got.len(), 1, "t={medium}: {got:?}");
            assert!(got[0].starts_with("\x1b_Gi=1;EINVAL:"), "t={medium}: {got:?}");
        }
    }

    #[test]
    fn test_osc_5522_packets_never_set_clipboard() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        for meta in ["type=read", "id=a1:type=read", "type=wdata:mime=dGV4dA=="] {
            let out = interceptor.process(format!("\x1b]5522;{meta};dGV4dC9wbGFpbg==\x1b\\").as_bytes());
            assert!(out.is_empty());
            let events: Vec<_> = rx.try_iter().collect();
            assert!(
                !events.iter().any(|e| matches!(e, TermEvent::ClipboardSet { .. } | TermEvent::ClipboardQuery(_))),
                "{meta}: {events:?}"
            );
        }
    }

    #[test]
    fn test_osc_5522_read_reports_unsupported() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        interceptor.process(b"\x1b]5522;id=a1:type=read;dGV4dC9wbGFpbg==\x1b\\");
        assert_eq!(replies(&rx), ["\x1b]5522;type=read:status=ENOSYS:id=a1\x1b\\"]);
        // The reply is typed into the shell, so a hostile id must not be echoed.
        interceptor.process(b"\x1b]5522;id=a\nb:type=read;\x1b\\");
        assert_eq!(replies(&rx), ["\x1b]5522;type=read:status=ENOSYS\x1b\\"]);
    }

    #[test]
    fn test_kitty_keyboard_flags_are_per_screen() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let flags = |rx: &crossbeam_channel::Receiver<TermEvent>| -> Vec<u32> {
            rx.try_iter()
                .filter_map(|e| match e {
                    TermEvent::KittyKeyboardQuery(bits) => Some(bits),
                    _ => None,
                })
                .collect()
        };
        interceptor.process(b"\x1b[>2u\x1b[?1049h");
        interceptor.process(b"\x1b[?u");
        assert_eq!(flags(&rx), [0]);
        // Repeated enable must not swap back.
        interceptor.process(b"\x1b[>1u\x1b[?1049h\x1b[?u");
        assert_eq!(flags(&rx), [1]);
        // The application dies without popping its flags.
        interceptor.process(b"\x1b[?1049l\x1b[?u");
        assert_eq!(flags(&rx), [2]);
        interceptor.process(b"\x1b[?1049l\x1b[?u");
        assert_eq!(flags(&rx), [2]);
    }

    #[test]
    fn full_reset_restores_the_palette() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let palette = |rx: &crossbeam_channel::Receiver<TermEvent>| {
            rx.try_iter()
                .filter(|event| matches!(event, TermEvent::ColorChanged { color: None, .. }))
                .count()
        };
        interceptor.process(b"\x1bc");
        assert_eq!(palette(&rx), 0);
        interceptor.process(b"\x1b]4;1;#102030\x07\x1bc");
        assert_eq!(palette(&rx), 256);
        interceptor.process(b"\x1bc");
        assert_eq!(palette(&rx), 0);
    }

    #[test]
    fn test_kitty_delete_selectors() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let mut run = |keys: &str| -> Vec<(Option<u32>, bool)> {
            interceptor.process(format!("\x1b_Ga=d{keys}\x1b\\").as_bytes());
            rx.try_iter()
                .filter_map(|e| match e {
                    TermEvent::KittyImage(img) => Some((img.image_id, img.free_data)),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(run(",d=a"), [(None, false)]);
        assert_eq!(run(",d=A,i=7"), [(None, true)]);
        assert_eq!(run(",d=i,i=7"), [(Some(7), false)]);
        assert_eq!(run(",d=I,i=7"), [(Some(7), true)]);
        // One placement: others can still show the data.
        assert_eq!(run(",d=i,i=7,p=2"), [(Some(7), false)]);
        assert_eq!(run(",d=I,i=7,p=2"), [(Some(7), false)]);
        // Selectors this module cannot resolve must not delete everything.
        for keys in [",d=c", ",d=C", ",d=p,x=1,y=1", ",d=z,z=1", ",d=i"] {
            assert_eq!(run(keys), [], "{keys}");
        }
        // Without `d` the long-standing behaviour stays: id, or everything.
        assert_eq!(run(",i=7"), [(Some(7), true)]);
        assert_eq!(run(""), [(None, true)]);
    }

    #[test]
    fn test_v0151_kitty_query_rejected_replies_einval_and_respects_quiet() {
        let (mut interceptor, rx) = make_interceptor_with_sender();

        // Invalid base64 with q=0 must reply EINVAL, never OK
        let _ = interceptor.process(b"\x1b_Ga=q,i=31,s=1,v=1,f=24;!!!\x1b\\");
        let ev0: Vec<_> = rx.try_iter().collect();
        assert!(
            ev0.iter().any(|e| matches!(e, TermEvent::TerminalReply(s) if s.starts_with("\x1b_Gi=31;EINVAL:") && s.ends_with("\x1b\\"))),
            "rejected a=q (q=0) must emit EINVAL, got: {:?}",
            ev0
        );
        assert!(!ev0.iter().any(|e| matches!(e, TermEvent::TerminalReply(s) if s.contains(";OK"))));

        // Rejected with q=1 still emits EINVAL (q=1 suppresses OK only)
        let _ = interceptor.process(b"\x1b_Ga=q,i=32,q=1,s=1,v=1,f=24;!!!\x1b\\");
        let ev1: Vec<_> = rx.try_iter().collect();
        assert!(
            ev1.iter().any(|e| matches!(e, TermEvent::TerminalReply(s) if s.starts_with("\x1b_Gi=32;EINVAL:"))),
            "rejected a=q (q=1) must still emit EINVAL, got: {:?}",
            ev1
        );

        // Rejected with q=2 suppresses error reply too
        let _ = interceptor.process(b"\x1b_Ga=q,i=33,q=2,s=1,v=1,f=24;!!!\x1b\\");
        let ev2: Vec<_> = rx.try_iter().collect();
        assert!(
            !ev2.iter().any(|e| matches!(e, TermEvent::TerminalReply(_))),
            "rejected a=q (q=2) must suppress error reply, got: {:?}",
            ev2
        );
    }

    #[test]
    fn test_v0154_osc30001_mouse_fg_bg_and_cursor_shape_visibility_snapshot_reset() {
        let (mut interceptor, rx) = make_interceptor_with_sender();

        // 1. OSC 30001 supports 13 (MouseForeground) and 14 (MouseBackground)
        let out = interceptor.process(b"\x1b]30001;13;rgb:ff/00/00;14;rgb:00/ff/00\x07");
        assert!(out.is_empty(), "OSC 30001 with 13/14 must be consumed, got: {:?}", out);
        let events: Vec<_> = rx.try_iter().collect();
        assert!(
            events.iter().any(|e| matches!(
                e,
                TermEvent::ColorStackPush(v)
                    if v.len() == 2
                        && v[0].0 == ColorTarget::MouseForeground
                        && v[1].0 == ColorTarget::MouseBackground
            )),
            "expected ColorStackPush with MouseForeground & MouseBackground, got: {:?}",
            events
        );

        // 2. DECSCUSR + DECTCEM hide are tracked and included in snapshot_full_protocol_events
        let _ = interceptor.process(b"\x1b[6 q\x1b[?25l");
        let _ = rx.try_iter().count();
        let snap1 = interceptor.snapshot_full_protocol_events();
        assert!(
            snap1.iter().any(|e| matches!(e, TermEvent::CursorShapeChanged(CursorShape::Bar))),
            "snapshot must include CursorShapeChanged(Bar): {:?}",
            snap1
        );
        assert!(
            snap1.iter().any(|e| matches!(e, TermEvent::CursorVisibilityChanged(false))),
            "snapshot must include CursorVisibilityChanged(false): {:?}",
            snap1
        );

        // 3. OSC 22 updates tracked cursor_shape
        let _ = interceptor.process(b"\x1b]22;underline\x07");
        let _ = rx.try_iter().count();
        let snap2 = interceptor.snapshot_full_protocol_events();
        assert!(
            snap2.iter().any(|e| matches!(e, TermEvent::CursorShapeChanged(CursorShape::Underline))),
            "snapshot must reflect OSC 22 Underline: {:?}",
            snap2
        );

        // 4. RIS (\x1bc) resets cursor_shape to Default and cursor_visible to true
        let _ = interceptor.process(b"\x1bc");
        let ris_events: Vec<_> = rx.try_iter().collect();
        assert!(
            ris_events.iter().any(|e| matches!(e, TermEvent::CursorShapeChanged(CursorShape::Default))),
            "RIS must emit CursorShapeChanged(Default): {:?}",
            ris_events
        );
        assert!(
            ris_events.iter().any(|e| matches!(e, TermEvent::CursorVisibilityChanged(true))),
            "RIS must emit CursorVisibilityChanged(true): {:?}",
            ris_events
        );
        let snap3 = interceptor.snapshot_full_protocol_events();
        assert!(snap3.iter().any(|e| matches!(e, TermEvent::CursorShapeChanged(CursorShape::Default))));
        assert!(snap3.iter().any(|e| matches!(e, TermEvent::CursorVisibilityChanged(true))));

        // 5. DECSTR (\x1b[!p) also resets non-default cursor_shape
        let _ = interceptor.process(b"\x1b[5 q");
        let _ = rx.try_iter().count();
        let _ = interceptor.process(b"\x1b[!p");
        let decstr_events: Vec<_> = rx.try_iter().collect();
        assert!(
            decstr_events.iter().any(|e| matches!(e, TermEvent::CursorShapeChanged(CursorShape::Default))),
            "DECSTR must emit CursorShapeChanged(Default): {:?}",
            decstr_events
        );
    }

    #[test]
    fn test_v0158_find_csi_3j_leading_zeros() {
        assert_eq!(find_csi_3j(b"abc\x1b[3Jdef"), Some((3, 7)));
        assert_eq!(find_csi_3j(b"abc\x1b[03Jdef"), Some((3, 8)));
        assert_eq!(find_csi_3j(b"abc\x1b[0003Jdef"), Some((3, 10)));
        assert_eq!(find_csi_3j(b"\x1b[2J\x1b[03J"), Some((4, 9)));
        assert_eq!(find_csi_3j(b"\x1b[13J\x1b[30J\x1b[3;2J"), None);
        // UTF-8 bytes containing 0x9b followed by "3J" must not false-match
        assert_eq!(find_csi_3j(b"\xe2\x80\x9b3J"), None);
    }

    #[test]
    fn test_v0162_stale_kitty_chunks_evicted_after_ttl() {
        let (mut interceptor, _rx) = make_interceptor_with_sender();
        // Send an incomplete m=1 Kitty graphics chunk (id=77)
        let _ = interceptor.process(b"\x1b_Ga=t,i=77,f=24,s=1,v=1,m=1;AAAA\x1b\\");
        assert!(interceptor.kitty_image_chunks.contains_key(&(77, 0)));
        // Backdate its timestamp past 30s TTL
        interceptor.kitty_image_chunk_times.insert(
            (77, 0),
            std::time::Instant::now() - std::time::Duration::from_secs(31),
        );
        // Any subsequent m=1 chunk triggers TTL eviction of stale id=77
        let _ = interceptor.process(b"\x1b_Ga=t,i=78,f=24,s=1,v=1,m=1;BBBB\x1b\\");
        assert!(!interceptor.kitty_image_chunks.contains_key(&(77, 0)));
        assert!(!interceptor.kitty_image_meta.contains_key(&(77, 0)));
        assert!(interceptor.kitty_image_chunks.contains_key(&(78, 0)));
    }

    #[test]
    fn test_kitty_virtual_placeholder_chunked_flag_on_final_chunk() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        // Chunk 1 omits U=1/c/r; final chunk (m=0) supplies U=1,c=16,r=8.
        let _ = interceptor.process(b"\x1b_Ga=T,f=100,i=42,m=1;YWJj\x1b\\");
        assert!(interceptor.screen_marks.is_empty());
        let _ = interceptor.process(b"\x1b_Gm=0,U=1,c=16,r=8;ZGVm\x1b\\");
        assert!(
            interceptor
                .screen_marks
                .iter()
                .all(|(_, m)| !matches!(m, ScreenMark::ImagePlaced)),
            "U=1 virtual placement must not emit ScreenMark::ImagePlaced: {:?}",
            interceptor.screen_marks
        );
        let mut got = None;
        while let Ok(ev) = rx.try_recv() {
            if let TermEvent::KittyImage(img) = ev {
                got = Some(img);
            }
        }
        let img = got.expect("Expected KittyImage event");
        assert!(img.placeholder, "placeholder flag from final chunk must be preserved");
        assert_eq!(img.display_cells(), (16, 8));
        assert_eq!(img.action, KittyImageAction::TransmitAndDisplay);
        assert_eq!(img.image_id, Some(42));
        assert_eq!(img.data, b"abcdef");
    }

    #[test]
    fn test_kitty_virtual_placeholder_examples() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        // 1. Direct a=T with U=1, c=16, r=8, f=100, q=2
        let _ = interceptor.process(b"\x1b_Ga=T,U=1,f=100,i=7,c=16,r=8,q=2;YWJj\x1b\\");
        // 2. Separate a=t then a=p with U=1 and placement id p=1
        let _ = interceptor.process(b"\x1b_Ga=t,f=24,s=1,v=1,i=8,q=2;AAAA\x1b\\");
        let _ = interceptor.process(b"\x1b_Ga=p,U=1,i=8,p=1,c=10,r=5,q=2\x1b\\");
        // 3. Direct a=T with U=1, f=32 (RGBA)
        let _ = interceptor.process(b"\x1b_Ga=T,U=1,f=32,s=1,v=1,i=9,c=2,r=2,q=2;AAAAAA==\x1b\\");
        // 4. Animation transmit / control / compose parsing
        let _ = interceptor.process(b"\x1b_Ga=f,i=7,r=2,z=100,f=24,s=1,v=1;AAAA\x1b\\");
        let _ = interceptor.process(b"\x1b_Ga=a,i=7,s=3,v=0,c=2\x1b\\");
        let _ = interceptor.process(b"\x1b_Ga=c,i=7,r=2,c=1,w=1,h=1,X=0,Y=0,x=0,y=0,C=1\x1b\\");
        assert!(
            interceptor
                .screen_marks
                .iter()
                .all(|(_, m)| !matches!(m, ScreenMark::ImagePlaced)),
            "virtual/transmit/animation actions must not place inline overlays"
        );
        let mut events = Vec::new();
        while let Ok(TermEvent::KittyImage(img)) = rx.try_recv() {
            events.push(img);
        }
        assert_eq!(events.len(), 7);
        assert!(events[0].placeholder);
        assert_eq!(events[0].display_cells(), (16, 8));
        assert_eq!(events[1].action, KittyImageAction::Transmit);
        assert!(events[2].placeholder);
        assert_eq!(events[2].action, KittyImageAction::Display);
        assert_eq!(events[2].placement_id, Some(1));
        assert_eq!(events[2].display_cells(), (10, 5));
        assert!(events[3].placeholder);
        assert_eq!(events[3].format, KittyImageFormat::Rgba);
        assert_eq!(events[4].action, KittyImageAction::TransmitAnimation);
        assert_eq!(events[4].frame_number, Some(2));
        assert_eq!(events[4].frame_gap, Some(100));
        assert_eq!(events[5].action, KittyImageAction::AnimationControl);
        assert_eq!(events[5].anim_state, Some(3));
        assert_eq!(events[5].dst_frame, Some(2));
        assert_eq!(events[6].action, KittyImageAction::Compose);
        assert_eq!(events[6].compose_mode, Some(1));
    }

    #[test]
    fn test_sixel_upstream_examples() {
        // Raster attributes + color registers + repeat count + CR ($) + LF (-)
        let cases = [
            // 100x12 red box with VT340 raster attributes
            b"\x1bP0;1;0q\"1;1;100;12#1;2;100;0;0!100~-!100~\x1b\\".as_slice(),
            // Multi-color overprint using $ (CR) and - (LF)
            b"\x1bPq\"1;1;4;6#1;2;100;0;0#2;2;0;100;0#1~~$#2??~~\x1b\\".as_slice(),
            // Opaque background mode (P2=0)
            b"\x1bP0;0;0q#0;2;10;20;30#1;2;100;50;0#1????~~~~\x1b\\".as_slice(),
        ];
        for seq in cases {
            let (mut interceptor, rx) = make_interceptor_with_sender();
            let out = interceptor.process(seq);
            assert!(out.is_empty(), "Sixel sequence should be consumed");
            let mut got = None;
            while let Ok(ev) = rx.try_recv() {
                if let TermEvent::SixelImage(img) = ev {
                    got = Some(img);
                }
            }
            let img = got.expect("Expected SixelImage event");
            assert!(img.width > 0 && img.height > 0);
            assert!(img.data.len() >= (img.width * img.height * 4) as usize);
        }
    }

    #[test]
    fn test_extended_protocols_upstream_examples() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        // OSC 99 Kitty notification (title + body chunks with urgency=2)
        let _ = interceptor.process(b"\x1b]99;i=n1:p=title:d=0:u=2;Build Done\x1b\\");
        let _ = interceptor.process(b"\x1b]99;i=n1:p=body:d=1;All checks green\x1b\\");
        // OSC 21 Kitty color set
        let _ = interceptor.process(b"\x1b]21;foreground=#ffffff;background=#000000;cursor=#ff0000\x1b\\");
        // Kitty keyboard protocol push/set/query/pop
        let _ = interceptor.process(b"\x1b[>31u\x1b[=1;1u\x1b[?u\x1b[<1u");
        // OSC 133 shell integration sequence
        let _ = interceptor.process(b"\x1b]133;A\x07\x1b]133;B\x07\x1b]133;C\x07\x1b]133;D;0\x07");
        // OSC 8 hyperlink with id param
        let _ = interceptor.process(b"\x1b]8;id=doc1;https://sw.kovidgoyal.net/kitty/\x1b\\");

        let mut has_notif = false;
        let mut has_kbd_query = false;
        let mut has_osc133_done = false;
        let has_osc8 = interceptor.screen_marks.iter().any(|(_, m)| {
            matches!(
                m,
                ScreenMark::HyperlinkStart(link)
                    if link.uri == "https://sw.kovidgoyal.net/kitty/"
                        && link.id.as_deref() == Some("doc1")
            )
        });
        let mut color_count = 0usize;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                TermEvent::Notification(n)
                    if n.title.as_deref() == Some("Build Done")
                        && n.body == "All checks green"
                        && n.urgency == NotificationUrgency::Critical =>
                {
                    has_notif = true;
                }
                TermEvent::ColorChanged { .. } => color_count += 1,
                TermEvent::KittyKeyboardQuery(_) => has_kbd_query = true,
                TermEvent::ShellIntegration(ShellIntegrationMark::CommandFinished { exit_code: Some(0) }) => {
                    has_osc133_done = true;
                }
                _ => {}
            }
        }
        assert!(has_notif, "Expected OSC 99 chunked notification");
        assert!(color_count >= 3, "Expected OSC 21 foreground/background/cursor changes, got {color_count}");
        assert!(has_kbd_query, "Expected Kitty keyboard query");
        assert!(has_osc133_done, "Expected OSC 133;D;0");
        assert!(has_osc8, "Expected OSC 8 hyperlink");
    }

    #[test]
    fn test_kitty_virtual_placeholder_three_chunk_intermediate_meta() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        // 3-chunk transfer: chunk 1 starts transmit, chunk 2 (m=1) supplies U=1,c=16,r=8,p=3, chunk 3 (m=0) finishes.
        let _ = interceptor.process(b"\x1b_Ga=T,f=100,i=55,m=1;YWJj\x1b\\");
        let _ = interceptor.process(b"\x1b_Gm=1,U=1,c=16,r=8,p=3;ZGVm\x1b\\");
        let _ = interceptor.process(b"\x1b_Gm=0;Z2hp\x1b\\");
        assert!(
            interceptor
                .screen_marks
                .iter()
                .all(|(_, m)| !matches!(m, ScreenMark::ImagePlaced)),
            "3-chunk U=1 virtual placement must not emit ScreenMark::ImagePlaced: {:?}",
            interceptor.screen_marks
        );
        let mut got = None;
        while let Ok(ev) = rx.try_recv() {
            if let TermEvent::KittyImage(img) = ev {
                got = Some(img);
            }
        }
        let img = got.expect("Expected KittyImage event");
        assert!(img.placeholder, "U=1 from intermediate chunk must be preserved");
        assert_eq!(img.display_cells(), (16, 8));
        assert_eq!(img.placement_id, Some(3));
        assert_eq!(img.data, b"abcdefghi");
    }

    #[test]
    fn test_kitty_graphics_upstream_matrix() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        // 1. Direct query (a=q) emits OK reply when q=0, suppressed when q=1
        let _ = interceptor.process(b"\x1b_Ga=q,i=10,f=24,s=1,v=1;AAAA\x1b\\");
        let _ = interceptor.process(b"\x1b_Ga=q,i=11,f=24,s=1,v=1,q=1;AAAA\x1b\\");
        // 2. Invalid base64: q=0 emits EINVAL, q=2 suppresses
        let _ = interceptor.process(b"\x1b_Ga=t,i=12,f=24,s=1,v=1;!!!\x1b\\");
        let _ = interceptor.process(b"\x1b_Ga=t,i=13,f=24,s=1,v=1,q=2;!!!\x1b\\");
        // 3. Numbered upload (I=99) and delete by number (d=n / d=N)
        let _ = interceptor.process(b"\x1b_Ga=t,I=99,f=24,s=1,v=1,q=2;AAAA\x1b\\");
        let _ = interceptor.process(b"\x1b_Ga=d,d=n,I=99,q=2\x1b\\");
        let _ = interceptor.process(b"\x1b_Ga=d,d=N,I=99,q=2\x1b\\");
        // 4. Zlib compressed virtual placement (o=z, U=1)
        let _ = interceptor.process(b"\x1b_Ga=T,U=1,f=100,o=z,i=14,c=4,r=2,q=2;eJxLSgIA\x1b\\");

        let mut replies = Vec::new();
        let mut saw_zlib_virtual = false;
        let mut numbered_deletes = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            match ev {
                TermEvent::TerminalReply(r) => replies.push(r),
                TermEvent::KittyImage(img)
                    if img.image_id == Some(14)
                        && img.placeholder
                        && img.compression == KittyCompression::Zlib =>
                {
                    saw_zlib_virtual = true;
                }
                TermEvent::KittyImage(img) if img.action == KittyImageAction::Delete => {
                    numbered_deletes.push((img.image_id.unwrap_or(0), img.free_data));
                }
                _ => {}
            }
        }
        assert!(replies.iter().any(|r| r.contains("i=10") && r.contains("OK")), "replies: {replies:?}");
        assert!(!replies.iter().any(|r| r.contains("i=11")), "q=1 must suppress OK: {replies:?}");
        assert!(replies.iter().any(|r| r.contains("i=12") && r.contains("EINVAL")), "replies: {replies:?}");
        assert!(!replies.iter().any(|r| r.contains("i=13")), "q=2 must suppress error: {replies:?}");
        assert!(saw_zlib_virtual, "Expected zlib-compressed U=1 Kitty image");
        assert_eq!(numbered_deletes.len(), 2, "Expected d=n and d=N delete events: {numbered_deletes:?}");
        assert!(!numbered_deletes[0].1, "d=n must keep image data (free_data=false)");
        assert!(numbered_deletes[1].1, "d=N must free image data (free_data=true)");
    }

    #[test]
    fn test_sixel_upstream_matrix() {
        let cases = [
            // HLS color register (#1;1;H;L;S) + RGB register (#2;2;R;G;B)
            b"\x1bP0;1;0q\"1;1;8;6#1;1;0;50;100#1!4~#2;2;0;100;0#2!4~\x1b\\".as_slice(),
            // Color register overwrite across bands
            b"\x1bPq\"1;1;6;12#1;2;100;0;0#1!6~-#1;2;0;0;100#1!6~\x1b\\".as_slice(),
            // Zero/omitted raster attributes and !0 repeat
            b"\x1bPq\"1;1;0;0#1;2;50;50;100!0~#1~~~~\x1b\\".as_slice(),
        ];
        for seq in cases {
            let (mut interceptor, rx) = make_interceptor_with_sender();
            let out = interceptor.process(seq);
            assert!(out.is_empty(), "Sixel sequence should be consumed");
            let mut got = None;
            while let Ok(ev) = rx.try_recv() {
                if let TermEvent::SixelImage(img) = ev {
                    got = Some(img);
                }
            }
            let img = got.expect("Expected SixelImage event");
            assert!(img.width > 0 && img.height > 0);
            assert!(img.data.len() >= (img.width * img.height * 4) as usize);
        }

        // CAN abort must not panic or emit a truncated SixelImage
        let (mut interceptor, rx) = make_interceptor_with_sender();
        let _ = interceptor.process(b"\x1bPq#1;2;100;0;0!10~\x18after");
        let mut saw_sixel = false;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, TermEvent::SixelImage(_)) {
                saw_sixel = true;
            }
        }
        assert!(!saw_sixel, "Aborted Sixel DCS must not emit SixelImage");
    }

    #[test]
    fn test_kitty_keyboard_protocol_upstream_matrix() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        // Set=1, OR=2 -> 3, Clear=3 -> 0, Query, Pop underflow safety
        let _ = interceptor.process(b"\x1b[=1;1u\x1b[=2;2u\x1b[?u\x1b[=3;3u\x1b[?u\x1b[<99u\x1b[?u");
        let mut flags = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let TermEvent::KittyKeyboardQuery(f) = ev {
                flags.push(f);
            }
        }
        assert_eq!(flags, vec![3, 0, 0]);
    }

    #[test]
    fn test_osc_extended_upstream_matrix() {
        let (mut interceptor, rx) = make_interceptor_with_sender();
        // OSC 99 base64 encoded title & body (e=1)
        let _ = interceptor.process(b"\x1b]99;i=b1:p=title:e=1:d=0:u=1;VGl0bGU=\x1b\\");
        let _ = interceptor.process(b"\x1b]99;i=b1:p=body:e=1:d=1;Qm9keQ==\x1b\\");
        // OSC 52 set / query / clear across c, p, cp
        let _ = interceptor.process(b"\x1b]52;c;aGVsbG8=\x07\x1b]52;p;?\x07\x1b]52;cp;\x07");
        // OSC 133 A/B/C/D;127 with aid/k
        let _ = interceptor.process(b"\x1b]133;A;aid=42;k=i\x07\x1b]133;B\x07\x1b]133;C\x07\x1b]133;D;127\x07");
        // OSC 21 query & X11 color name
        let _ = interceptor.process(b"\x1b]21;foreground=?;background=dodgerblue\x1b\\");
        // OSC 1337 iTerm2 image + badge + user var + attention
        let _ = interceptor.process(b"\x1b]1337;SetBadgeFormat=SGVsbG8=\x07");
        let _ = interceptor.process(b"\x1b]1337;SetUserVar=foo=YmFy\x07");
        let _ = interceptor.process(b"\x1b]1337;RequestAttention=yes\x07");
        // DEC private modes: 2026 sync, 2004 paste, 1004 focus, 2031 theme, 996 n query
        let _ = interceptor.process(b"\x1b[?2026h\x1b[?2026l\x1b[?2004h\x1b[?1004h\x1b[?2031h\x1b[?996n");

        let mut has_b64_notif = false;
        let mut has_clip_set = false;
        let mut has_clip_query = false;
        let mut has_osc133_127 = false;
        let mut has_color_change = false;
        let mut has_kitty_color_query = false;
        let mut has_badge = false;
        let mut has_user_var = false;
        let mut has_attention = false;
        let mut has_bracketed_paste = false;
        let mut has_focus_events = false;
        let mut has_theme_query = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                TermEvent::Notification(n)
                    if n.title.as_deref() == Some("Title") && n.body == "Body" =>
                {
                    has_b64_notif = true;
                }
                TermEvent::ClipboardSet { .. } => has_clip_set = true,
                TermEvent::ClipboardQuery { .. } => has_clip_query = true,
                TermEvent::ShellIntegration(ShellIntegrationMark::CommandFinished { exit_code: Some(127) }) => {
                    has_osc133_127 = true;
                }
                TermEvent::ColorChanged { .. } => has_color_change = true,
                TermEvent::KittyColorQuery(items) if items.iter().any(|(k, _)| k == "foreground=") => {
                    has_kitty_color_query = true;
                }
                TermEvent::BadgeChanged(b) if b == "Hello" => has_badge = true,
                TermEvent::UserVarChanged { name, value } if name == "foo" && value == "bar" => {
                    has_user_var = true;
                }
                TermEvent::AttentionRequest(true) => has_attention = true,
                TermEvent::BracketedPasteChanged(true) => has_bracketed_paste = true,
                TermEvent::FocusEventsChanged(true) => has_focus_events = true,
                TermEvent::ColorSchemeQuery => has_theme_query = true,
                _ => {}
            }
        }
        assert!(has_b64_notif, "Expected OSC 99 base64 notification");
        assert!(has_clip_set, "Expected OSC 52 ClipboardSet");
        assert!(has_clip_query, "Expected OSC 52 ClipboardQuery");
        assert!(has_osc133_127, "Expected OSC 133;D;127");
        assert!(has_color_change, "Expected OSC 21 ColorChanged");
        assert!(has_kitty_color_query, "Expected OSC 21 KittyColorQuery");
        assert!(has_badge, "Expected OSC 1337 BadgeChanged");
        assert!(has_user_var, "Expected OSC 1337 UserVarChanged");
        assert!(has_attention, "Expected OSC 1337 AttentionRequest");
        assert!(has_bracketed_paste, "Expected CSI ?2004h BracketedPasteChanged");
        assert!(has_focus_events, "Expected CSI ?1004h FocusEventsChanged");
        assert!(has_theme_query, "Expected CSI ?996n ColorSchemeQuery");
    }
}
