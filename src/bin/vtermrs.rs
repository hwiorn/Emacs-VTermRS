//! vtermrs: tmux-like terminal session manager
//!
//! Usage:
//!   vtermrs              # Create new session and attach interactively
//!   vtermrs -d           # Start server in daemon mode
//!   vtermrs ls           # List all sessions
//!   vtermrs a [session]  # Attach to session (or most recent)
//!   vtermrs attach [session]
//!   vtermrs kill <session>
//!   vtermrs new          # Create new session and attach

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use crossbeam_channel::{bounded, Sender};
use portable_pty::{CommandBuilder, PtySize};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::net::{UnixListener as IpcListener, UnixStream as IpcStream};
#[cfg(windows)]
use std::net::{TcpListener as IpcListener, TcpStream as IpcStream};

#[cfg(unix)]
type PtyReaderHandle = std::fs::File;
#[cfg(windows)]
type PtyReaderHandle = Box<dyn Read + Send>;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use emacs_vtermrs::backend::{Cell, CellAttrs, Color, VtBackend};
use emacs_vtermrs::client_writer::ClientWriter;
use emacs_vtermrs::event::TermEvent;
use emacs_vtermrs::frame_protocol::{
    BinaryCell, BinaryColor, BinaryFrameData, BinaryRowData, BinaryTermEvent,
};
use emacs_vtermrs::osc_interceptor::{color_scheme_report, is_dark_background, OscInterceptor};
use emacs_vtermrs::event::{ImagePlace, ImageUpdate};
use emacs_vtermrs::scrollback::{wrapped_end, RingScrollback, ScrollbackLine};
use emacs_vtermrs::tracker::{Feeder, Tracker};

#[cfg(feature = "backend-alacritty")]
use emacs_vtermrs::backend::alacritty::AlacrittyBackend;
#[cfg(feature = "backend-ghostty")]
use emacs_vtermrs::backend::ghostty::GhosttyBackend;
#[cfg(feature = "backend-libvtermrs")]
use emacs_vtermrs::backend::libvtermrs::LibvtermrsBackend;
#[cfg(feature = "backend-wezterm")]
use emacs_vtermrs::backend::wezterm::WeztermBackend;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum BackendType {
    #[cfg(feature = "backend-wezterm")]
    Wezterm,
    #[cfg(feature = "backend-libvtermrs")]
    Libvtermrs,
    #[cfg(feature = "backend-ghostty")]
    Ghostty,
    #[cfg(feature = "backend-alacritty")]
    Alacritty,
}

impl BackendType {
    #[cfg(windows)]
    fn as_cli_name(self) -> &'static str {
        match self {
            #[cfg(feature = "backend-wezterm")]
            BackendType::Wezterm => "wezterm",
            #[cfg(feature = "backend-libvtermrs")]
            BackendType::Libvtermrs => "libvtermrs",
            #[cfg(feature = "backend-ghostty")]
            BackendType::Ghostty => "ghostty",
            #[cfg(feature = "backend-alacritty")]
            BackendType::Alacritty => "alacritty",
        }
    }
}

impl Default for BackendType {
    fn default() -> Self {
        #[cfg(feature = "backend-wezterm")]
        return BackendType::Wezterm;
        #[cfg(all(feature = "backend-libvtermrs", not(feature = "backend-wezterm")))]
        return BackendType::Libvtermrs;
        #[cfg(all(
            feature = "backend-ghostty",
            not(feature = "backend-wezterm"),
            not(feature = "backend-libvtermrs")
        ))]
        return BackendType::Ghostty;
        #[cfg(all(
            feature = "backend-alacritty",
            not(feature = "backend-wezterm"),
            not(feature = "backend-libvtermrs"),
            not(feature = "backend-ghostty")
        ))]
        return BackendType::Alacritty;
    }
}

/// The name of TARGET for clients if it colors the whole screen. Frames carry the
/// palette in their cells.
fn screen_color_name(target: &emacs_vtermrs::osc_interceptor::ColorTarget) -> Option<&'static str> {
    use emacs_vtermrs::osc_interceptor::ColorTarget;
    match target {
        ColorTarget::Foreground => Some("foreground"),
        ColorTarget::Background => Some("background"),
        ColorTarget::Cursor => Some("cursor"),
        _ => None,
    }
}

/// Keep the image data that waits for a client small enough for one message, by
/// giving up the oldest.
fn limit_pending_images(pending: &mut [TermEvent]) {
    const MAX_WAITING_BYTES: usize = 20 * 1024 * 1024;
    let mut bytes = 0;
    for event in pending.iter_mut().rev() {
        if let TermEvent::ImageUpdate(update) = event {
            bytes += update.payload_bytes();
            if bytes > MAX_WAITING_BYTES {
                bytes -= update.payload_bytes();
                update.reject("too much image data at once");
            }
        }
    }
}

const SERVER_HISTORY_LIMIT: usize = 10_000;

fn create_backend(
    backend_type: BackendType,
    rows: u16,
    cols: u16,
    event_sender: Option<emacs_vtermrs::event::EventSender>,
) -> Result<Box<dyn VtBackend + Send>> {
    match backend_type {
        #[cfg(feature = "backend-wezterm")]
        BackendType::Wezterm => {
            let mut b = WeztermBackend::new(rows, cols)?;
            if let Some(tx) = event_sender {
                b.set_event_sender(tx);
            }
            b.set_max_scrollback(SERVER_HISTORY_LIMIT);
            Ok(Box::new(b))
        }
        #[cfg(feature = "backend-libvtermrs")]
        BackendType::Libvtermrs => {
            let mut b = LibvtermrsBackend::new(rows, cols)?;
            if let Some(tx) = event_sender {
                b.set_event_sender(tx);
            }
            b.set_max_scrollback(SERVER_HISTORY_LIMIT);
            Ok(Box::new(b))
        }
        #[cfg(feature = "backend-ghostty")]
        BackendType::Ghostty => {
            let mut b = GhosttyBackend::new(rows, cols)?;
            if let Some(tx) = event_sender {
                b.set_event_sender(tx);
            }
            b.set_max_scrollback(SERVER_HISTORY_LIMIT);
            Ok(Box::new(b))
        }
        #[cfg(feature = "backend-alacritty")]
        BackendType::Alacritty => {
            let mut b = AlacrittyBackend::new(rows, cols)?;
            if let Some(tx) = event_sender {
                b.set_event_sender(tx);
            }
            b.set_max_scrollback(SERVER_HISTORY_LIMIT);
            Ok(Box::new(b))
        }
    }
}

#[derive(Parser)]
#[command(name = "vtermrs")]
#[command(about = "tmux-like terminal session manager for Emacs vtermrs")]
#[command(version)]
struct Cli {
    /// Run server in daemon mode (background)
    #[arg(short = 'd', long = "daemon")]
    daemon: bool,

    /// VT backend to use
    #[arg(short = 'b', long = "backend", value_enum, default_value_t = BackendType::default())]
    backend: BackendType,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// List all sessions
    #[command(visible_alias = "ls")]
    List,

    /// Attach to an existing session
    #[command(visible_alias = "a")]
    Attach {
        /// Session ID or name to attach (defaults to most recent)
        session: Option<String>,

        /// Force attach even if session has other clients
        #[arg(short, long)]
        force: bool,
    },

    /// Create a new session
    New {
        /// Session name (defaults to numeric ID)
        #[arg(short, long)]
        name: Option<String>,

        /// Shell to use (defaults to $SHELL or /bin/sh)
        #[arg(short, long)]
        shell: Option<String>,

        /// Working directory
        #[arg(short = 'c', long)]
        cwd: Option<String>,

        /// Don't attach after creating
        #[arg(short = 'd', long)]
        detached: bool,
    },

    /// Kill a session
    Kill {
        /// Session ID or name to kill
        session: String,
    },

    /// Start server (foreground)
    Server,
}

/// Open the terminal TTY without making it that of the server.
#[cfg(unix)]
fn open_terminal(tty: &std::path::Path) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(tty)
        .with_context(|| format!("Failed to open {}", tty.display()))
}

/// Start the shell of an interactive session on the terminal PAIR.
fn spawn_shell(
    pair: &portable_pty::PtyPair,
    cmd: CommandBuilder,
) -> Result<Box<dyn portable_pty::Child + Send + Sync>> {
    #[cfg(unix)]
    let tty = pair
        .master
        .tty_name()
        .context("The terminal has no name")
        .and_then(|tty| open_terminal(&tty));
    let child = pair.slave.spawn_command(cmd).context("Failed to spawn shell")?;
    #[cfg(unix)]
    match (tty, child.process_id()) {
        (Ok(tty), Some(pid)) => hold_terminal(tty, pid),
        (Err(e), _) => eprintln!("[vtermrs] The last output of a shell may be lost: {e:#}"),
        (Ok(_), None) => {}
    }
    Ok(child)
}

/// Start PROGRAM with ARGS on the terminal TTY in the directory CWD. The library
/// would take the home directory for one that is gone, where a command can do harm.
#[cfg(unix)]
fn spawn_in_directory(
    tty: &std::path::Path,
    cwd: &str,
    program: &str,
    args: &[String],
    variables: &[(String, String)],
) -> Result<std::process::Child> {
    use std::os::unix::process::CommandExt;
    let cwd = std::path::absolute(cwd).with_context(|| format!("Bad directory {cwd}"))?;
    // Emacs sends a slash at the end, which PWD has only for the root.
    let cwd: PathBuf = cwd.components().collect();
    let tty = open_terminal(tty)?;
    let mut command = std::process::Command::new(program);
    command
        .args(args)
        .current_dir(&cwd)
        .envs(variables.iter().map(|(name, value)| (name, value)))
        // Those of the client are about its own directory.
        .env("PWD", &cwd)
        .env_remove("OLDPWD")
        .stdin(tty.try_clone()?)
        .stdout(tty.try_clone()?)
        .stderr(tty.try_clone()?);
    // SAFETY: only reads a limit.
    let max_files = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) }.clamp(3, 4096) as libc::c_int;
    // SAFETY: only calls that are allowed between fork and exec.
    unsafe {
        command.pre_exec(move || {
            for signal in [
                libc::SIGCHLD,
                libc::SIGHUP,
                libc::SIGINT,
                libc::SIGQUIT,
                libc::SIGTERM,
                libc::SIGALRM,
            ] {
                libc::signal(signal, libc::SIG_DFL);
            }
            let mut no_signals: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut no_signals);
            libc::sigprocmask(libc::SIG_SETMASK, &no_signals, std::ptr::null_mut());
            if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            // Files of other sessions, should one lack the flag.
            for fd in 3..max_files {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
    let child = command
        .spawn()
        .with_context(|| format!("Failed to run {program} in {}", cwd.display()))?;
    hold_terminal(tty, child.id());
    Ok(child)
}

/// Keep the terminal TTY open until the child PID has ended. When the server closes
/// it and starts to read just as a quick command ends, macOS drops the output.
#[cfg(unix)]
fn hold_terminal(tty: std::fs::File, pid: libc::id_t) {
    let hold = move || {
        // SAFETY: a zeroed siginfo_t is valid, and waitid only fills it in.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // Leaves the child to be waited for; other errors mean that this was done.
        while unsafe {
            libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT)
        } == -1
            && std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted
        {}
        drop(tty);
    };
    if let Err(e) = thread::Builder::new().name("vtermrs-hold-tty".to_string()).spawn(hold) {
        eprintln!("[vtermrs] The output of a command may be lost: {e}");
    }
}

/// What happens to an interactive session once its shell has exited.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum ExitPolicy {
    /// Remove it as soon as no client is attached.
    #[default]
    Destroy,
    /// Keep its last screen available for `review_secs`.
    Review,
    /// Keep it until a client that saw the exit has left.
    UntilDetach,
}

const DEFAULT_REVIEW_SECS: u32 = 30;

/// The backend that a client asks for, or None if this server lacks it. Clients
/// cannot know what a server, maybe on another host, was built with.
fn known_backend<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<BackendType>, D::Error> {
    let name = Option::<String>::deserialize(deserializer)?;
    Ok(name.and_then(|name| BackendType::from_str(&name, true).ok()))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
enum ClientMessage {
    Create {
        #[serde(default)]
        name: Option<String>,
        shell: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        cwd: String,
        #[serde(default)]
        env: HashMap<String, String>,
        rows: u16,
        cols: u16,
        #[serde(default, deserialize_with = "known_backend")]
        backend: Option<BackendType>,
        #[serde(default)]
        command: Option<String>,
        #[serde(default)]
        log_file: Option<String>,
        #[serde(default)]
        fg_color: Option<[u8; 3]>,
        #[serde(default)]
        bg_color: Option<[u8; 3]>,
        #[serde(default)]
        cursor_color: Option<[u8; 3]>,
        /// The first 16 colors.
        #[serde(default)]
        ansi_colors: Option<Vec<[u8; 3]>>,
        #[serde(default)]
        selection_bg_color: Option<[u8; 3]>,
        #[serde(default)]
        selection_fg_color: Option<[u8; 3]>,
        #[serde(default)]
        on_exit: ExitPolicy,
        #[serde(default)]
        review_secs: Option<u32>,
    },
    GetLog {
        session_id: String,
        #[serde(default)]
        max_bytes: Option<usize>,
    },
    Attach {
        session_id: String,
        #[serde(default)]
        force: bool,
        #[serde(default)]
        raw: bool,
        #[serde(default)]
        fg_color: Option<[u8; 3]>,
        #[serde(default)]
        bg_color: Option<[u8; 3]>,
        #[serde(default)]
        cursor_color: Option<[u8; 3]>,
        /// The first 16 colors.
        #[serde(default)]
        ansi_colors: Option<Vec<[u8; 3]>>,
        #[serde(default)]
        selection_bg_color: Option<[u8; 3]>,
        #[serde(default)]
        selection_fg_color: Option<[u8; 3]>,
    },
    AttachBinary {
        session_id: String,
        #[serde(default)]
        force: bool,
        #[serde(default)]
        fg_color: Option<[u8; 3]>,
        #[serde(default)]
        bg_color: Option<[u8; 3]>,
        #[serde(default)]
        cursor_color: Option<[u8; 3]>,
        /// The first 16 colors.
        #[serde(default)]
        ansi_colors: Option<Vec<[u8; 3]>>,
        #[serde(default)]
        selection_bg_color: Option<[u8; 3]>,
        #[serde(default)]
        selection_fg_color: Option<[u8; 3]>,
    },
    Detach {
        session_id: String,
    },
    Input {
        session_id: String,
        data: Vec<u8>,
        #[serde(default)]
        seq: Option<u64>,
    },
    Resize {
        session_id: String,
        rows: u16,
        cols: u16,
    },
    Resync {
        session_id: String,
        #[serde(default)]
        fg_color: Option<[u8; 3]>,
        #[serde(default)]
        bg_color: Option<[u8; 3]>,
        #[serde(default)]
        cursor_color: Option<[u8; 3]>,
        /// The first 16 colors.
        #[serde(default)]
        ansi_colors: Option<Vec<[u8; 3]>>,
        #[serde(default)]
        selection_bg_color: Option<[u8; 3]>,
        #[serde(default)]
        selection_fg_color: Option<[u8; 3]>,
    },
    ClearScrollback {
        session_id: String,
    },
    /// Ask for the lines of the scrollback from START up to END.
    GetHistory {
        session_id: String,
        epoch: u64,
        start: i64,
        end: i64,
    },
    List,
    Kill {
        session_id: String,
    },
    Ping,
}

/// Serializable cell attributes for Frame protocol
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
struct SerializableCellAttrs {
    #[serde(rename = "B", default, skip_serializing_if = "is_false")]
    bold: bool,
    #[serde(rename = "D", default, skip_serializing_if = "is_false")]
    dim: bool,
    #[serde(rename = "I", default, skip_serializing_if = "is_false")]
    italic: bool,
    #[serde(rename = "U", default, skip_serializing_if = "is_false")]
    underline: bool,
    #[serde(rename = "US", default, skip_serializing_if = "is_zero_u8")]
    underline_style: u8,
    #[serde(rename = "UC", default, skip_serializing_if = "Option::is_none")]
    underline_color: Option<SerializableColor>,
    #[serde(rename = "K", default, skip_serializing_if = "is_false")]
    blink: bool,
    #[serde(rename = "R", default, skip_serializing_if = "is_false")]
    reverse: bool,
    #[serde(rename = "S", default, skip_serializing_if = "is_false")]
    strikethrough: bool,
    #[serde(rename = "O", default, skip_serializing_if = "is_false")]
    overline: bool,
    #[serde(rename = "H", default, skip_serializing_if = "is_false")]
    hidden: bool,
}

/// The exit code of a process as shells give it: 128 + N if signal N ended it.
/// `portable_pty` only keeps the name of the signal, and 1 as the code.
fn exit_code_of(status: &portable_pty::ExitStatus) -> i32 {
    #[cfg(unix)]
    if let Some(name) = status.signal() {
        let signal = (1..32).find(|&n| {
            // SAFETY: the name is only read here, before the next call can replace it.
            let text = unsafe { libc::strsignal(n) };
            !text.is_null()
                && unsafe { std::ffi::CStr::from_ptr(text) }.to_string_lossy() == name
        });
        if let Some(n) = signal {
            return 128 + n;
        }
    }
    status.exit_code() as i32
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

impl From<CellAttrs> for SerializableCellAttrs {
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
            overline: attrs.contains(CellAttrs::OVERLINE),
            hidden: attrs.contains(CellAttrs::CONCEAL),
        }
    }
}

/// Serializable color for Frame protocol
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(tag = "t")]
enum SerializableColor {
    #[serde(rename = "D")]
    Default,
    #[serde(rename = "I")]
    Indexed {
        #[serde(rename = "i")]
        index: u8,
    },
    #[serde(rename = "R")]
    Rgb { r: u8, g: u8, b: u8 },
}

impl From<Color> for SerializableColor {
    fn from(color: Color) -> Self {
        match color {
            Color::Default => SerializableColor::Default,
            Color::Indexed(i) => SerializableColor::Indexed { index: i },
            Color::Rgb(r, g, b) => SerializableColor::Rgb { r, g, b },
        }
    }
}

/// Serializable cell for Frame protocol
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
struct SerializableCell {
    #[serde(rename = "c")]
    char: String, // Full NFC-normalized grapheme cluster (preserves combining marks)
    #[serde(rename = "f")]
    fg: SerializableColor,
    #[serde(rename = "b")]
    bg: SerializableColor,
    #[serde(rename = "a")]
    attrs: SerializableCellAttrs,
    #[serde(rename = "w")]
    width: u8,
}

impl From<Cell> for SerializableCell {
    fn from(cell: Cell) -> Self {
        use unicode_normalization::UnicodeNormalization;
        let text = if cell.char_count == 0 {
            " ".to_string()
        } else if cell.char_count == 1 {
            match cell.chars[0] {
                '\0' | '\n' | '\r' => " ".to_string(),
                ch => ch.to_string(),
            }
        } else {
            let count = (cell.char_count as usize).min(cell.chars.len());
            let s: String = cell.chars[..count]
                .iter()
                .copied()
                .filter(|&c| c != '\0' && c != '\n' && c != '\r')
                .nfc()
                .collect();
            if s.is_empty() { " ".to_string() } else { s }
        };
        let mut attrs: SerializableCellAttrs = cell.attrs.into();
        attrs.underline_style = emacs_vtermrs::frame_protocol::underline_style_to_u8(
            cell.underline_style,
            attrs.underline,
        );
        attrs.underline = attrs.underline || attrs.underline_style > 0;
        attrs.underline_color = cell.underline_color.map(Into::into);
        Self {
            char: text,
            fg: cell.fg.into(),
            bg: cell.bg.into(),
            attrs,
            width: cell.width,
        }
    }
}

fn hash_row(cells: &[SerializableCell]) -> u64 {
    use xxhash_rust::xxh3::xxh3_64;

    let mut buf = Vec::with_capacity(cells.len() * 16);
    for cell in cells {
        let bytes = cell.char.as_bytes();
        buf.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        buf.extend_from_slice(bytes);
        buf.push(cell.width);
        match &cell.fg {
            SerializableColor::Default => buf.push(0),
            SerializableColor::Indexed { index } => {
                buf.push(1);
                buf.push(*index);
            }
            SerializableColor::Rgb { r, g, b } => {
                buf.push(2);
                buf.extend_from_slice(&[*r, *g, *b]);
            }
        }
        match &cell.bg {
            SerializableColor::Default => buf.push(0),
            SerializableColor::Indexed { index } => {
                buf.push(1);
                buf.push(*index);
            }
            SerializableColor::Rgb { r, g, b } => {
                buf.push(2);
                buf.extend_from_slice(&[*r, *g, *b]);
            }
        }
        let attrs_byte = (cell.attrs.bold as u8)
            | ((cell.attrs.italic as u8) << 1)
            | ((cell.attrs.underline as u8) << 2)
            | ((cell.attrs.blink as u8) << 3)
            | ((cell.attrs.reverse as u8) << 4)
            | ((cell.attrs.strikethrough as u8) << 5)
            | ((cell.attrs.dim as u8) << 6)
            | ((cell.attrs.hidden as u8) << 7);
        buf.push(attrs_byte);
        buf.push(cell.attrs.overline as u8);
        buf.push(cell.attrs.underline_style);
        match &cell.attrs.underline_color {
            None => buf.push(0),
            Some(SerializableColor::Default) => buf.push(1),
            Some(SerializableColor::Indexed { index }) => {
                buf.push(2);
                buf.push(*index);
            }
            Some(SerializableColor::Rgb { r, g, b }) => {
                buf.push(3);
                buf.extend_from_slice(&[*r, *g, *b]);
            }
        }
    }
    // Emacs 27 to 29 cannot read integers above `i64::MAX`.
    xxh3_64(&buf) >> 1
}

fn hash_binary_row(cells: &[BinaryCell]) -> u64 {
    use xxhash_rust::xxh3::xxh3_64;

    let mut buf = Vec::with_capacity(cells.len() * 16);
    for cell in cells {
        buf.extend_from_slice(&cell.char_code.to_le_bytes());
        buf.push(cell.extra_chars.len().min(u8::MAX as usize) as u8);
        for cp in &cell.extra_chars {
            buf.extend_from_slice(&cp.to_le_bytes());
        }
        buf.push(cell.width);
        match &cell.fg {
            BinaryColor::Default => buf.push(0),
            BinaryColor::Indexed(i) => {
                buf.push(1);
                buf.push(*i);
            }
            BinaryColor::Rgb(r, g, b) => {
                buf.push(2);
                buf.extend_from_slice(&[*r, *g, *b]);
            }
        }
        match &cell.bg {
            BinaryColor::Default => buf.push(0),
            BinaryColor::Indexed(i) => {
                buf.push(1);
                buf.push(*i);
            }
            BinaryColor::Rgb(r, g, b) => {
                buf.push(2);
                buf.extend_from_slice(&[*r, *g, *b]);
            }
        }
        let attrs_byte = (cell.attrs.bold as u8)
            | ((cell.attrs.italic as u8) << 1)
            | ((cell.attrs.underline as u8) << 2)
            | ((cell.attrs.blink as u8) << 3)
            | ((cell.attrs.reverse as u8) << 4)
            | ((cell.attrs.strikethrough as u8) << 5)
            | ((cell.attrs.dim as u8) << 6)
            | ((cell.attrs.hidden as u8) << 7);
        buf.push(attrs_byte);
        buf.push(cell.attrs.underline_style);
        match &cell.attrs.underline_color {
            None => buf.push(0),
            Some(BinaryColor::Default) => buf.push(1),
            Some(BinaryColor::Indexed(i)) => {
                buf.push(2);
                buf.push(*i);
            }
            Some(BinaryColor::Rgb(r, g, b)) => {
                buf.push(3);
                buf.extend_from_slice(&[*r, *g, *b]);
            }
        }
    }
    xxh3_64(&buf)
}

/// Row with hash for diff detection
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RowData {
    #[serde(rename = "i")]
    index: u16,
    #[serde(rename = "h")]
    hash: u64,
    #[serde(rename = "c")]
    cells: Vec<SerializableCell>,
}

/// Frame data sent to clients (diff-based)
#[derive(Debug, Clone, Serialize, Deserialize)]
struct FrameData {
    #[serde(rename = "r")]
    rows: Vec<RowData>,
    #[serde(rename = "cr")]
    cursor_row: u16,
    #[serde(rename = "cc")]
    cursor_col: u16,
    #[serde(rename = "cv")]
    cursor_visible: bool,
    #[serde(rename = "t", skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(rename = "d", skip_serializing_if = "Option::is_none")]
    directory: Option<String>,
    #[serde(rename = "nr")]
    num_rows: u16,
    #[serde(rename = "nc")]
    num_cols: u16,
    #[serde(rename = "full")]
    is_full_frame: bool,
    /// Row, column, text and URI of the links on the screen, once there was one.
    #[serde(default, rename = "l", skip_serializing_if = "Option::is_none")]
    links: Option<Vec<(u16, u16, String, String)>>,
    /// The line of the first row, whether the alternate screen is shown, and the
    /// places of all images, once there was one.
    #[serde(default, rename = "im", skip_serializing_if = "Option::is_none")]
    images: Option<(i64, bool, Vec<ImagePlace>)>,
    #[serde(default, rename = "h", skip_serializing_if = "Option::is_none")]
    history: Option<HistoryRange>,
    #[serde(default, rename = "w")]
    wraps: Vec<Wrap>,
    /// The row and column where the prompts of the shell end.
    #[serde(default, rename = "p")]
    prompts: Vec<(u16, u16)>,
}

/// Which lines the scrollback has: its epoch, the line before which the last
/// epoch's lines are still valid, the first line, the line after the last one, and
/// whether the alternate screen is shown.
type HistoryRange = (u64, i64, i64, i64, bool);

/// A row that goes on in the next one, and how many spaces are the end of it.
type Wrap = (u16, i64);

/// The scrollback of a session. Its lines are numbered from the start of the
/// session, and a line keeps its number and text during an epoch.
struct History {
    lines: RingScrollback,
    epoch: u64,
    /// Lines before this one are the same as in the previous epoch.
    kept: i64,
    /// The line after the last one, which is the first of the screen.
    end: i64,
}

impl History {
    fn new(capacity: usize) -> Self {
        Self {
            lines: RingScrollback::new(capacity),
            // Another server may have used the same session id before.
            epoch: chrono::Utc::now().timestamp_millis().max(0) as u64,
            kept: 0,
            end: 0,
        }
    }

    fn first(&self) -> i64 {
        self.end - self.lines.len() as i64
    }

    /// Apply EVENTS, after which SCROLLED lines have left the screen.
    fn record(&mut self, events: &[TermEvent], scrolled: i64) {
        let mut lowest = None;
        for event in events {
            match event {
                TermEvent::ScrollbackPush(line) => {
                    self.lines.push(line.clone());
                    self.end += 1;
                }
                TermEvent::ScrollbackPushBatch(lines) => {
                    self.lines.push_batch_slice(lines);
                    self.end += lines.len() as i64;
                }
                TermEvent::ScrollbackPop(count) => {
                    for _ in 0..*count {
                        self.lines.pop();
                    }
                    self.end -= *count as i64;
                    lowest = Some(lowest.map_or(self.end, |line: i64| line.min(self.end)));
                }
                TermEvent::ScrollbackClear => self.lines.clear(),
                _ => {}
            }
        }
        if let Some(lowest) = lowest {
            self.epoch += 1;
            self.kept = lowest;
        }
        self.end = scrolled;
    }
}

/// Join the CELLS of a row that look the same: a client reads one object for each run.
fn cell_runs(cells: impl Iterator<Item = SerializableCell>) -> Vec<SerializableCell> {
    let mut runs: Vec<SerializableCell> = Vec::new();
    for mut cell in cells {
        // The second cell of a wide character is empty, except for Hangul Jamo.
        let jamo = |c| matches!(c, '\u{1100}'..='\u{11ff}' | '\u{a960}'..='\u{a97f}' | '\u{d7b0}'..='\u{d7ff}');
        if cell.width == 0 && !cell.char.starts_with(jamo) {
            continue;
        }
        if cell.char.is_empty() {
            cell.char.push(' ');
        }
        match runs.last_mut() {
            Some(run) if run.fg == cell.fg && run.bg == cell.bg && run.attrs == cell.attrs => {
                run.char.push_str(&cell.char)
            }
            _ => {
                cell.width = 1;
                runs.push(cell);
            }
        }
    }
    runs
}

/// `cell_runs' without the empty end of the row.
fn cell_runs_without_end(cells: impl Iterator<Item = SerializableCell>) -> Vec<SerializableCell> {
    let mut runs = cell_runs(cells);
    if let Some(run) = runs.last_mut() {
        let plain = run.fg == SerializableColor::Default
            && run.bg == SerializableColor::Default
            && run.attrs == CellAttrs::empty().into();
        if plain {
            run.char.truncate(run.char.trim_end_matches(' ').len());
            if run.char.is_empty() {
                runs.pop();
            }
        }
    }
    runs
}

/// Terminal events sent to clients
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event_type")]
enum SerializableTermEvent {
    Bell,
    TitleChanged {
        title: String,
    },
    DirectoryChanged {
        path: String,
    },
    ClipboardSet {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selection: Option<String>,
        data: String,
    },
    ClipboardQuery {
        selection: String,
    },
    MouseModeChanged {
        mode: u16,
        enabled: bool,
    },
    ProgramStatus {
        state: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        kind: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        app: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        msg: Option<String>,
    },
    FocusEventsChanged {
        enabled: bool,
    },
    BracketedPasteChanged {
        enabled: bool,
    },
    ApplicationCursorKeysChanged {
        enabled: bool,
    },
    KittyKeyboardFlagsChanged {
        flags: u32,
    },
    CursorShapeChanged {
        shape: String,
    },
    Notification {
        title: String,
        body: String,
    },
    EmacsShellCommand {
        command: String,
        args: Vec<String>,
    },
    UserVarChanged {
        name: String,
        value: String,
    },
    IconNameChanged {
        name: String,
    },
    AttentionRequest {
        urgent: bool,
    },
    BadgeChanged {
        badge: String,
    },
    Progress {
        state: String,
        percent: u8,
    },
    ShellIntegration {
        mark: String,
        exit_code: Option<i32>,
    },
    /// COLOR is empty for the default one.
    ColorChanged {
        target: String,
        color: String,
    },
    #[serde(untagged)]
    Image(ImageUpdate),
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(tag = "type")]
enum ServerMessage {
    Created {
        session_id: String,
    },
    Attached {
        session_id: String,
        rows: u16,
        cols: u16,
    },
    /// Raw output (for backward compatibility with CLI)
    Output {
        data: Vec<u8>,
    },
    /// Rendered frame data (for Emacs client)
    Frame {
        frame: FrameData,
        events: Vec<SerializableTermEvent>,
    },
    /// The lines of the scrollback from START on, and the row, column, text and URI
    /// of their links. There are no lines if EPOCH is over. ASKED is the START of
    /// the request.
    History {
        epoch: u64,
        asked: i64,
        start: i64,
        rows: Vec<Vec<SerializableCell>>,
        links: Vec<(u16, u16, String, String)>,
        wraps: Vec<Wrap>,
        prompts: Vec<(u16, u16)>,
    },
    SessionExit {
        session_id: String,
        #[serde(default)]
        exit_code: Option<i32>,
    },
    Log {
        session_id: String,
        data: String,
        truncated: bool,
    },
    Sessions {
        sessions: Vec<SessionInfo>,
    },
    Error {
        code: String,
        message: String,
    },
    InputAck {
        #[serde(default)]
        seq: Option<u64>,
    },
    InputRejected {
        code: String,
        message: String,
        #[serde(default)]
        seq: Option<u64>,
    },
    Ok,
    Pong,
    /// Internal sentinel: response will be sent asynchronously by the PTY writer thread.
    #[serde(skip)]
    Deferred,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SessionInfo {
    id: String,
    name: Option<String>,
    shell: String,
    cwd: String,
    created: String,
    last_attached: Option<String>,
    attached_clients: usize,
    alive: bool,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    exit_code: Option<i32>,
    #[serde(default)]
    started_at: i64,
    #[serde(default)]
    ended_at: Option<i64>,
    #[serde(default)]
    log_file: Option<String>,
    #[serde(default)]
    log_write_failed: bool,
}

/// Client mode determines what kind of output they receive
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClientMode {
    /// Raw PTY output (for CLI clients)
    Raw,
    /// Rendered frame data as JSON (for Emacs clients, legacy)
    Frame,
    /// Rendered frame data as rkyv binary (for Emacs clients, fast)
    FrameBinary,
}

struct AttachedClient {
    writer: Arc<ClientWriter>,
    mode: ClientMode,
}

#[allow(dead_code)]
enum PtyCommand {
    Write(Vec<u8>),
    Resize { rows: u16, cols: u16 },
    Shutdown,
}

struct RowHashCache {
    hashes: Vec<AtomicU64>,
}

impl RowHashCache {
    fn new(rows: usize) -> Self {
        let mut hashes = Vec::with_capacity(rows);
        for _ in 0..rows {
            hashes.push(AtomicU64::new(0));
        }
        Self { hashes }
    }

    fn get(&self, row: usize) -> u64 {
        self.hashes
            .get(row)
            .map(|h| h.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    fn set(&self, row: usize, hash: u64) {
        if let Some(h) = self.hashes.get(row) {
            h.store(hash, Ordering::Relaxed);
        }
    }

    fn clear_all(&self) {
        for h in &self.hashes {
            h.store(0, Ordering::Relaxed);
        }
    }
}

struct PtyWriteItem {
    data: Vec<u8>,
    ack_writer: Option<Arc<ClientWriter>>,
    seq: Option<u64>,
}

struct Session {
    id: String,
    name: Option<String>,
    shell: String,
    cwd: String,
    created: chrono::DateTime<chrono::Utc>,
    last_attached: Option<chrono::DateTime<chrono::Utc>>,
    command: Option<String>,
    log_file: Option<PathBuf>,
    log_writer: Option<Arc<parking_lot::Mutex<std::fs::File>>>,
    exit_code: Option<i32>,
    ended_at: Option<chrono::DateTime<chrono::Utc>>,
    pty_master: Option<Arc<Mutex<Box<dyn portable_pty::MasterPty + Send>>>>,
    pty_writer: Option<Arc<parking_lot::Mutex<Box<dyn Write + Send>>>>,
    pty_reply_tx: Option<Sender<PtyWriteItem>>,
    pty_query_reply_tx: Option<Sender<Vec<u8>>>,
    palette: parking_lot::Mutex<[Option<(u8, u8, u8)>; 256]>,
    fg_color: parking_lot::Mutex<Option<(u8, u8, u8)>>,
    bg_color: parking_lot::Mutex<Option<(u8, u8, u8)>>,
    cursor_color: parking_lot::Mutex<Option<(u8, u8, u8)>>,
    default_fg_color: parking_lot::Mutex<Option<(u8, u8, u8)>>,
    default_bg_color: parking_lot::Mutex<Option<(u8, u8, u8)>>,
    default_cursor_color: parking_lot::Mutex<Option<(u8, u8, u8)>>,
    /// The first 16 colors as the client shows them, if it told.
    default_ansi_colors: parking_lot::Mutex<Vec<[u8; 3]>>,
    default_selection_bg_color: parking_lot::Mutex<Option<(u8, u8, u8)>>,
    default_selection_fg_color: parking_lot::Mutex<Option<(u8, u8, u8)>>,
    mouse_fg_color: parking_lot::Mutex<Option<(u8, u8, u8)>>,
    mouse_bg_color: parking_lot::Mutex<Option<(u8, u8, u8)>>,
    selection_fg_color: parking_lot::Mutex<Option<(u8, u8, u8)>>,
    selection_bg_color: parking_lot::Mutex<Option<(u8, u8, u8)>>,
    special_colors: parking_lot::Mutex<[Option<(u8, u8, u8)>; 5]>,
    color_stack: parking_lot::Mutex<Vec<ColorSnapshot>>,
    current_directory: parking_lot::Mutex<Option<String>>,
    current_title: parking_lot::Mutex<Option<String>>,
    /// The last badge and icon name, for clients that attach later.
    badge: parking_lot::Mutex<Option<String>>,
    icon_name: parking_lot::Mutex<Option<String>>,
    json_palette_dirty: AtomicBool,
    binary_palette_dirty: AtomicBool,
    child: Option<Box<dyn portable_pty::Child + Send + Sync>>,
    child_killer: Option<Box<dyn portable_pty::ChildKiller + Send + Sync>>,
    #[cfg(unix)]
    child_pid: Option<i32>,
    rows: u16,
    cols: u16,
    attached_clients: Vec<AttachedClient>,
    backend: Option<Arc<parking_lot::RwLock<Box<dyn VtBackend + Send>>>>,
    interceptor: Arc<parking_lot::Mutex<OscInterceptor>>,
    event_channel: Option<emacs_vtermrs::event::SharedEventChannel>,
    final_frame: Option<FrameData>,
    final_binary_frame: Option<BinaryFrameData>,
    /// Bounded ring of recent raw PTY output (64 KiB) replayed to newly attached
    /// Raw CLI clients so initial prompts and TUI screens are never missed (H12).
    raw_replay_buf: parking_lot::Mutex<std::collections::VecDeque<u8>>,
    /// Set to true if writing to the detached session log file failed (H11).
    log_write_failed: AtomicBool,
    history: parking_lot::Mutex<History>,
    pending_events: Arc<parking_lot::Mutex<Vec<TermEvent>>>,
    /// Where the links and images are.
    tracker: Tracker,
    /// Whether a link was on the screen in some frame.
    links_shown: AtomicBool,
    row_hashes: Arc<RowHashCache>,
    binary_row_hashes: Arc<RowHashCache>,
    #[allow(dead_code)]
    pty_cmd_tx: Sender<PtyCommand>,
    shutdown: Arc<AtomicBool>,
    shutdown_wake_tx: Option<std::fs::File>,
    writer_wake_tx: Option<std::fs::File>,
    reaping: Arc<AtomicBool>,
    output_finished: bool,
    exit_policy: ExitPolicy,
    review_time: std::time::Duration,
    /// Set when the shell has exited under `ExitPolicy::Review`.
    review_until: Option<std::time::Instant>,
    /// A client was attached at or after the shell's exit.
    exit_seen: bool,
    sync_flush_scheduled: Arc<AtomicBool>,
    frame_publish_lock: Arc<parking_lot::Mutex<()>>,
    #[allow(dead_code)]
    backend_type: BackendType,
}

fn xterm_256_rgb(index: u8) -> (u8, u8, u8) {
    const ANSI16: [(u8, u8, u8); 16] = [
        (0x00, 0x00, 0x00),
        (0xcd, 0x00, 0x00),
        (0x00, 0xcd, 0x00),
        (0xcd, 0xcd, 0x00),
        (0x00, 0x00, 0xee),
        (0xcd, 0x00, 0xcd),
        (0x00, 0xcd, 0xcd),
        (0xe5, 0xe5, 0xe5),
        (0x7f, 0x7f, 0x7f),
        (0xff, 0x00, 0x00),
        (0x00, 0xff, 0x00),
        (0xff, 0xff, 0x00),
        (0x5c, 0x5c, 0xff),
        (0xff, 0x00, 0xff),
        (0x00, 0xff, 0xff),
        (0xff, 0xff, 0xff),
    ];
    if index < 16 {
        ANSI16[index as usize]
    } else if index < 232 {
        let idx = index - 16;
        let to_c = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
        (to_c(idx / 36), to_c((idx % 36) / 6), to_c(idx % 6))
    } else {
        let gray = 8 + (index - 232) * 10;
        (gray, gray, gray)
    }
}

#[derive(Clone)]
struct ColorSnapshot {
    fg: Option<(u8, u8, u8)>,
    bg: Option<(u8, u8, u8)>,
    cursor: Option<(u8, u8, u8)>,
    mouse_fg: Option<(u8, u8, u8)>,
    mouse_bg: Option<(u8, u8, u8)>,
    selection_fg: Option<(u8, u8, u8)>,
    selection_bg: Option<(u8, u8, u8)>,
    special_colors: [Option<(u8, u8, u8)>; 5],
    palette: [Option<(u8, u8, u8)>; 256],
}

/// Per-frame/history snapshot of active OSC 4/10/11 overrides so cell resolution
/// takes 3 mutex locks once instead of 3 locks per cell and cannot tear mid-row.
struct ColorOverrides {
    palette: [Option<(u8, u8, u8)>; 256],
    fg: Option<(u8, u8, u8)>,
    bg: Option<(u8, u8, u8)>,
    has_any: bool,
}

impl ColorOverrides {
    fn apply(&self, mut cell: Cell) -> Cell {
        if !self.has_any {
            return cell;
        }
        cell.fg = match cell.fg {
            Color::Indexed(idx) => match self.palette[idx as usize] {
                Some((r, g, b)) => Color::Rgb(r, g, b),
                None => Color::Indexed(idx),
            },
            Color::Default => match self.fg {
                Some((r, g, b)) => Color::Rgb(r, g, b),
                None => Color::Default,
            },
            other => other,
        };
        cell.bg = match cell.bg {
            Color::Indexed(idx) => match self.palette[idx as usize] {
                Some((r, g, b)) => Color::Rgb(r, g, b),
                None => Color::Indexed(idx),
            },
            Color::Default => match self.bg {
                Some((r, g, b)) => Color::Rgb(r, g, b),
                None => Color::Default,
            },
            other => other,
        };
        if let Some(Color::Indexed(idx)) = cell.underline_color {
            if let Some((r, g, b)) = self.palette[idx as usize] {
                cell.underline_color = Some(Color::Rgb(r, g, b));
            }
        }
        cell
    }
}

fn clipboard_selection_code(
    sel: &emacs_vtermrs::osc_interceptor::ClipboardSelection,
) -> String {
    use emacs_vtermrs::osc_interceptor::ClipboardSelection;
    match sel {
        ClipboardSelection::Clipboard => "c".to_string(),
        ClipboardSelection::Primary => "p".to_string(),
        ClipboardSelection::Both => "cp".to_string(),
        ClipboardSelection::Custom(s) => s.clone(),
    }
}

impl Session {
    #[allow(clippy::too_many_arguments)]
    fn new(
        id: String,
        name: Option<String>,
        shell: String,
        args: Vec<String>,
        cwd: String,
        env: HashMap<String, String>,
        rows: u16,
        cols: u16,
        backend_type: BackendType,
        command: Option<String>,
        log_file: Option<String>,
    ) -> Result<(Self, PtyReaderHandle, Option<std::fs::File>)> {
        // Cap dimensions so worst-case full JSON frame stays well within the
        // Elisp client's 32 MiB receive limit (R12-H05).
        let rows = rows.clamp(1, 200);
        let cols = cols.clamp(2, 400);
        let pty_system = portable_pty::native_pty_system();
        let pty_pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("Failed to create PTY")?;

        let effective_args = if args.is_empty() {
            if let Some(ref cmd_str) = command {
                let shell_base = std::path::Path::new(&shell)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                let flag = if shell_base == "cmd" || shell_base == "cmd.exe" {
                    "/C"
                } else {
                    "-c"
                };
                vec![flag.to_string(), cmd_str.clone()]
            } else {
                args
            }
        } else {
            args
        };

        // The library takes the home directory instead, where a command can do harm.
        if command.is_some() && !cwd.trim().is_empty() && !std::path::Path::new(&cwd).is_dir() {
            anyhow::bail!("No such directory: {cwd}");
        }

        let (log_path, log_writer) = if let Some(lf) = log_file.filter(|s| !s.is_empty()) {
            let path = PathBuf::from(&lf);
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("Failed to create log directory {:?}", parent))?;
                }
            }
            let mut log_opts = std::fs::OpenOptions::new();
            log_opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                log_opts.mode(0o600);
            }
            let file = log_opts
                .open(&path)
                .with_context(|| format!("Failed to create new log file {:?}", path))?;
            (Some(path), Some(Arc::new(parking_lot::Mutex::new(file))))
        } else {
            (None, None)
        };

        let effective_cwd = if cwd.trim().is_empty() {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| std::env::temp_dir().to_string_lossy().into_owned())
        } else {
            cwd
        };

        let terminal_name = env.get("VTERMRS_TERMINAL_NAME").cloned();
        let mut variables: Vec<(String, String)> =
            [("TERM", "xterm-256color"), ("COLORTERM", "truecolor"), ("INSIDE_EMACS", "vterm")]
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .into();
        variables.extend(env);
        let mut cmd = CommandBuilder::new(&shell);
        cmd.args(&effective_args);
        cmd.cwd(&effective_cwd);
        for (name, value) in &variables {
            cmd.env(name, value);
        }

        // Complete ALL fallible initialization (VT backend, PTY writer, PTY reader)
        // BEFORE spawning the child process so a failure can never leak an untracked
        // or unreaped child process (R16-H03).
        let event_channel = emacs_vtermrs::event::create_event_channel();
        let backend = create_backend(backend_type, rows, cols, Some(event_channel.sender()))?;
        let (pty_cmd_tx, _pty_cmd_rx) = bounded::<PtyCommand>(256);

        let pty_writer = pty_pair
            .master
            .take_writer()
            .context("Failed to get PTY writer")?;

        #[cfg(unix)]
        let (pty_read_handle, pty_write_file_opt, shutdown_wake_rx, shutdown_wake_tx, writer_wake_rx_opt, writer_wake_tx) = {
            use std::os::unix::io::FromRawFd;
            let raw_master = pty_pair
                .master
                .as_raw_fd()
                .ok_or_else(|| anyhow::anyhow!("PTY master raw fd unavailable"))?;
            // Set O_NONBLOCK on the PTY master open file description so neither
            // reader nor writer can ever block indefinitely after Kill (R25-H01).
            unsafe {
                let flags = libc::fcntl(raw_master, libc::F_GETFL);
                if flags >= 0 {
                    let _ = libc::fcntl(raw_master, libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
            }
            let dup_read_fd = unsafe { libc::fcntl(raw_master, libc::F_DUPFD_CLOEXEC, 0) };
            if dup_read_fd < 0 {
                return Err(std::io::Error::last_os_error()).context("Failed to dup PTY read fd");
            }
            let pty_read_file = unsafe { std::fs::File::from_raw_fd(dup_read_fd) };
            let dup_write_fd = unsafe { libc::fcntl(raw_master, libc::F_DUPFD_CLOEXEC, 0) };
            if dup_write_fd < 0 {
                return Err(std::io::Error::last_os_error()).context("Failed to dup PTY write fd");
            }
            let pty_write_file = unsafe { std::fs::File::from_raw_fd(dup_write_fd) };
            let mut rpipe = [0i32; 2];
            if unsafe { libc::pipe(rpipe.as_mut_ptr()) } != 0 {
                return Err(std::io::Error::last_os_error()).context("Failed to create reader wake pipe");
            }
            unsafe {
                let _ = libc::fcntl(rpipe[0], libc::F_SETFD, libc::FD_CLOEXEC);
                let _ = libc::fcntl(rpipe[1], libc::F_SETFD, libc::FD_CLOEXEC);
            }
            let wake_rx = unsafe { std::fs::File::from_raw_fd(rpipe[0]) };
            let wake_tx = unsafe { std::fs::File::from_raw_fd(rpipe[1]) };
            let mut wpipe = [0i32; 2];
            if unsafe { libc::pipe(wpipe.as_mut_ptr()) } != 0 {
                return Err(std::io::Error::last_os_error()).context("Failed to create writer wake pipe");
            }
            unsafe {
                let _ = libc::fcntl(wpipe[0], libc::F_SETFD, libc::FD_CLOEXEC);
                let _ = libc::fcntl(wpipe[1], libc::F_SETFD, libc::FD_CLOEXEC);
            }
            let w_wake_rx = unsafe { std::fs::File::from_raw_fd(wpipe[0]) };
            let w_wake_tx = unsafe { std::fs::File::from_raw_fd(wpipe[1]) };
            (
                pty_read_file,
                Some(pty_write_file),
                Some(wake_rx),
                Some(wake_tx),
                Some(w_wake_rx),
                Some(w_wake_tx),
            )
        };

        #[cfg(windows)]
        let (pty_read_handle, shutdown_wake_rx, shutdown_wake_tx, writer_wake_tx) = {
            let reader = pty_pair
                .master
                .try_clone_reader()
                .context("Failed to clone PTY reader")?;
            (reader, None, None, None)
        };

        let mut interceptor = OscInterceptor::new();
        interceptor.set_event_sender(event_channel.sender());
        interceptor.set_screen_size(rows, cols);
        if let Some(name) = terminal_name {
            interceptor.set_terminal_name(&name);
        }

        #[cfg(unix)]
        let spawned = if command.is_some() {
            pty_pair
                .master
                .tty_name()
                .context("The terminal has no name")
                .and_then(|tty| {
                    spawn_in_directory(&tty, &effective_cwd, &shell, &effective_args, &variables)
                })
                .map(|child| Box::new(child) as Box<dyn portable_pty::Child + Send + Sync>)
        } else {
            spawn_shell(&pty_pair, cmd)
        };
        #[cfg(not(unix))]
        let spawned = spawn_shell(&pty_pair, cmd);
        let mut child = spawned.inspect_err(|_| {
            // It holds nothing yet.
            if let Some(path) = &log_path {
                let _ = std::fs::remove_file(path);
            }
        })?;
        let child_killer = Some(child.clone_killer());
        #[cfg(unix)]
        let child_pid = child.process_id().and_then(|pid| i32::try_from(pid).ok());

        let shutdown_flag = Arc::new(AtomicBool::new(false));
        let pty_writer_arc = Arc::new(parking_lot::Mutex::new(pty_writer));
        // Dedicated bounded PTY writer thread so neither PTY replies nor client Input
        // can ever block the client handler thread (H-01, R24-H02, R25-H01, R26-H01).
        // Client Input acknowledgements are sent ONLY after the bytes are actually
        // written to the PTY master so CLI input credits reflect true PTY progress.
        let (pty_reply_tx, pty_reply_rx) = bounded::<PtyWriteItem>(256);
        // Dedicated bounded channel for terminal query replies (OSC 4/10/11/12/7501,
        // Kitty keyboard query, XTWINOPS, DECRQM) with fair `select!` so neither
        // unbounded growth nor client-input starvation can occur.
        let (pty_query_reply_tx, pty_query_reply_rx) = bounded::<Vec<u8>>(256);
        let writer_shutdown = Arc::clone(&shutdown_flag);
        #[cfg(unix)]
        {
            let mut write_file = pty_write_file_opt.unwrap();
            let _wake_rx = writer_wake_rx_opt.unwrap();
            if let Err(e) = thread::Builder::new()
                .name("vtermrs-pty-writer".to_string())
                .spawn(move || {
                    use std::os::unix::io::AsRawFd;
                    let write_fd = write_file.as_raw_fd();
                    let wake_fd = _wake_rx.as_raw_fd();
                    let notify_closed = |item: PtyWriteItem| {
                        if let Some(w) = item.ack_writer {
                            let _ = send_message(
                                &w,
                                &ServerMessage::InputRejected {
                                    code: "IO_ERROR".to_string(),
                                    message: "PTY writer closed".to_string(),
                                    seq: item.seq,
                                },
                            );
                        }
                    };
                    loop {
                        let item = crossbeam_channel::select! {
                            recv(pty_query_reply_rx) -> msg => match msg {
                                Ok(data) => PtyWriteItem { data, ack_writer: None, seq: None },
                                Err(_) => match pty_reply_rx.recv() {
                                    Ok(item) => item,
                                    Err(_) => break,
                                },
                            },
                            recv(pty_reply_rx) -> msg => match msg {
                                Ok(item) => item,
                                Err(_) => break,
                            },
                        };
                        let mut offset = 0usize;
                        let mut write_ok = true;
                        while offset < item.data.len() {
                            if writer_shutdown.load(Ordering::Acquire) {
                                write_ok = false;
                                break;
                            }
                            let mut pfds = [
                                libc::pollfd {
                                    fd: write_fd,
                                    events: libc::POLLOUT,
                                    revents: 0,
                                },
                                libc::pollfd {
                                    fd: wake_fd,
                                    events: libc::POLLIN,
                                    revents: 0,
                                },
                            ];
                            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, 200) };
                            if rc < 0 {
                                if std::io::Error::last_os_error().kind()
                                    == std::io::ErrorKind::Interrupted
                                {
                                    continue;
                                }
                                write_ok = false;
                                break;
                            }
                            if writer_shutdown.load(Ordering::Acquire) || pfds[1].revents != 0 {
                                write_ok = false;
                                break;
                            }
                            if rc == 0 || (pfds[0].revents & (libc::POLLOUT | libc::POLLERR | libc::POLLHUP)) == 0 {
                                continue;
                            }
                            if pfds[0].revents & (libc::POLLERR | libc::POLLHUP) != 0
                                && (pfds[0].revents & libc::POLLOUT) == 0
                            {
                                write_ok = false;
                                break;
                            }
                            match write_file.write(&item.data[offset..]) {
                                Ok(0) => {
                                    write_ok = false;
                                    break;
                                }
                                Ok(n) => offset += n,
                                Err(e)
                                    if e.kind() == std::io::ErrorKind::WouldBlock
                                        || e.kind() == std::io::ErrorKind::Interrupted =>
                                {
                                    continue;
                                }
                                Err(_) => {
                                    write_ok = false;
                                    break;
                                }
                            }
                        }
                        if write_ok {
                            if let Some(w) = item.ack_writer {
                                let _ = send_message(&w, &ServerMessage::InputAck { seq: item.seq });
                            }
                        } else {
                            notify_closed(item);
                            for pending in pty_reply_rx.try_iter() {
                                notify_closed(pending);
                            }
                            return;
                        }
                    }
                }) {
                if let Some(mut k) = child_killer {
                    let _ = k.kill();
                }
                let _ = child.wait();
                return Err(anyhow::anyhow!("Failed to spawn PTY writer thread: {}", e));
            }
        }
        #[cfg(windows)]
        {
            let pty_writer_bg = Arc::clone(&pty_writer_arc);
            if let Err(e) = thread::Builder::new()
                .name("vtermrs-pty-writer".to_string())
                .spawn(move || {
                    let notify_closed = |item: PtyWriteItem| {
                        if let Some(w) = item.ack_writer {
                            let _ = send_message(
                                &w,
                                &ServerMessage::InputRejected {
                                    code: "IO_ERROR".to_string(),
                                    message: "PTY writer closed".to_string(),
                                    seq: item.seq,
                                },
                            );
                        }
                    };
                    loop {
                        let item = crossbeam_channel::select! {
                            recv(pty_query_reply_rx) -> msg => match msg {
                                Ok(data) => PtyWriteItem { data, ack_writer: None, seq: None },
                                Err(_) => match pty_reply_rx.recv() {
                                    Ok(item) => item,
                                    Err(_) => break,
                                },
                            },
                            recv(pty_reply_rx) -> msg => match msg {
                                Ok(item) => item,
                                Err(_) => break,
                            },
                        };
                        if writer_shutdown.load(Ordering::Acquire) {
                            notify_closed(item);
                            for pending in pty_reply_rx.try_iter() {
                                notify_closed(pending);
                            }
                            return;
                        }
                        let write_ok = {
                            let mut w = pty_writer_bg.lock();
                            w.write_all(&item.data).is_ok() && w.flush().is_ok()
                        };
                        if write_ok {
                            if let Some(w) = item.ack_writer {
                                let _ = send_message(&w, &ServerMessage::InputAck { seq: item.seq });
                            }
                        } else {
                            notify_closed(item);
                            for pending in pty_reply_rx.try_iter() {
                                notify_closed(pending);
                            }
                            return;
                        }
                    }
                }) {
                if let Some(mut k) = child_killer {
                    let _ = k.kill();
                }
                let _ = child.wait();
                return Err(anyhow::anyhow!("Failed to spawn PTY writer thread: {}", e));
            }
        }

        Ok((
            Self {
                id,
                name,
                shell,
                cwd: effective_cwd,
                created: chrono::Utc::now(),
                last_attached: None,
                command,
                log_file: log_path,
                log_writer,
                exit_code: None,
                ended_at: None,
                pty_master: Some(Arc::new(Mutex::new(pty_pair.master))),
                pty_writer: Some(pty_writer_arc),
                pty_reply_tx: Some(pty_reply_tx),
                pty_query_reply_tx: Some(pty_query_reply_tx),
                palette: parking_lot::Mutex::new([None; 256]),
                fg_color: parking_lot::Mutex::new(None),
                bg_color: parking_lot::Mutex::new(None),
                cursor_color: parking_lot::Mutex::new(None),
                default_fg_color: parking_lot::Mutex::new(None),
                default_bg_color: parking_lot::Mutex::new(None),
                default_cursor_color: parking_lot::Mutex::new(None),
                default_ansi_colors: parking_lot::Mutex::new(Vec::new()),
                default_selection_bg_color: parking_lot::Mutex::new(None),
                default_selection_fg_color: parking_lot::Mutex::new(None),
                mouse_fg_color: parking_lot::Mutex::new(None),
                mouse_bg_color: parking_lot::Mutex::new(None),
                selection_fg_color: parking_lot::Mutex::new(None),
                selection_bg_color: parking_lot::Mutex::new(None),
                special_colors: parking_lot::Mutex::new([None; 5]),
                color_stack: parking_lot::Mutex::new(Vec::new()),
                current_directory: parking_lot::Mutex::new(None),
                current_title: parking_lot::Mutex::new(None),
                badge: parking_lot::Mutex::new(None),
                icon_name: parking_lot::Mutex::new(None),
                json_palette_dirty: AtomicBool::new(false),
                binary_palette_dirty: AtomicBool::new(false),
                child: Some(child),
                child_killer,
                #[cfg(unix)]
                child_pid,
                rows,
                cols,
                attached_clients: Vec::new(),
                backend: Some(Arc::new(parking_lot::RwLock::new(backend))),
                interceptor: Arc::new(parking_lot::Mutex::new(interceptor)),
                event_channel: Some(event_channel),
                final_frame: None,
                final_binary_frame: None,
                raw_replay_buf: parking_lot::Mutex::new(std::collections::VecDeque::new()),
                log_write_failed: AtomicBool::new(false),
                history: parking_lot::Mutex::new(History::new(SERVER_HISTORY_LIMIT)),
                pending_events: Arc::new(parking_lot::Mutex::new(Vec::new())),
                tracker: Tracker::default(),
                links_shown: AtomicBool::new(false),
                row_hashes: Arc::new(RowHashCache::new(rows as usize)),
                binary_row_hashes: Arc::new(RowHashCache::new(rows as usize)),
                pty_cmd_tx,
                shutdown: shutdown_flag,
                shutdown_wake_tx,
                writer_wake_tx,
                reaping: Arc::new(AtomicBool::new(false)),
                output_finished: false,
                exit_policy: ExitPolicy::default(),
                review_time: std::time::Duration::from_secs(DEFAULT_REVIEW_SECS.into()),
                review_until: None,
                exit_seen: false,
                sync_flush_scheduled: Arc::new(AtomicBool::new(false)),
                frame_publish_lock: Arc::new(parking_lot::Mutex::new(())),
                backend_type,
            },
            pty_read_handle,
            shutdown_wake_rx,
        ))
    }

    fn poll_exit_status(&mut self, wait_briefly: bool) -> Option<i32> {
        if let Some(code) = self.exit_code {
            return Some(code);
        }
        let max_attempts = if wait_briefly { 15 } else { 1 };
        if let Some(child) = self.child.as_mut() {
            for attempt in 0..max_attempts {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        let code = exit_code_of(&status);
                        self.exit_code = Some(code);
                        if self.ended_at.is_none() {
                            self.ended_at = Some(chrono::Utc::now());
                        }
                        return Some(code);
                    }
                    Ok(None) => {
                        if attempt + 1 < max_attempts {
                            thread::sleep(Duration::from_millis(10));
                        }
                    }
                    Err(_) => {
                        if self.ended_at.is_none() {
                            self.ended_at = Some(chrono::Utc::now());
                        }
                        return None;
                    }
                }
            }
        }
        None
    }

    /// End the shell, and with a detached command all of its processes. An
    /// interactive shell only gets a hangup, as from a closed terminal.
    fn kill_process(&mut self) {
        #[cfg(unix)]
        if self.command.is_some() && self.is_alive() {
            // The child leads a session of its own. It runs, also when a thread waits for it.
            if let Some(pid) = self.child_pid.filter(|&pid| pid > 1) {
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
        }
        if let Some(mut killer) = self.child_killer.take() {
            let _ = killer.kill();
        }
    }

    fn is_alive(&mut self) -> bool {
        if self.exit_code.is_some() {
            return false;
        }
        if self.reaping.load(Ordering::Acquire) {
            return true;
        }
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    self.exit_code = Some(exit_code_of(&status));
                    if self.ended_at.is_none() {
                        self.ended_at = Some(chrono::Utc::now());
                    }
                    false
                }
                Ok(None) => true,
                Err(_) => {
                    if self.ended_at.is_none() {
                        self.ended_at = Some(chrono::Utc::now());
                    }
                    false
                }
            }
        } else {
            false
        }
    }

    fn feeder(&self) -> Option<Feeder<'_, Box<dyn VtBackend + Send>>> {
        Some(Feeder {
            tracker: &self.tracker,
            backend: self.backend.as_ref()?,
            interceptor: &self.interceptor,
            sender: self.event_channel.as_ref()?.sender(),
            keeps_history: true,
            cols: self.cols,
        })
    }

    fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
        // Cap dimensions so worst-case full JSON frame stays well within the
        // Elisp client's 32 MiB receive limit (R12-H05).
        let rows = rows.clamp(1, 200);
        let cols = cols.clamp(2, 400);
        if let Some(ref pty_master) = self.pty_master {
            pty_master
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .resize(PtySize {
                    rows,
                    cols,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .context("Failed to resize PTY")?;
        }

        if let Some(feeder) = self.feeder() {
            feeder.resize(rows, cols)?;
        }
        self.rows = rows;
        self.cols = cols;
        // The scrollback and the images may have changed.
        self.process_pty_output_chunk(&[])?;
        self.row_hashes = Arc::new(RowHashCache::new(rows as usize));
        self.binary_row_hashes = Arc::new(RowHashCache::new(rows as usize));

        Ok(())
    }

    fn push_raw_replay(&self, data: &[u8]) {
        const MAX_RAW_REPLAY_BYTES: usize = 64 * 1024;
        if data.is_empty() {
            return;
        }
        let mut replay = self.raw_replay_buf.lock();
        let truncated = data.len() > MAX_RAW_REPLAY_BYTES;
        let slice = if truncated {
            &data[data.len() - MAX_RAW_REPLAY_BYTES..]
        } else {
            data
        };
        let overflow = replay
            .len()
            .saturating_add(slice.len())
            .saturating_sub(MAX_RAW_REPLAY_BYTES);
        if overflow > 0 {
            let to_drop = overflow.min(replay.len());
            replay.drain(..to_drop);
        }
        replay.extend(slice.iter().copied());
        if truncated || overflow > 0 {
            // Advance past up to 3 leading UTF-8 continuation bytes so replayed
            // output never starts mid-codepoint even after a >64KiB single burst.
            let mut cont = 0;
            while cont < 3 && replay.front().is_some_and(|&b| (b & 0xC0) == 0x80) {
                replay.pop_front();
                cont += 1;
            }
        }
    }

    /// The numbers of the sequence that asks for TARGET, and its color.
    fn color_answer(&self, target: &emacs_vtermrs::osc_interceptor::ColorTarget) -> (String, String) {
        use emacs_vtermrs::osc_interceptor::ColorTarget;
        let default_fg = self.default_fg_color.lock().unwrap_or((0xff, 0xff, 0xff));
        let default_bg = self.default_bg_color.lock().unwrap_or((0x00, 0x00, 0x00));
        let default_cursor = self.default_cursor_color.lock().unwrap_or(default_fg);
        let (code, (r, g, b)) = match target {
            ColorTarget::Foreground => {
                ("10".to_string(), self.fg_color.lock().unwrap_or(default_fg))
            }
            ColorTarget::Background => {
                ("11".to_string(), self.bg_color.lock().unwrap_or(default_bg))
            }
            ColorTarget::Cursor => {
                ("12".to_string(), self.cursor_color.lock().unwrap_or(default_cursor))
            }
            ColorTarget::MouseForeground => {
                ("13".to_string(), self.mouse_fg_color.lock().unwrap_or(default_fg))
            }
            ColorTarget::MouseBackground => {
                ("14".to_string(), self.mouse_bg_color.lock().unwrap_or(default_bg))
            }
            ColorTarget::SelectionBackground => {
                let theme = self.default_selection_bg_color.lock().unwrap_or(default_fg);
                ("17".to_string(), self.selection_bg_color.lock().unwrap_or(theme))
            }
            ColorTarget::SelectionForeground => {
                let theme = self.default_selection_fg_color.lock().unwrap_or(default_bg);
                ("19".to_string(), self.selection_fg_color.lock().unwrap_or(theme))
            }
            ColorTarget::Palette(idx) => {
                let default = self
                    .default_ansi_colors
                    .lock()
                    .get(*idx as usize)
                    .map(|c| (c[0], c[1], c[2]));
                (format!("4;{}", idx), self.palette.lock()[*idx as usize]
                    .or(default)
                    .unwrap_or_else(|| xterm_256_rgb(*idx)))
            }
            ColorTarget::Bold => {
                ("5;0".to_string(), self.special_colors.lock()[0].unwrap_or(default_fg))
            }
            ColorTarget::Underline => {
                ("5;1".to_string(), self.special_colors.lock()[1].unwrap_or(default_fg))
            }
            ColorTarget::Blink => {
                ("5;2".to_string(), self.special_colors.lock()[2].unwrap_or(default_fg))
            }
            ColorTarget::ReverseVideo => {
                ("5;3".to_string(), self.special_colors.lock()[3].unwrap_or(default_fg))
            }
            ColorTarget::Italic => {
                ("5;4".to_string(), self.special_colors.lock()[4].unwrap_or(default_fg))
            }
        };
        let color = format!("rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}");
        (code, color)
    }

    /// Whether the background is dark: that of the program, or else of the client's theme.
    fn is_dark(&self) -> bool {
        let own = *self.bg_color.lock();
        let bg = own.or(*self.default_bg_color.lock()).unwrap_or((0, 0, 0));
        is_dark_background(bg)
    }

    fn set_default_colors(
        &self,
        fg: Option<(u8, u8, u8)>,
        bg: Option<(u8, u8, u8)>,
        cursor: Option<(u8, u8, u8)>,
    ) {
        let was_dark = self.is_dark();
        if let Some(c) = fg {
            *self.default_fg_color.lock() = Some(c);
        }
        if let Some(c) = bg {
            *self.default_bg_color.lock() = Some(c);
        }
        if let Some(c) = cursor {
            *self.default_cursor_color.lock() = Some(c);
        }
        let dark = self.is_dark();
        if dark != was_dark && self.interceptor.lock().color_scheme_reports() {
            if let Some(ref tx) = self.pty_query_reply_tx {
                if tx.try_send(color_scheme_report(dark).into()).is_err() {
                    eprintln!("[vtermrs] Session {} does not read, not told of the theme", self.id);
                }
            }
        }
    }

    fn set_default_selection_colors(&self, bg: Option<[u8; 3]>, fg: Option<[u8; 3]>) {
        if let Some([r, g, b]) = bg {
            *self.default_selection_bg_color.lock() = Some((r, g, b));
        }
        if let Some([r, g, b]) = fg {
            *self.default_selection_fg_color.lock() = Some((r, g, b));
        }
    }

    fn set_default_ansi_colors(&self, colors: Vec<[u8; 3]>) {
        if colors.len() == 16 {
            *self.default_ansi_colors.lock() = colors;
        }
    }

    fn process_pty_output(&self, mut data: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
        // Mirror Direct mode's stream-boundary splitting for `CSI 3 J` and
        // `OSC 1337;ClearScrollback` so newly scrolled lines emitted after a clear
        // in the same PTY read buffer are never wiped by a late `clear_scrollback()`.
        let mut total_replies = Vec::new();
        let mut total_filtered = Vec::new();
        let mut run_chunk = |chunk: &[u8]| -> Result<()> {
            if chunk.is_empty() {
                return Ok(());
            }
            let (r, f) = self.process_pty_output_chunk(chunk)?;
            total_replies.extend_from_slice(&r);
            total_filtered.extend_from_slice(&f);
            Ok(())
        };

        if !data.is_empty() {
            let (in_osc, in_osc_esc, in_csi, in_escape) = {
                let guard = self.interceptor.lock();
                (
                    guard.is_in_osc(),
                    guard.is_in_osc_escape(),
                    guard.is_in_csi(),
                    guard.is_in_escape(),
                )
            };
            if in_osc {
                let term_end = if in_osc_esc
                    && matches!(data.first(), Some(&b'\\' | &0x07 | &0x9c))
                {
                    Some(1)
                } else {
                    let bel_pos = memchr::memchr(0x07, data).map(|i| i + 1);
                    let c1_st_pos = memchr::memchr(0x9c, data).map(|i| i + 1);
                    let st_pos = memchr::memmem::find(data, b"\x1b\\").map(|i| i + 2);
                    [bel_pos, c1_st_pos, st_pos].into_iter().flatten().min()
                };
                if let Some(end) = term_end {
                    run_chunk(&data[..end])?;
                    data = &data[end..];
                    if data.is_empty() {
                        return Ok((total_replies, total_filtered));
                    }
                }
            } else if in_csi {
                if let Some(idx) = data
                    .iter()
                    .position(|&b| (0x40..=0x7E).contains(&b) || b == 0x1B || b == 0x18 || b == 0x1A)
                {
                    let end = if data[idx] == 0x1B { idx } else { idx + 1 };
                    if end > 0 {
                        run_chunk(&data[..end])?;
                        data = &data[end..];
                        if data.is_empty() {
                            return Ok((total_replies, total_filtered));
                        }
                    }
                }
            } else if in_escape {
                if data.starts_with(b"]") {
                    let tail = &data[1..];
                    let bel_pos = memchr::memchr(0x07, tail).map(|i| 1 + i + 1);
                    let c1_st_pos = memchr::memchr(0x9c, tail).map(|i| 1 + i + 1);
                    let st_pos = memchr::memmem::find(tail, b"\x1b\\").map(|i| 1 + i + 2);
                    if let Some(end) = [bel_pos, c1_st_pos, st_pos].into_iter().flatten().min() {
                        run_chunk(&data[..end])?;
                        data = &data[end..];
                        if data.is_empty() {
                            return Ok((total_replies, total_filtered));
                        }
                    }
                } else if data.starts_with(b"[") {
                    let tail = &data[1..];
                    if let Some(idx) = tail
                        .iter()
                        .position(|&b| (0x40..=0x7E).contains(&b) || b == 0x1B || b == 0x18 || b == 0x1A)
                    {
                        let end = if tail[idx] == 0x1B { 1 + idx } else { 1 + idx + 1 };
                        run_chunk(&data[..end])?;
                        data = &data[end..];
                        if data.is_empty() {
                            return Ok((total_replies, total_filtered));
                        }
                    }
                }
            }
        }

        const OSC_1337_CLEAR: &[u8] = b"\x1b]1337;ClearScrollback";
        if data.len() >= 4 {
            let mut rest = data;
            let mut found_split = false;
            loop {
                let p_csi = emacs_vtermrs::osc_interceptor::find_csi_3j(rest);
                let p_osc = memchr::memmem::find(rest, OSC_1337_CLEAR);
                let next_hit = match (p_csi, p_osc) {
                    (Some((a, a_end)), Some(b)) => {
                        Some(if a <= b { (a, Some(a_end)) } else { (b, None) })
                    }
                    (Some((a, a_end)), None) => Some((a, Some(a_end))),
                    (None, Some(b)) => Some((b, None)),
                    (None, None) => None,
                };
                let Some((pos, csi_end)) = next_hit else {
                    break;
                };
                let mut clear_end = if let Some(end) = csi_end {
                    end
                } else {
                    let after_prefix = pos + OSC_1337_CLEAR.len();
                    let tail = &rest[after_prefix..];
                    if tail.starts_with(b"\x07") || tail.starts_with(b"\x9c") {
                        after_prefix + 1
                    } else if tail.starts_with(b"\x1b\\") {
                        after_prefix + 2
                    } else if tail.is_empty() || tail == b"\x1b" {
                        break;
                    } else {
                        found_split = true;
                        run_chunk(&rest[..after_prefix])?;
                        rest = &rest[after_prefix..];
                        continue;
                    }
                };
                found_split = true;
                run_chunk(&rest[..pos])?;
                if !self.interceptor.lock().is_in_ground() {
                    run_chunk(&rest[pos..clear_end])?;
                    rest = &rest[clear_end..];
                    continue;
                }
                loop {
                    let tail = &rest[clear_end..];
                    if tail.starts_with(b"\x1b[2J") {
                        clear_end += 4;
                    } else if tail.starts_with(b"\x1b[H") {
                        clear_end += 3;
                    } else if tail.starts_with(b"\x1b[1;1H") {
                        clear_end += 6;
                    } else {
                        break;
                    }
                }
                run_chunk(&rest[pos..clear_end])?;
                rest = &rest[clear_end..];
            }
            if found_split {
                run_chunk(rest)?;
                return Ok((total_replies, total_filtered));
            }
        }

        run_chunk(data)?;
        Ok((total_replies, total_filtered))
    }

    fn process_pty_output_chunk(&self, data: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
        const MAX_PENDING_EVENTS: usize = 2048;

        let mut filtered = match self.feeder() {
            Some(feeder) => feeder.write(data)?,
            None => self.interceptor.lock().process(data),
        };

        let mut replies = Vec::new();
        let mut backend_replies = Vec::new();
        if !data.is_empty() {
            if let Some(ref backend_arc) = self.backend {
                let mut backend = backend_arc.write();
                let mut reply_buf = [0u8; 4096];
                loop {
                    let n = backend.output_read(&mut reply_buf);
                    if n == 0 {
                        break;
                    }
                    backend_replies.extend_from_slice(&reply_buf[..n]);
                    if n < reply_buf.len() {
                        break;
                    }
                }
            }
        }

        let events = self
            .event_channel
            .as_ref()
            .map(|ch| ch.drain())
            .unwrap_or_default();
        let events = self.tracker.image_updates(events);
        if !events.is_empty() {
            if let Some(ref channel) = self.event_channel {
                let first_line = {
                    let mut history = self.history.lock();
                    history.record(&events, channel.sender().scrolled_lines());
                    history.first()
                };
                self.tracker.forget_before(first_line);
            }
            for ev in &events {
                match ev {
                    TermEvent::ProgramStatusQuery => {
                        replies.extend_from_slice(b"\x1b]7501;ok\x1b\\");
                    }
                    TermEvent::ColorSchemeQuery => {
                        replies.extend_from_slice(color_scheme_report(self.is_dark()).as_bytes());
                    }
                    TermEvent::KittyKeyboardQuery(bits) => {
                        replies.extend_from_slice(format!("\x1b[?{}u", bits).as_bytes());
                    }
                    TermEvent::KittyKeyboardPush(flags) | TermEvent::KittyKeyboardPop(flags) => {
                        // Forward negotiated Kitty keyboard mode changes to Raw CLI clients
                        // (after VT backend already processed `filtered`, keeping queries stripped).
                        filtered.extend_from_slice(format!("\x1b[={}u", flags.to_bits()).as_bytes());
                    }
                    TermEvent::WindowSizeQuery(kind) => {
                        let (rows, cols) = self
                            .backend
                            .as_ref()
                            .map(|b| {
                                let g = b.read();
                                (g.get_rows(), g.get_cols())
                            })
                            .unwrap_or((self.rows, self.cols));
                        // The server does not know the font of its clients.
                        let reply = match kind {
                            16 => "\x1b[6;16;8t".to_string(),
                            1337 => "\x1b]1337;ReportCellSize=16.0;8.0;1.0\x1b\\".to_string(),
                            18 => format!("\x1b[8;{rows};{cols}t"),
                            _ => format!("\x1b[4;{};{}t", u32::from(rows) * 16, u32::from(cols) * 8),
                        };
                        replies.extend_from_slice(reply.as_bytes());
                    }
                    TermEvent::ColorChanged { target, color } => {
                        use emacs_vtermrs::osc_interceptor::ColorTarget;
                        let rgb = color.as_ref().map(|c| (c.r, c.g, c.b));
                        match target {
                            ColorTarget::Palette(idx) => {
                                self.palette.lock()[*idx as usize] = rgb;
                                self.row_hashes.clear_all();
                                self.binary_row_hashes.clear_all();
                                self.json_palette_dirty.store(true, Ordering::Release);
                                self.binary_palette_dirty.store(true, Ordering::Release);
                            }
                            ColorTarget::Foreground => {
                                *self.fg_color.lock() = rgb;
                                self.row_hashes.clear_all();
                                self.binary_row_hashes.clear_all();
                                self.json_palette_dirty.store(true, Ordering::Release);
                                self.binary_palette_dirty.store(true, Ordering::Release);
                            }
                            ColorTarget::Background => {
                                *self.bg_color.lock() = rgb;
                                self.row_hashes.clear_all();
                                self.binary_row_hashes.clear_all();
                                self.json_palette_dirty.store(true, Ordering::Release);
                                self.binary_palette_dirty.store(true, Ordering::Release);
                            }
                            ColorTarget::Cursor => {
                                *self.cursor_color.lock() = rgb;
                            }
                            ColorTarget::MouseForeground => {
                                *self.mouse_fg_color.lock() = rgb;
                            }
                            ColorTarget::MouseBackground => {
                                *self.mouse_bg_color.lock() = rgb;
                            }
                            ColorTarget::SelectionForeground => {
                                *self.selection_fg_color.lock() = rgb;
                            }
                            ColorTarget::SelectionBackground => {
                                *self.selection_bg_color.lock() = rgb;
                            }
                            ColorTarget::Bold => {
                                self.special_colors.lock()[0] = rgb;
                            }
                            ColorTarget::Underline => {
                                self.special_colors.lock()[1] = rgb;
                            }
                            ColorTarget::Blink => {
                                self.special_colors.lock()[2] = rgb;
                            }
                            ColorTarget::ReverseVideo => {
                                self.special_colors.lock()[3] = rgb;
                            }
                            ColorTarget::Italic => {
                                self.special_colors.lock()[4] = rgb;
                            }
                        }
                    }
                    TermEvent::ColorStackPush(overrides) => {
                        use emacs_vtermrs::osc_interceptor::ColorTarget;
                        let snap = ColorSnapshot {
                            fg: *self.fg_color.lock(),
                            bg: *self.bg_color.lock(),
                            cursor: *self.cursor_color.lock(),
                            mouse_fg: *self.mouse_fg_color.lock(),
                            mouse_bg: *self.mouse_bg_color.lock(),
                            selection_fg: *self.selection_fg_color.lock(),
                            selection_bg: *self.selection_bg_color.lock(),
                            special_colors: *self.special_colors.lock(),
                            palette: *self.palette.lock(),
                        };
                        {
                            let mut stack = self.color_stack.lock();
                            if stack.len() >= 16 {
                                stack.remove(0);
                            }
                            stack.push(snap);
                        }
                        for (target, color) in overrides {
                            let rgb = color.as_ref().map(|c| (c.r, c.g, c.b));
                            match target {
                                ColorTarget::Foreground => {
                                    *self.fg_color.lock() = rgb;
                                    self.row_hashes.clear_all();
                                    self.binary_row_hashes.clear_all();
                                    self.json_palette_dirty.store(true, Ordering::Release);
                                    self.binary_palette_dirty.store(true, Ordering::Release);
                                }
                                ColorTarget::Background => {
                                    *self.bg_color.lock() = rgb;
                                    self.row_hashes.clear_all();
                                    self.binary_row_hashes.clear_all();
                                    self.json_palette_dirty.store(true, Ordering::Release);
                                    self.binary_palette_dirty.store(true, Ordering::Release);
                                }
                                ColorTarget::Cursor => {
                                    *self.cursor_color.lock() = rgb;
                                }
                                ColorTarget::SelectionForeground => {
                                    *self.selection_fg_color.lock() = rgb;
                                }
                                ColorTarget::SelectionBackground => {
                                    *self.selection_bg_color.lock() = rgb;
                                }
                                ColorTarget::MouseForeground => {
                                    *self.mouse_fg_color.lock() = rgb;
                                }
                                ColorTarget::MouseBackground => {
                                    *self.mouse_bg_color.lock() = rgb;
                                }
                                ColorTarget::Bold => {
                                    self.special_colors.lock()[0] = rgb;
                                }
                                ColorTarget::Underline => {
                                    self.special_colors.lock()[1] = rgb;
                                }
                                ColorTarget::Blink => {
                                    self.special_colors.lock()[2] = rgb;
                                }
                                ColorTarget::ReverseVideo => {
                                    self.special_colors.lock()[3] = rgb;
                                }
                                ColorTarget::Italic => {
                                    self.special_colors.lock()[4] = rgb;
                                }
                                ColorTarget::Palette(idx) => {
                                    self.palette.lock()[*idx as usize] = rgb;
                                    self.row_hashes.clear_all();
                                    self.binary_row_hashes.clear_all();
                                    self.json_palette_dirty.store(true, Ordering::Release);
                                    self.binary_palette_dirty.store(true, Ordering::Release);
                                }
                            }
                        }
                    }
                    TermEvent::ColorStackPop(count) => {
                        let n = count.unwrap_or(1).max(1) as usize;
                        let mut popped = None;
                        {
                            let mut stack = self.color_stack.lock();
                            for _ in 0..n {
                                if let Some(s) = stack.pop() {
                                    popped = Some(s);
                                } else {
                                    break;
                                }
                            }
                        }
                        if let Some(snap) = popped {
                            *self.fg_color.lock() = snap.fg;
                            *self.bg_color.lock() = snap.bg;
                            *self.cursor_color.lock() = snap.cursor;
                            *self.mouse_fg_color.lock() = snap.mouse_fg;
                            *self.mouse_bg_color.lock() = snap.mouse_bg;
                            *self.selection_fg_color.lock() = snap.selection_fg;
                            *self.selection_bg_color.lock() = snap.selection_bg;
                            *self.special_colors.lock() = snap.special_colors;
                            *self.palette.lock() = snap.palette;
                            self.row_hashes.clear_all();
                            self.binary_row_hashes.clear_all();
                            self.json_palette_dirty.store(true, Ordering::Release);
                            self.binary_palette_dirty.store(true, Ordering::Release);
                        }
                    }
                    TermEvent::TitleChanged(title) | TermEvent::WindowTitleChanged(title) => {
                        *self.current_title.lock() = Some(title.clone());
                    }
                    TermEvent::DirectoryChanged(path)
                    | TermEvent::WorkingDirectoryChanged(path) => {
                        *self.current_directory.lock() = Some(path.clone());
                    }
                    TermEvent::ColorQuery(target) => {
                        let (code, color) = self.color_answer(target);
                        replies.extend_from_slice(format!("\x1b]{code};{color}\x1b\\").as_bytes());
                    }
                    TermEvent::KittyColorQuery(fields) => {
                        replies.extend_from_slice(b"\x1b]21");
                        for (text, target) in fields {
                            let color = target.as_ref().map(|target| self.color_answer(target).1);
                            let color = color.unwrap_or_default();
                            replies.extend_from_slice(format!(";{text}{color}").as_bytes());
                        }
                        replies.extend_from_slice(b"\x1b\\");
                    }
                    TermEvent::BadgeChanged(badge) => {
                        *self.badge.lock() = Some(badge.clone());
                    }
                    TermEvent::IconNameChanged(name) => {
                        *self.icon_name.lock() = Some(name.clone());
                    }
                    TermEvent::TerminalReply(reply) => {
                        replies.extend_from_slice(reply.as_bytes());
                    }
                    TermEvent::ScrollbackClear => {
                        if let Some(ref backend) = self.backend {
                            backend.write().clear_scrollback();
                        }
                    }
                    _ => {}
                }
            }
            // Allowlist ONLY lightweight protocol events actually forwarded by
            // map_serializable_events/map_binary_events and enforce a 1 MiB byte cap
            // so detached sessions never accumulate large image/file payloads (R12-H03).
            const MAX_PENDING_EVENT_BYTES: usize = 1024 * 1024;
            fn event_byte_size(ev: &TermEvent) -> usize {
                match ev {
                    TermEvent::Bell
                    | TermEvent::MouseModeChanged { .. }
                    | TermEvent::FocusEventsChanged(_)
                    | TermEvent::BracketedPasteChanged(_)
                    | TermEvent::ApplicationCursorKeysChanged(_)
                    | TermEvent::KittyKeyboardPush(_)
                    | TermEvent::KittyKeyboardPop(_)
                    | TermEvent::CursorShapeChanged(_)
                    | TermEvent::ClipboardQuery(_) => 32,
                    TermEvent::TitleChanged(s)
                    | TermEvent::WindowTitleChanged(s)
                    | TermEvent::DirectoryChanged(s)
                    | TermEvent::WorkingDirectoryChanged(s) => 32 + s.len(),
                    TermEvent::ClipboardSet { data, .. } => 64 + data.len(),
                    TermEvent::ProgramStatus(st) => {
                        64 + st.id.as_ref().map_or(0, |s| s.len())
                            + st.app.as_ref().map_or(0, |s| s.len())
                            + st.title.as_ref().map_or(0, |s| s.len())
                            + st.msg.as_ref().map_or(0, |s| s.len())
                    }
                    TermEvent::ImageUpdate(_) => 64,
                    TermEvent::Notification(n) => {
                        64 + n.body.len() + n.title.as_ref().map_or(0, |s| s.len())
                    }
                    TermEvent::EmacsShellCommand { command, args } => {
                        64 + command.len() + args.iter().map(|arg| 32 + arg.len()).sum::<usize>()
                    }
                    TermEvent::UserVarChanged { name, value } => 64 + name.len() + value.len(),
                    TermEvent::IconNameChanged(s) | TermEvent::BadgeChanged(s) => 32 + s.len(),
                    TermEvent::AttentionRequest(_)
                    | TermEvent::ColorChanged { .. }
                    | TermEvent::Progress(_)
                    | TermEvent::ShellIntegration(_) => 32,
                    _ => 0,
                }
            }
            let colors_changed = events.iter().any(|event| {
                matches!(event, TermEvent::ColorStackPop(_))
                    || matches!(
                        event,
                        TermEvent::ColorStackPush(overrides)
                            if overrides.iter().any(|(target, _)| screen_color_name(target).is_some())
                    )
            });
            let restored = colors_changed.then(|| self.color_events()).into_iter().flatten();
            // Nobody is there to follow a command or to look, and later it is too late.
            let watched = self.attached_clients.iter().any(|c| c.mode != ClientMode::Raw);
            let mut pending = self.pending_events.lock();
            for ev in events.into_iter().chain(restored) {
                let keep = matches!(
                    ev,
                    TermEvent::Bell
                        | TermEvent::TitleChanged(_)
                        | TermEvent::WindowTitleChanged(_)
                        | TermEvent::DirectoryChanged(_)
                        | TermEvent::ClipboardSet { .. }
                        | TermEvent::ClipboardQuery(_)
                        | TermEvent::MouseModeChanged { .. }
                        | TermEvent::ProgramStatus(_)
                        | TermEvent::FocusEventsChanged(_)
                        | TermEvent::BracketedPasteChanged(_)
                        | TermEvent::ApplicationCursorKeysChanged(_)
                        | TermEvent::KittyKeyboardPush(_)
                        | TermEvent::KittyKeyboardPop(_)
                        | TermEvent::CursorShapeChanged(_)
                        | TermEvent::WorkingDirectoryChanged(_)
                        | TermEvent::ImageUpdate(_)
                        | TermEvent::Notification(_)
                        | TermEvent::EmacsShellCommand { .. }
                        | TermEvent::UserVarChanged { .. }
                        | TermEvent::IconNameChanged(_)
                        | TermEvent::AttentionRequest(_)
                        | TermEvent::BadgeChanged(_)
                        | TermEvent::Progress(_)
                        | TermEvent::ShellIntegration(_)
                ) || matches!(&ev, TermEvent::ColorChanged { target, .. }
                    if screen_color_name(target).is_some());
                let missed = !watched
                    && matches!(
                        ev,
                        TermEvent::EmacsShellCommand { .. }
                            | TermEvent::AttentionRequest(_)
                            | TermEvent::ShellIntegration(_)
                    );
                if !keep || missed {
                    ev.cleanup_owned_temp_file();
                    continue;
                }
                // Coalesce older stateful events of the same kind so stateful
                // input/title/directory modes are never crowded out (R13-H03).
                match &ev {
                    TermEvent::Progress(_) => {
                        pending.retain(|e| !matches!(e, TermEvent::Progress(_)));
                    }
                    TermEvent::TitleChanged(_) | TermEvent::WindowTitleChanged(_) => {
                        pending.retain(|e| {
                            !matches!(
                                e,
                                TermEvent::TitleChanged(_) | TermEvent::WindowTitleChanged(_)
                            )
                        });
                    }
                    TermEvent::DirectoryChanged(_) | TermEvent::WorkingDirectoryChanged(_) => {
                        pending.retain(|e| {
                            !matches!(
                                e,
                                TermEvent::DirectoryChanged(_)
                                    | TermEvent::WorkingDirectoryChanged(_)
                            )
                        });
                    }
                    TermEvent::CursorShapeChanged(_) => {
                        pending.retain(|e| !matches!(e, TermEvent::CursorShapeChanged(_)));
                    }
                    TermEvent::FocusEventsChanged(_) => {
                        pending.retain(|e| !matches!(e, TermEvent::FocusEventsChanged(_)));
                    }
                    TermEvent::BracketedPasteChanged(_) => {
                        pending.retain(|e| !matches!(e, TermEvent::BracketedPasteChanged(_)));
                    }
                    TermEvent::ApplicationCursorKeysChanged(_) => {
                        pending.retain(|e| !matches!(e, TermEvent::ApplicationCursorKeysChanged(_)));
                    }
                    TermEvent::KittyKeyboardPush(_) | TermEvent::KittyKeyboardPop(_) => {
                        pending.retain(|e| {
                            !matches!(
                                e,
                                TermEvent::KittyKeyboardPush(_) | TermEvent::KittyKeyboardPop(_)
                            )
                        });
                    }
                    TermEvent::MouseModeChanged { mode, .. } => {
                        let m = *mode;
                        pending.retain(|e| !matches!(e, TermEvent::MouseModeChanged { mode: em, .. } if *em == m));
                    }
                    TermEvent::ColorChanged { target, .. } => {
                        let t = target.clone();
                        pending.retain(|e| !matches!(e, TermEvent::ColorChanged { target: et, .. } if *et == t));
                    }
                    TermEvent::IconNameChanged(_) => {
                        pending.retain(|e| !matches!(e, TermEvent::IconNameChanged(_)));
                    }
                    TermEvent::BadgeChanged(_) => {
                        pending.retain(|e| !matches!(e, TermEvent::BadgeChanged(_)));
                    }
                    _ => {}
                }
                pending.push(ev);
            }
            // Prefer evicting non-stateful/large events (Bell, ClipboardSet) before
            // ever touching stateful protocol transitions (R13-H03).
            let mut total_bytes: usize = pending.iter().map(event_byte_size).sum();
            while (pending.len() > MAX_PENDING_EVENTS || total_bytes > MAX_PENDING_EVENT_BYTES)
                && !pending.is_empty()
            {
                let evict_idx = pending
                    .iter()
                    .position(|e| {
                        matches!(e, TermEvent::ClipboardSet { .. } | TermEvent::Bell)
                    })
                    .unwrap_or(0);
                let removed = pending.remove(evict_idx);
                total_bytes = total_bytes.saturating_sub(event_byte_size(&removed));
            }
            limit_pending_images(&mut pending);
        }

        // Append backend replies (DA1/DA2/CPR) AFTER intercepted query replies
        // (OSC 10/11, Kitty ?u, XTVERSION, DECRQM, OSC 7501) so shells like
        // fish 4.x that use DA1 as a query-completion barrier never see DA1 first.
        replies.extend_from_slice(&backend_replies);

        Ok((replies, filtered))
    }

    fn get_frame(&self, force_full: bool) -> FrameData {
        self.get_frame_inner(force_full, true)
    }

    fn get_frame_snapshot(&self) -> FrameData {
        self.get_frame_inner(true, false)
    }

    fn color_overrides(&self) -> ColorOverrides {
        let palette = *self.palette.lock();
        let fg = *self.fg_color.lock();
        let bg = *self.bg_color.lock();
        let has_any = fg.is_some() || bg.is_some() || palette.iter().any(Option::is_some);
        ColorOverrides {
            palette,
            fg,
            bg,
            has_any,
        }
    }

    /// The prompts in LINES, with rows counted from the first of them.
    fn prompts_between(&self, lines: std::ops::Range<i64>) -> Vec<(u16, u16)> {
        let first = lines.start;
        let prompts = self.tracker.prompts.lock();
        prompts.between(lines).iter().map(|&(line, col)| ((line - first) as u16, col)).collect()
    }

    fn history_range(&self, alt_screen: bool) -> HistoryRange {
        let history = self.history.lock();
        (history.epoch, history.kept, history.first(), history.end, alt_screen)
    }

    /// The scrollback from line START up to END, or as much as fits in a message.
    fn get_history(&self, epoch: u64, asked: i64, end: i64) -> ServerMessage {
        const MAX_LINES: i64 = 1000;
        const MAX_BYTES: usize = 256 * 1024;
        /// About the size of a run in a message, without its text.
        const RUN_BYTES: usize = 100;
        let screen_is_wide = self
            .backend
            .as_ref()
            .is_some_and(|backend| backend.read().get_screen_cell(0, 0).width > 1);
        let (start, mut lines, count) = {
            let history = self.history.lock();
            let start = asked.max(history.first());
            let end = end.min(history.end).min(start.saturating_add(MAX_LINES));
            if epoch != history.epoch || start >= end {
                (start, Vec::new(), 0)
            } else {
                let skip = (start - history.first()) as usize;
                let count = (end - start) as usize;
                // The end of a line depends on the next one.
                (start, history.lines.get_oldest_range(skip, count + 1), count)
            }
        };
        let is_wide = |line: &ScrollbackLine| line.cells.first().is_some_and(|c| c.width > 1);
        let mut wraps: Vec<Wrap> = lines
            .iter()
            .take(count)
            .enumerate()
            .filter(|(_, line)| line.wrapped)
            .map(|(i, line)| {
                let next_is_wide = lines.get(i + 1).map_or(screen_is_wide, is_wide);
                (i as u16, wrapped_end(&line.cells, next_is_wide).1)
            })
            .collect();
        lines.truncate(count);
        let colors = self.color_overrides();
        let mut bytes = 0;
        let rows: Vec<_> = lines
            .into_iter()
            .map(|line| {
                cell_runs_without_end(line.cells.into_iter().map(|c| colors.apply(c).into()))
            })
            .take_while(|row| {
                let more = bytes < MAX_BYTES;
                bytes += row.iter().map(|run| run.char.len() + RUN_BYTES).sum::<usize>();
                more
            })
            .collect();
        let links = self.tracker.links_between(start..start.saturating_add(rows.len() as i64));
        wraps.retain(|(row, _)| usize::from(*row) < rows.len());
        let prompts = self.prompts_between(start..start.saturating_add(rows.len() as i64));
        ServerMessage::History { epoch, asked, start, rows, links, wraps, prompts }
    }

    fn get_frame_inner(&self, force_full: bool, update_hashes: bool) -> FrameData {
        let Some(ref backend_arc) = self.backend else {
            let mut frame = self.final_frame.clone().unwrap_or(FrameData {
                rows: Vec::new(),
                cursor_row: 0,
                cursor_col: 0,
                cursor_visible: false,
                title: None,
                directory: None,
                num_rows: self.rows,
                num_cols: self.cols,
                is_full_frame: true,
                links: None,
                images: None,
                history: None,
                wraps: Vec::new(),
                prompts: Vec::new(),
            });
            frame.history = frame.history.map(|(.., alt_screen)| self.history_range(alt_screen));
            let history_first = frame.history.map_or(0, |(_, _, first, _, _)| first);
            if let Some((_, _, ref mut places)) = frame.images {
                *places = self.tracker.screen_images(history_first);
            }
            return frame;
        };
        let backend = backend_arc.read();
        let cursor = backend.get_cursor();
        let alt_screen = backend.is_alt_screen();
        let scrolled = self
            .event_channel
            .as_ref()
            .map_or(0, |channel| channel.sender().scrolled_lines());
        // Links of the main screen wait while the alternate one is shown.
        let links = if alt_screen {
            self.tracker.alt_screen_links(&**backend)
        } else {
            self.tracker.links_between(scrolled..i64::MAX)
        };
        if !links.is_empty() {
            self.links_shown.store(true, Ordering::Release);
        }

        let palette_dirty = if update_hashes {
            self.json_palette_dirty.swap(false, Ordering::AcqRel)
        } else {
            self.json_palette_dirty.load(Ordering::Acquire)
        };
        let (scan_start, scan_end) = if force_full || palette_dirty {
            (0u16, self.rows)
        } else {
            let dmg = backend.get_damage();
            if dmg.is_full_redraw {
                (0u16, self.rows)
            } else {
                let s = dmg.start_row.min(self.rows);
                let e = dmg.end_row.min(self.rows);
                (s, e)
            }
        };

        let mut changed_rows = Vec::with_capacity(scan_end.saturating_sub(scan_start) as usize);

        if scan_start < scan_end {
            let colors = self.color_overrides();
            let rows_batch = backend.get_screen_rows_batch(scan_start, scan_end);
            for (idx, row_cells) in rows_batch.into_iter().enumerate() {
                let row_idx = scan_start + idx as u16;
                let cells: Vec<SerializableCell> = row_cells
                    .into_iter()
                    .map(|c| colors.apply(c).into())
                    .collect();

                let new_hash = hash_row(&cells);
                let old_hash = self.row_hashes.get(row_idx as usize);

                if force_full || new_hash != old_hash {
                    if update_hashes {
                        self.row_hashes.set(row_idx as usize, new_hash);
                    }
                    changed_rows.push(RowData {
                        index: row_idx,
                        hash: new_hash,
                        cells: cell_runs(cells.into_iter()),
                    });
                }
            }
        }

        let cursor_visible = self.interceptor.lock().cursor_visible();
        let tracks_images = self.interceptor.lock().tracks_images();
        let history_range = self.history_range(alt_screen);
        let history_first = history_range.2;

        FrameData {
            rows: changed_rows,
            cursor_row: cursor.row,
            cursor_col: cursor.col,
            cursor_visible,
            title: self
                .current_title
                .lock()
                .clone()
                .or_else(|| backend.get_title()),
            directory: self
                .current_directory
                .lock()
                .clone()
                .or_else(|| backend.get_directory()),
            num_rows: self.rows,
            num_cols: self.cols,
            is_full_frame: force_full,
            links: self.links_shown.load(Ordering::Acquire).then_some(links),
            images: tracks_images
                .then(|| (scrolled, alt_screen, self.tracker.screen_images(history_first))),
            history: Some(history_range),
            prompts: if alt_screen {
                Vec::new()
            } else {
                self.prompts_between(scrolled..i64::MAX)
            },
            wraps: (0..self.rows.saturating_sub(1))
                .filter(|row| backend.is_row_wrapped(*row))
                .filter_map(|row| {
                    let next_is_wide = backend.get_screen_cell(row + 1, 0).width > 1;
                    let (written, spaces) = wrapped_end(&backend.get_screen_line(row), next_is_wide);
                    // Otherwise the flag is left over from earlier text.
                    written.then_some((row, spaces))
                })
                .collect(),
        }
    }

    /// Events that give the colors of the screen to a client.
    fn color_events(&self) -> impl Iterator<Item = TermEvent> {
        use emacs_vtermrs::osc_interceptor::{ColorSpec, ColorTarget};
        [
            (ColorTarget::Foreground, *self.fg_color.lock()),
            (ColorTarget::Background, *self.bg_color.lock()),
            (ColorTarget::Cursor, *self.cursor_color.lock()),
        ]
        .into_iter()
        .map(|(target, color)| TermEvent::ColorChanged {
            target,
            color: color.map(|(r, g, b)| ColorSpec { r, g, b }),
        })
    }

    /// Events that give the state of the terminal to a client that did not see
    /// it change.
    fn state_events(&self) -> Vec<TermEvent> {
        let mut events = self.interceptor.lock().snapshot_full_protocol_events();
        events.extend(self.color_events());
        events.extend(self.badge.lock().clone().map(TermEvent::BadgeChanged));
        events.extend(self.icon_name.lock().clone().map(TermEvent::IconNameChanged));
        events
    }

    /// Events that show the images of the screen to a client that attaches.
    fn image_events(&self) -> Vec<TermEvent> {
        let first_line = self.history.lock().first();
        self.tracker.all_image_updates(first_line)
    }

    /// Clear scrollback on the backend, server history, wrap metadata, and tracker.
    fn clear_scrollback(&self) {
        if let Some(ref backend) = self.backend {
            backend.write().clear_scrollback();
        }
        let scrolled = {
            let mut history = self.history.lock();
            let scrolled = self
                .event_channel
                .as_ref()
                .map(|channel| {
                    let sender = channel.sender();
                    sender.clear_wrapped_lines();
                    sender.scrolled_lines()
                })
                .unwrap_or(history.end);
            history.lines.clear();
            history.end = scrolled;
            scrolled
        };
        self.tracker.forget_before(scrolled);
        // Preserve current visible screen replay & row hashes; append CSI 3 J
        // to raw replay buffer so raw reattach clears scrollback without wiping screen.
        self.push_raw_replay(b"\x1b[3J");
    }

    fn drain_raw_events(&self) -> Vec<TermEvent> {
        let mut events = self.pending_events.lock();
        events.drain(..).collect()
    }

    fn map_serializable_events(raw: &[TermEvent]) -> Vec<SerializableTermEvent> {
        raw.iter()
            .filter_map(|e| match e {
                TermEvent::Bell => Some(SerializableTermEvent::Bell),
                TermEvent::TitleChanged(title) | TermEvent::WindowTitleChanged(title) => {
                    Some(SerializableTermEvent::TitleChanged {
                        title: title.clone(),
                    })
                }
                TermEvent::DirectoryChanged(path) | TermEvent::WorkingDirectoryChanged(path) => {
                    Some(SerializableTermEvent::DirectoryChanged { path: path.clone() })
                }
                TermEvent::ClipboardSet { selection, data } => {
                    Some(SerializableTermEvent::ClipboardSet {
                        selection: Some(clipboard_selection_code(selection)),
                        data: data.clone(),
                    })
                }
                TermEvent::ClipboardQuery(selection) => {
                    Some(SerializableTermEvent::ClipboardQuery {
                        selection: clipboard_selection_code(selection),
                    })
                }
                TermEvent::MouseModeChanged { mode, enabled } => {
                    Some(SerializableTermEvent::MouseModeChanged {
                        mode: *mode,
                        enabled: *enabled,
                    })
                }
                TermEvent::ProgramStatus(st) => Some(SerializableTermEvent::ProgramStatus {
                    state: st.state.as_str().to_string(),
                    kind: st.kind.map(|k| k.as_str().to_string()),
                    progress: st.progress,
                    id: st.id.clone(),
                    app: st.app.clone(),
                    title: st.title.clone(),
                    msg: st.msg.clone(),
                }),
                TermEvent::FocusEventsChanged(enabled) => {
                    Some(SerializableTermEvent::FocusEventsChanged { enabled: *enabled })
                }
                TermEvent::BracketedPasteChanged(enabled) => {
                    Some(SerializableTermEvent::BracketedPasteChanged { enabled: *enabled })
                }
                TermEvent::ApplicationCursorKeysChanged(enabled) => {
                    Some(SerializableTermEvent::ApplicationCursorKeysChanged { enabled: *enabled })
                }
                TermEvent::KittyKeyboardPush(flags) | TermEvent::KittyKeyboardPop(flags) => {
                    Some(SerializableTermEvent::KittyKeyboardFlagsChanged {
                        flags: flags.to_bits() as u32,
                    })
                }
                TermEvent::CursorShapeChanged(shape) => {
                    let shape_str = match shape {
                        emacs_vtermrs::event::CursorShape::Default => "default",
                        emacs_vtermrs::event::CursorShape::Block => "block",
                        emacs_vtermrs::event::CursorShape::Underline => "underline",
                        emacs_vtermrs::event::CursorShape::Bar => "bar",
                    };
                    Some(SerializableTermEvent::CursorShapeChanged {
                        shape: shape_str.to_string(),
                    })
                }
                TermEvent::Notification(notification) => Some(SerializableTermEvent::Notification {
                    title: notification.title.clone().unwrap_or_default(),
                    body: notification.body.clone(),
                }),
                TermEvent::EmacsShellCommand { command, args } => {
                    Some(SerializableTermEvent::EmacsShellCommand {
                        command: command.clone(),
                        args: args.clone(),
                    })
                }
                TermEvent::UserVarChanged { name, value } => {
                    Some(SerializableTermEvent::UserVarChanged {
                        name: name.clone(),
                        value: value.clone(),
                    })
                }
                TermEvent::IconNameChanged(name) => {
                    Some(SerializableTermEvent::IconNameChanged { name: name.clone() })
                }
                TermEvent::AttentionRequest(urgent) => {
                    Some(SerializableTermEvent::AttentionRequest { urgent: *urgent })
                }
                TermEvent::Progress(state) => {
                    let (state, percent) = state.describe();
                    Some(SerializableTermEvent::Progress { state: state.into(), percent })
                }
                TermEvent::ShellIntegration(mark) => {
                    let (mark, exit_code) = mark.describe();
                    Some(SerializableTermEvent::ShellIntegration { mark: mark.into(), exit_code })
                }
                TermEvent::BadgeChanged(badge) => {
                    Some(SerializableTermEvent::BadgeChanged { badge: badge.clone() })
                }
                TermEvent::ColorChanged { target, color } => {
                    screen_color_name(target).map(|target| SerializableTermEvent::ColorChanged {
                        target: target.to_string(),
                        color: color
                            .as_ref()
                            .map(|c| format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b))
                            .unwrap_or_default(),
                    })
                }
                TermEvent::ImageUpdate(update) => {
                    Some(SerializableTermEvent::Image((**update).clone()))
                }
                _ => None,
            })
            .collect()
    }

    fn map_binary_events(raw: &[TermEvent]) -> Vec<BinaryTermEvent> {
        raw.iter()
            .filter_map(|e| match e {
                TermEvent::Bell => Some(BinaryTermEvent::Bell),
                TermEvent::TitleChanged(title) | TermEvent::WindowTitleChanged(title) => {
                    Some(BinaryTermEvent::TitleChanged(title.clone()))
                }
                TermEvent::DirectoryChanged(path) | TermEvent::WorkingDirectoryChanged(path) => {
                    Some(BinaryTermEvent::DirectoryChanged(path.clone()))
                }
                TermEvent::ClipboardSet { selection, data } => {
                    Some(BinaryTermEvent::ClipboardSet {
                        selection: clipboard_selection_code(selection),
                        data: data.clone(),
                    })
                }
                TermEvent::ClipboardQuery(selection) => {
                    Some(BinaryTermEvent::ClipboardQuery {
                        selection: clipboard_selection_code(selection),
                    })
                }
                TermEvent::MouseModeChanged { mode, enabled } => {
                    Some(BinaryTermEvent::MouseModeChanged {
                        mode: *mode,
                        enabled: *enabled,
                    })
                }
                TermEvent::ProgramStatus(st) => Some(BinaryTermEvent::ProgramStatus {
                    state: st.state.as_str().to_string(),
                    kind: st.kind.map(|k| k.as_str().to_string()),
                    progress: st.progress,
                    id: st.id.clone(),
                    app: st.app.clone(),
                    title: st.title.clone(),
                    msg: st.msg.clone(),
                }),
                TermEvent::FocusEventsChanged(enabled) => {
                    Some(BinaryTermEvent::FocusEventsChanged(*enabled))
                }
                TermEvent::BracketedPasteChanged(enabled) => {
                    Some(BinaryTermEvent::BracketedPasteChanged(*enabled))
                }
                TermEvent::ApplicationCursorKeysChanged(enabled) => {
                    Some(BinaryTermEvent::ApplicationCursorKeysChanged(*enabled))
                }
                TermEvent::KittyKeyboardPush(flags) | TermEvent::KittyKeyboardPop(flags) => {
                    Some(BinaryTermEvent::KittyKeyboardFlagsChanged(
                        flags.to_bits() as u32,
                    ))
                }
                TermEvent::CursorShapeChanged(shape) => {
                    let shape_str = match shape {
                        emacs_vtermrs::event::CursorShape::Default => "default",
                        emacs_vtermrs::event::CursorShape::Block => "block",
                        emacs_vtermrs::event::CursorShape::Underline => "underline",
                        emacs_vtermrs::event::CursorShape::Bar => "bar",
                    };
                    Some(BinaryTermEvent::CursorShapeChanged(shape_str.to_string()))
                }
                _ => None,
            })
            .collect()
    }

    fn get_binary_frame(&self, force_full: bool) -> BinaryFrameData {
        let raw = self.drain_raw_events();
        self.get_binary_frame_inner(force_full, Self::map_binary_events(&raw), true)
    }

    fn get_binary_frame_snapshot(&self, events: Vec<BinaryTermEvent>) -> BinaryFrameData {
        self.get_binary_frame_inner(true, events, false)
    }

    fn get_binary_frame_with_events(
        &self,
        force_full: bool,
        events: Vec<BinaryTermEvent>,
    ) -> BinaryFrameData {
        self.get_binary_frame_inner(force_full, events, true)
    }

    fn get_binary_frame_inner(
        &self,
        force_full: bool,
        events: Vec<BinaryTermEvent>,
        update_hashes: bool,
    ) -> BinaryFrameData {
        let Some(ref backend_arc) = self.backend else {
            let mut frame = self.final_binary_frame.clone().unwrap_or(BinaryFrameData {
                rows: Vec::new(),
                cursor_row: 0,
                cursor_col: 0,
                cursor_visible: false,
                title: None,
                directory: None,
                num_rows: self.rows,
                num_cols: self.cols,
                is_full_frame: true,
                events: Vec::new(),
            });
            frame.events = events;
            return frame;
        };
        let backend = backend_arc.read();
        let cursor = backend.get_cursor();

        let palette_dirty = if update_hashes {
            self.binary_palette_dirty.swap(false, Ordering::AcqRel)
        } else {
            self.binary_palette_dirty.load(Ordering::Acquire)
        };
        let (scan_start, scan_end) = if force_full || palette_dirty {
            (0u16, self.rows)
        } else {
            let dmg = backend.get_damage();
            if dmg.is_full_redraw {
                (0u16, self.rows)
            } else {
                let s = dmg.start_row.min(self.rows);
                let e = dmg.end_row.min(self.rows);
                (s, e)
            }
        };

        let mut changed_rows = Vec::with_capacity(scan_end.saturating_sub(scan_start) as usize);

        if scan_start < scan_end {
            let colors = self.color_overrides();
            let rows_batch = backend.get_screen_rows_batch(scan_start, scan_end);
            for (idx, row_cells) in rows_batch.into_iter().enumerate() {
                let row_idx = scan_start + idx as u16;
                let cells: Vec<BinaryCell> = row_cells
                    .into_iter()
                    .map(|c| colors.apply(c).into())
                    .collect();

                let new_hash = hash_binary_row(&cells);
                let old_hash = self.binary_row_hashes.get(row_idx as usize);

                if force_full || new_hash != old_hash {
                    if update_hashes {
                        self.binary_row_hashes.set(row_idx as usize, new_hash);
                    }
                    changed_rows.push(BinaryRowData {
                        index: row_idx,
                        hash: new_hash,
                        cells,
                    });
                }
            }
        }

        let cursor_visible = self.interceptor.lock().cursor_visible();

        BinaryFrameData {
            rows: changed_rows,
            cursor_row: cursor.row,
            cursor_col: cursor.col,
            cursor_visible,
            title: self
                .current_title
                .lock()
                .clone()
                .or_else(|| backend.get_title()),
            directory: self
                .current_directory
                .lock()
                .clone()
                .or_else(|| backend.get_directory()),
            num_rows: self.rows,
            num_cols: self.cols,
            is_full_frame: force_full,
            events,
        }
    }

    fn release_finished_resources(&mut self) {
        if let Some(writer) = self.log_writer.take() {
            let _ = writer.lock().flush();
        }
        if let Some(mut child) = self.child.take() {
            // Reap in background if not yet exited so we never leave zombies (S-02)
            if child.try_wait().ok().flatten().is_none() {
                let _ = thread::Builder::new()
                    .name("vtermrs-reaper".to_string())
                    .spawn(move || {
                        let _ = child.wait();
                    });
            }
        }
        // Snapshot final visible screen before releasing backend & event channel
        // so retained finished detached sessions do not hold 65K-slot channels or
        // internal backend scrollback buffers in memory (R14-H01).
        if self.backend.is_some() {
            if self.final_frame.is_none() {
                self.final_frame = Some(self.get_frame_snapshot());
            }
            if self.final_binary_frame.is_none() {
                self.final_binary_frame = Some(self.get_binary_frame_snapshot(Vec::new()));
            }
        }
        self.backend = None;
        self.event_channel = None;
        {
            let mut interceptor = self.interceptor.lock();
            interceptor.clear_event_sender();
            interceptor.clear_transient_resources();
        }
        self.pty_master = None;
        self.pty_writer = None;
        self.pty_reply_tx = None;
        self.pty_query_reply_tx = None;
        self.shutdown_wake_tx = None;
        self.writer_wake_tx = None;
        self.child_killer = None;
        self.history.lock().lines.compress_all();
        self.row_hashes.clear_all();
        self.binary_row_hashes.clear_all();
        let mut pending = self.pending_events.lock();
        pending.clear();
        pending.shrink_to_fit();
    }

    fn to_info(&mut self) -> SessionInfo {
        // Report session alive until PTY EOF + final log/frame flush complete
        // so detached polling never declares completion before final logs flush (R13-H01).
        let alive = !self.output_finished;
        SessionInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            shell: self.shell.clone(),
            cwd: self.cwd.clone(),
            created: self.created.to_rfc3339(),
            last_attached: self.last_attached.map(|t| t.to_rfc3339()),
            attached_clients: self.attached_clients.len(),
            alive,
            command: self.command.clone(),
            exit_code: if self.output_finished {
                self.exit_code
            } else {
                None
            },
            started_at: self.created.timestamp(),
            ended_at: if self.output_finished {
                self.ended_at.map(|t| t.timestamp())
            } else {
                None
            },
            log_file: self
                .log_file
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            log_write_failed: self.log_write_failed.load(Ordering::Acquire),
        }
    }
}

fn read_session_log_file(path: &std::path::Path, max_bytes: Option<usize>) -> Result<(String, bool)> {
    const DEFAULT_MAX_BYTES: usize = 2 * 1024 * 1024;
    const HARD_MAX_BYTES: usize = 16 * 1024 * 1024;
    let limit = max_bytes.unwrap_or(DEFAULT_MAX_BYTES).clamp(1, HARD_MAX_BYTES);

    let mut file = std::fs::File::open(path)
        .with_context(|| format!("Failed to open session log file {:?}", path))?;
    let total_len_u64 = file.metadata()?.len();
    let limit_u64 = limit as u64;
    let (truncated, buf) = if total_len_u64 > limit_u64 {
        use std::io::Seek;
        let offset = total_len_u64 - limit_u64;
        file.seek(std::io::SeekFrom::Start(offset))?;
        let mut buf = Vec::with_capacity(limit);
        file.take(limit_u64).read_to_end(&mut buf)?;
        // Advance past up to 3 leading UTF-8 continuation bytes (0b10xxxxxx)
        // when the tail cut lands mid-character.
        let mut skip = 0usize;
        while skip < buf.len() && skip < 3 && (buf[skip] & 0xC0) == 0x80 {
            skip += 1;
        }
        if skip > 0 {
            buf.drain(..skip);
        }
        (true, buf)
    } else {
        let mut buf = Vec::with_capacity((total_len_u64 as usize).min(limit));
        std::io::Read::take(&file, limit_u64.saturating_add(1)).read_to_end(&mut buf)?;
        if buf.len() > limit {
            let drain_len = buf.len() - limit;
            buf.drain(..drain_len);
            let mut skip = 0usize;
            while skip < buf.len() && skip < 3 && (buf[skip] & 0xC0) == 0x80 {
                skip += 1;
            }
            if skip > 0 {
                buf.drain(..skip);
            }
            (true, buf)
        } else {
            (false, buf)
        }
    };

    Ok((String::from_utf8_lossy(&buf).into_owned(), truncated))
}

type Sessions = Arc<parking_lot::RwLock<HashMap<String, Session>>>;

struct Server {
    sessions: Sessions,
    reserved_names: Arc<parking_lot::Mutex<std::collections::HashSet<String>>>,
    socket_path: PathBuf,
    next_id: Arc<AtomicU64>,
    default_backend: BackendType,
}

/// RAII guard that releases a reserved session name when dropped (R11-H08).
struct NameReservation {
    reserved_names: Arc<parking_lot::Mutex<std::collections::HashSet<String>>>,
    name: String,
}

impl Drop for NameReservation {
    fn drop(&mut self) {
        self.reserved_names.lock().remove(&self.name);
    }
}

impl Server {
    fn new(socket_path: PathBuf, default_backend: BackendType) -> Self {
        Self {
            sessions: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            reserved_names: Arc::new(parking_lot::Mutex::new(std::collections::HashSet::new())),
            socket_path,
            next_id: Arc::new(AtomicU64::new(0)),
            default_backend,
        }
    }

    fn generate_id(&self) -> String {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        format!("{}-{}-{}", std::process::id(), chrono::Utc::now().timestamp(), id)
    }

    fn start_pty_reader(&self, session_id: String) {
        let (pty_handle, wake_rx, shutdown_flag, log_writer, reaping_flag, sync_flush_flag, publish_lock) = {
            let mut sessions_lock = self.sessions.write();
            let Some(session) = sessions_lock.get_mut(&session_id) else {
                return;
            };
            let Some(ref pty_master) = session.pty_master else {
                return;
            };
            let master = pty_master.lock().unwrap_or_else(|e| e.into_inner());
            #[cfg(unix)]
            let (pty_handle, wake_rx) = {
                use std::os::unix::io::FromRawFd;
                let Some(raw_fd) = master.as_raw_fd() else {
                    return;
                };
                let dup_fd = unsafe { libc::fcntl(raw_fd, libc::F_DUPFD_CLOEXEC, 0) };
                if dup_fd < 0 {
                    return;
                }
                let mut pipe_fds = [0i32; 2];
                if unsafe { libc::pipe(pipe_fds.as_mut_ptr()) } != 0 {
                    unsafe { libc::close(dup_fd) };
                    return;
                }
                unsafe {
                    libc::fcntl(pipe_fds[0], libc::F_SETFD, libc::FD_CLOEXEC);
                    libc::fcntl(pipe_fds[1], libc::F_SETFD, libc::FD_CLOEXEC);
                }
                let pty_file = unsafe { std::fs::File::from_raw_fd(dup_fd) };
                let wake_rx = unsafe { std::fs::File::from_raw_fd(pipe_fds[0]) };
                let wake_tx = unsafe { std::fs::File::from_raw_fd(pipe_fds[1]) };
                session.shutdown_wake_tx = Some(wake_tx);
                (pty_file, Some(wake_rx))
            };
            #[cfg(windows)]
            let (pty_handle, wake_rx) = {
                let Ok(reader) = master.try_clone_reader() else {
                    return;
                };
                (reader, None)
            };
            (
                pty_handle,
                wake_rx,
                Arc::clone(&session.shutdown),
                session.log_writer.clone(),
                Arc::clone(&session.reaping),
                Arc::clone(&session.sync_flush_scheduled),
                Arc::clone(&session.frame_publish_lock),
            )
        };
        self.spawn_pty_reader_thread(
            session_id,
            pty_handle,
            wake_rx,
            shutdown_flag,
            log_writer,
            reaping_flag,
            sync_flush_flag,
            publish_lock,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_pty_reader_thread(
        &self,
        session_id: String,
        pty_reader: PtyReaderHandle,
        shutdown_wake_rx: Option<std::fs::File>,
        shutdown_flag: Arc<AtomicBool>,
        log_writer: Option<Arc<parking_lot::Mutex<std::fs::File>>>,
        reaping_flag: Arc<AtomicBool>,
        sync_flush_flag: Arc<AtomicBool>,
        publish_lock: Arc<parking_lot::Mutex<()>>,
    ) -> Result<()> {
        let sessions = Arc::clone(&self.sessions);
        #[cfg(windows)]
        let win_waiter_sessions = Arc::clone(&sessions);
        #[cfg(windows)]
        let win_waiter_session_id = session_id.clone();

        thread::Builder::new()
            .name(format!("vtermrs-pty-reader-{}", session_id))
            .spawn(move || {
            let mut pty_reader = pty_reader;
            let _wake_rx = shutdown_wake_rx;
            let mut buf = [0u8; 8192];
            let mut coalesce_buf = Vec::with_capacity(32768);
            let mut last_frame_time = std::time::Instant::now();

            loop {
                if shutdown_flag.load(Ordering::Acquire) {
                    if let Some(ref writer) = log_writer {
                        let _ = writer.lock().flush();
                    }
                    break;
                }

                #[cfg(unix)]
                {
                    use std::os::unix::io::AsRawFd;
                    let pty_fd = pty_reader.as_raw_fd();
                    if let Some(ref wake_file) = _wake_rx {
                        let wake_fd = wake_file.as_raw_fd();
                        // Poll PTY master FD alongside the shutdown wake pipe so Kill
                        // wakes and reaps this reader thread immediately even if a
                        // descendant process still holds the PTY slave open (R24-H01).
                        let mut poll_fds = [
                            libc::pollfd {
                                fd: pty_fd,
                                events: libc::POLLIN,
                                revents: 0,
                            },
                            libc::pollfd {
                                fd: wake_fd,
                                events: libc::POLLIN,
                                revents: 0,
                            },
                        ];
                        let rc = unsafe { libc::poll(poll_fds.as_mut_ptr(), 2, 200) };
                        if rc < 0 {
                            let err = std::io::Error::last_os_error();
                            if err.kind() == std::io::ErrorKind::Interrupted {
                                continue;
                            }
                            break;
                        }
                        if shutdown_flag.load(Ordering::Acquire) || poll_fds[1].revents != 0 {
                            if let Some(ref writer) = log_writer {
                                let _ = writer.lock().flush();
                            }
                            break;
                        }
                        if rc == 0 || poll_fds[0].revents == 0 {
                            continue;
                        }
                    }
                }

                match pty_reader.read(&mut buf) {
                    Ok(0) => {
                        if let Some(ref writer) = log_writer {
                            let _ = writer.lock().flush();
                        }
                        // Flush final frame (ignoring sync_output) BEFORE SessionExit,
                        // serialized under publish_lock so it cannot race with Detach/Attach (R15-H02).
                        {
                            let _publish_guard = publish_lock.lock();
                            publish_final_frame(&sessions, &session_id);
                        }
                        // Mark reaping=true before taking child so is_alive() does not
                        // falsely report dead with exit_code=None during lock-free wait (H-04).
                        reaping_flag.store(true, Ordering::Release);
                        let (mut child_opt, existing_code) = {
                            let mut sessions_lock = sessions.write();
                            if let Some(s) = sessions_lock.get_mut(&session_id) {
                                (s.child.take(), s.exit_code)
                            } else {
                                (None, None)
                            }
                        };
                        let mut exit_code = existing_code;
                        if exit_code.is_none() {
                            if let Some(ref mut child) = child_opt {
                                for attempt in 0..15 {
                                    match child.try_wait() {
                                        Ok(Some(status)) => {
                                            exit_code = Some(exit_code_of(&status));
                                            child_opt = None;
                                            break;
                                        }
                                        Ok(None) if attempt + 1 < 15 => {
                                            thread::sleep(Duration::from_millis(10));
                                        }
                                        _ => break,
                                    }
                                }
                            }
                        }
                        if let Some(mut remaining_child) = child_opt {
                            let sessions_reap = Arc::clone(&sessions);
                            let sid_reap = session_id.clone();
                            let reap_flag_bg = Arc::clone(&reaping_flag);
                            let _ = thread::Builder::new()
                                .name("vtermrs-reaper".to_string())
                                .spawn(move || {
                                    let bg_code = remaining_child
                                        .wait()
                                        .ok()
                                        .map(|st| exit_code_of(&st));
                                    // Serialize exit transition + SessionExit broadcast with Attach (H-02)
                                    let pub_lock_opt = {
                                        let sl = sessions_reap.read();
                                        sl.get(&sid_reap).map(|s| Arc::clone(&s.frame_publish_lock))
                                    };
                                    let _publish_guard = pub_lock_opt.as_ref().map(|l| l.lock());
                                    {
                                        let mut sl = sessions_reap.write();
                                        if let Some(s) = sl.get_mut(&sid_reap) {
                                            if s.exit_code.is_none() {
                                                s.exit_code = bg_code;
                                            }
                                            if s.ended_at.is_none() {
                                                s.ended_at = Some(chrono::Utc::now());
                                            }
                                            s.output_finished = true;
                                            s.release_finished_resources();
                                        }
                                    }
                                    reap_flag_bg.store(false, Ordering::Release);
                                    broadcast_to_session(
                                        &sessions_reap,
                                        &sid_reap,
                                        &ServerMessage::SessionExit {
                                            session_id: sid_reap.clone(),
                                            exit_code: bg_code,
                                        },
                                        None,
                                    );
                                    drop(_publish_guard);
                                    cleanup_dead_sessions_map(&sessions_reap);
                                });
                            break;
                        }
                        {
                            // Serialize exit transition + SessionExit broadcast with Attach (H-02)
                            let pub_lock_opt = {
                                let sl = sessions.read();
                                sl.get(&session_id).map(|s| Arc::clone(&s.frame_publish_lock))
                            };
                            let _publish_guard = pub_lock_opt.as_ref().map(|l| l.lock());
                            {
                                let mut sessions_lock = sessions.write();
                                if let Some(s) = sessions_lock.get_mut(&session_id) {
                                    if s.exit_code.is_none() {
                                        s.exit_code = exit_code;
                                    }
                                    if s.ended_at.is_none() {
                                        s.ended_at = Some(chrono::Utc::now());
                                    }
                                    s.output_finished = true;
                                    s.release_finished_resources();
                                }
                            }
                            reaping_flag.store(false, Ordering::Release);
                            broadcast_to_session(
                                &sessions,
                                &session_id,
                                &ServerMessage::SessionExit {
                                    session_id: session_id.clone(),
                                    exit_code,
                                },
                                None,
                            );
                        }
                        cleanup_dead_sessions_map(&sessions);
                        break;
                    }
                    Ok(n) => {
                        let unlogged = coalesce_buf.len();
                        coalesce_buf.extend_from_slice(&buf[..n]);
                        #[cfg(unix)]
                        read_until_frame_due(
                            &mut pty_reader,
                            &mut coalesce_buf,
                            frame_due(last_frame_time, std::time::Instant::now()),
                        );
                        if let Some(ref writer) = log_writer {
                            let data = &coalesce_buf[unlogged..];
                            let mut guard = writer.lock();
                            if let Err(e) = guard.write_all(data).and_then(|_| guard.flush()) {
                                let sessions_lock = sessions.read();
                                if let Some(s) = sessions_lock.get(&session_id) {
                                    if !s.log_write_failed.swap(true, Ordering::AcqRel) {
                                        eprintln!(
                                            "[vtermrs] Detached log write failed for session {}: {}",
                                            session_id, e
                                        );
                                    }
                                }
                            }
                        }

                        // Always emit a frame on each PTY read return so the final frame
                        // (e.g., shell prompt after command output) is never dropped before
                        // blocking on the next pty_reader.read().
                        // Serialize frame generation + raw_replay_buf update + broadcast with
                        // handle_attach and sync-flush watchdog so newly attached Raw CLI clients
                        // never receive duplicate replay + live output.
                        let _publish_guard = publish_lock.lock();

                        let (raw_msg, frame_msg, binary_frame, replies, pty_reply_tx_opt) = {
                            let sessions_lock = sessions.read();
                            if let Some(session) = sessions_lock.get(&session_id) {
                                let (replies, filtered_raw) =
                                    match session.process_pty_output(&coalesce_buf) {
                                        Ok(pair) => pair,
                                        Err(e) => {
                                            eprintln!("[vtermrs] Error processing PTY output: {}", e);
                                            (Vec::new(), coalesce_buf.clone())
                                        }
                                    };
                                let reply_tx = if !replies.is_empty() {
                                    session.pty_query_reply_tx.clone()
                                } else {
                                    None
                                };

                                // Update raw replay buffer inside publish_lock using filtered_raw
                                // (server-answered terminal queries stripped so host terminals
                                // never double-reply).
                                session.push_raw_replay(&filtered_raw);

                                let raw = ServerMessage::Output { data: filtered_raw };

                                let sync_active = session.interceptor.lock().is_sync_output_active();
                                if sync_active
                                    && sync_flush_flag
                                        .compare_exchange(
                                            false,
                                            true,
                                            Ordering::AcqRel,
                                            Ordering::Relaxed,
                                        )
                                        .is_ok()
                                {
                                    // Guarantee deadline-based flush after 110ms if a TUI forgets
                                    // to send `\e[?2026l` / `DCS =2s` (H-05 / H-01 / H-02).
                                    let sessions_flush = Arc::clone(&sessions);
                                    let sid_flush = session_id.clone();
                                    let flag_flush = Arc::clone(&sync_flush_flag);
                                    let pub_lock_flush = Arc::clone(&publish_lock);
                                    let _ = thread::Builder::new()
                                        .name("vtermrs-sync-flush".to_string())
                                        .spawn(move || {
                                            for _ in 0..10 {
                                                thread::sleep(Duration::from_millis(110));
                                                let still_active = {
                                                    let sl = sessions_flush.read();
                                                    sl.get(&sid_flush).is_some_and(|s| {
                                                        s.interceptor.lock().is_sync_output_active()
                                                    })
                                                };
                                                if !still_active {
                                                    break;
                                                }
                                            }
                                            flag_flush.store(false, Ordering::Release);
                                            let _guard = pub_lock_flush.lock();
                                            let (fmsg, bfmsg) = {
                                                let sl = sessions_flush.read();
                                                if let Some(s) = sl.get(&sid_flush) {
                                                    if s.output_finished {
                                                        (None, None)
                                                    } else {
                                                        // Always emit a final full frame on deadline expiry
                                                        // or loop cap so screen can never stay frozen (H-02).
                                                        let has_f = s
                                                            .attached_clients
                                                            .iter()
                                                            .any(|c| c.mode == ClientMode::Frame);
                                                        let has_b = s.attached_clients.iter().any(
                                                            |c| c.mode == ClientMode::FrameBinary,
                                                        );
                                                        let raw_ev = if has_f || has_b {
                                                            s.drain_raw_events()
                                                        } else {
                                                            Vec::new()
                                                        };
                                                        let fm = if has_f {
                                                            Some(ServerMessage::Frame {
                                                                frame: s.get_frame(true),
                                                                events:
                                                                    Session::map_serializable_events(
                                                                        &raw_ev,
                                                                    ),
                                                            })
                                                        } else {
                                                            None
                                                        };
                                                        let bfm = if has_b {
                                                            Some(s.get_binary_frame_with_events(
                                                                true,
                                                                Session::map_binary_events(&raw_ev),
                                                            ))
                                                        } else {
                                                            None
                                                        };
                                                        if let Some(ref b) = s.backend {
                                                            b.write().clear_damage();
                                                        }
                                                        (fm, bfm)
                                                    }
                                                } else {
                                                    (None, None)
                                                }
                                            };
                                            if let Some(m) = fmsg {
                                                broadcast_to_session(
                                                    &sessions_flush,
                                                    &sid_flush,
                                                    &m,
                                                    Some(ClientMode::Frame),
                                                );
                                            }
                                            if let Some(bm) = bfmsg {
                                                broadcast_binary_frame(
                                                    &sessions_flush,
                                                    &sid_flush,
                                                    &bm,
                                                );
                                            }
                                        });
                                }
                                let has_frame = !sync_active
                                    && session
                                        .attached_clients
                                        .iter()
                                        .any(|c| c.mode == ClientMode::Frame);
                                let has_binary = !sync_active
                                    && session
                                        .attached_clients
                                        .iter()
                                        .any(|c| c.mode == ClientMode::FrameBinary);

                                let raw_events = if has_frame || has_binary {
                                    session.drain_raw_events()
                                } else {
                                    Vec::new()
                                };

                                let frame = if has_frame {
                                    let f = session.get_frame(false);
                                    let events = Session::map_serializable_events(&raw_events);
                                    Some(ServerMessage::Frame { frame: f, events })
                                } else {
                                    None
                                };

                                let bframe = if has_binary {
                                    let bevents = Session::map_binary_events(&raw_events);
                                    Some(session.get_binary_frame_with_events(false, bevents))
                                } else {
                                    None
                                };
                                if has_frame || has_binary {
                                    if let Some(ref b) = session.backend {
                                        b.write().clear_damage();
                                    }
                                }

                                (Some(raw), frame, bframe, replies, reply_tx)
                            } else {
                                (None, None, None, Vec::new(), None)
                            }
                        };

                        coalesce_buf.clear();

                        // Enqueue PTY query replies BEFORE broadcasting to clients so a
                        // slow client can never stall terminal query responses.
                        if let Some(reply_tx) = pty_reply_tx_opt {
                            if !replies.is_empty() {
                                if let Err(e) =
                                    reply_tx.send_timeout(replies, Duration::from_millis(50))
                                {
                                    eprintln!(
                                        "[vtermrs] Warning: failed to enqueue PTY query reply for {}: {}",
                                        session_id, e
                                    );
                                }
                            }
                        }

                        if let Some(msg) = raw_msg {
                            broadcast_to_session(
                                &sessions,
                                &session_id,
                                &msg,
                                Some(ClientMode::Raw),
                            );
                        }

                        last_frame_time = std::time::Instant::now();
                        if let Some(msg) = frame_msg {
                            broadcast_to_session(
                                &sessions,
                                &session_id,
                                &msg,
                                Some(ClientMode::Frame),
                            );
                        }
                        if let Some(bf) = binary_frame {
                            broadcast_binary_frame(&sessions, &session_id, &bf);
                        }

                        drop(_publish_guard);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        if !coalesce_buf.is_empty() {
                            let _publish_guard = publish_lock.lock();
                            let (had_session, pty_replies, pty_reply_tx_opt, filtered_payload, frame_msg, binary_frame) = {
                                let sessions_lock = sessions.read();
                                if let Some(session) = sessions_lock.get(&session_id) {
                                    let (replies, filtered_raw) = match session.process_pty_output(&coalesce_buf) {
                                        Ok(pair) => pair,
                                        Err(e) => {
                                            eprintln!("[vtermrs] Error processing PTY output: {}", e);
                                            (Vec::new(), Vec::new())
                                        }
                                    };
                                    let reply_tx = if !replies.is_empty() {
                                        session.pty_query_reply_tx.clone()
                                    } else {
                                        None
                                    };
                                    session.push_raw_replay(&filtered_raw);
                                    let sync_active = session.interceptor.lock().is_sync_output_active();
                                    let (frame_msg, binary_frame) = if sync_active {
                                        (None, None)
                                    } else {
                                        let raw_events = session.drain_raw_events();
                                        let f = session.get_frame(false);
                                        let events = Session::map_serializable_events(&raw_events);
                                        let bevents = Session::map_binary_events(&raw_events);
                                        let bf = session.get_binary_frame_with_events(false, bevents);
                                        (
                                            Some(ServerMessage::Frame { frame: f, events }),
                                            Some(bf),
                                        )
                                    };
                                    (true, replies, reply_tx, filtered_raw, frame_msg, binary_frame)
                                } else {
                                    (false, Vec::new(), None, Vec::new(), None, None)
                                }
                            };

                            coalesce_buf.clear();
                            last_frame_time = std::time::Instant::now();

                            if let Some(reply_tx) = pty_reply_tx_opt {
                                let _ = reply_tx.try_send(pty_replies);
                            }
                            if had_session && !filtered_payload.is_empty() {
                                broadcast_to_session(
                                    &sessions,
                                    &session_id,
                                    &ServerMessage::Output {
                                        data: filtered_payload,
                                    },
                                    Some(ClientMode::Raw),
                                );
                            }
                            if let Some(msg) = frame_msg {
                                broadcast_to_session(
                                    &sessions,
                                    &session_id,
                                    &msg,
                                    Some(ClientMode::Frame),
                                );
                            }
                            if let Some(bf) = binary_frame {
                                broadcast_binary_frame(&sessions, &session_id, &bf);
                            }
                            drop(_publish_guard);
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::Interrupted
                            || e.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        continue;
                    }
                    Err(_) => {
                        // On Linux, PTY slave close yields EIO; handle identically to EOF
                        if let Some(ref writer) = log_writer {
                            let _ = writer.lock().flush();
                        }
                        {
                            let _publish_guard = publish_lock.lock();
                            publish_final_frame(&sessions, &session_id);
                        }
                        reaping_flag.store(true, Ordering::Release);
                        let (mut child_opt, existing_code) = {
                            let mut sessions_lock = sessions.write();
                            if let Some(s) = sessions_lock.get_mut(&session_id) {
                                (s.child.take(), s.exit_code)
                            } else {
                                (None, None)
                            }
                        };
                        let mut exit_code = existing_code;
                        if exit_code.is_none() {
                            if let Some(ref mut child) = child_opt {
                                for attempt in 0..15 {
                                    match child.try_wait() {
                                        Ok(Some(status)) => {
                                            exit_code = Some(exit_code_of(&status));
                                            child_opt = None;
                                            break;
                                        }
                                        Ok(None) if attempt + 1 < 15 => {
                                            thread::sleep(Duration::from_millis(10));
                                        }
                                        _ => break,
                                    }
                                }
                            }
                        }
                        if let Some(mut remaining_child) = child_opt {
                            let sessions_reap = Arc::clone(&sessions);
                            let sid_reap = session_id.clone();
                            let reap_flag_bg = Arc::clone(&reaping_flag);
                            let _ = thread::Builder::new()
                                .name("vtermrs-reaper".to_string())
                                .spawn(move || {
                                    let bg_code = remaining_child
                                        .wait()
                                        .ok()
                                        .map(|st| exit_code_of(&st));
                                    // Serialize exit transition + SessionExit broadcast with Attach (H-02)
                                    let pub_lock_opt = {
                                        let sl = sessions_reap.read();
                                        sl.get(&sid_reap).map(|s| Arc::clone(&s.frame_publish_lock))
                                    };
                                    let _publish_guard = pub_lock_opt.as_ref().map(|l| l.lock());
                                    {
                                        let mut sl = sessions_reap.write();
                                        if let Some(s) = sl.get_mut(&sid_reap) {
                                            if s.exit_code.is_none() {
                                                s.exit_code = bg_code;
                                            }
                                            if s.ended_at.is_none() {
                                                s.ended_at = Some(chrono::Utc::now());
                                            }
                                            s.output_finished = true;
                                            s.release_finished_resources();
                                        }
                                    }
                                    reap_flag_bg.store(false, Ordering::Release);
                                    broadcast_to_session(
                                        &sessions_reap,
                                        &sid_reap,
                                        &ServerMessage::SessionExit {
                                            session_id: sid_reap.clone(),
                                            exit_code: bg_code,
                                        },
                                        None,
                                    );
                                    drop(_publish_guard);
                                    cleanup_dead_sessions_map(&sessions_reap);
                                });
                            break;
                        }
                        {
                            // Serialize exit transition + SessionExit broadcast with Attach (H-02)
                            let pub_lock_opt = {
                                let sl = sessions.read();
                                sl.get(&session_id).map(|s| Arc::clone(&s.frame_publish_lock))
                            };
                            let _publish_guard = pub_lock_opt.as_ref().map(|l| l.lock());
                            {
                                let mut sessions_lock = sessions.write();
                                if let Some(s) = sessions_lock.get_mut(&session_id) {
                                    if s.exit_code.is_none() {
                                        s.exit_code = exit_code;
                                    }
                                    if s.ended_at.is_none() {
                                        s.ended_at = Some(chrono::Utc::now());
                                    }
                                    s.output_finished = true;
                                    s.release_finished_resources();
                                }
                            }
                            reaping_flag.store(false, Ordering::Release);
                            broadcast_to_session(
                                &sessions,
                                &session_id,
                                &ServerMessage::SessionExit {
                                    session_id: session_id.clone(),
                                    exit_code,
                                },
                                None,
                            );
                        }
                        cleanup_dead_sessions_map(&sessions);
                        break;
                    }
                }
            }
        })
        .map_err(|e| anyhow::anyhow!("Failed to spawn PTY reader thread: {}", e))?;

        // Spawn the Windows ConPTY child waiter AFTER the PTY reader thread is
        // already running so any fallback `ClosePseudoConsole` drain cannot
        // deadlock on a full output pipe (R32-H02). `child` is moved into the
        // waiter thread (`child.wait()` handles exit code 259 accurately without
        // polling, R31-M01); on spawn failure, `child_killer` terminates the
        // child and `pty_master` is dropped outside all locks (R32-H01, R30-H01).
        #[cfg(windows)]
        {
            let child_opt = {
                let mut sl = win_waiter_sessions.write();
                sl.get_mut(&win_waiter_session_id)
                    .and_then(|s| s.child.take())
            };
            if let Some(mut child) = child_opt {
                let waiter_sessions = Arc::clone(&win_waiter_sessions);
                let waiter_session_id = win_waiter_session_id.clone();
                if let Err(e) = thread::Builder::new()
                    .name("vtermrs-win-child-waiter".to_string())
                    .spawn(move || {
                        let code = child.wait().ok().map(|status| exit_code_of(&status));
                        if let Some(c) = code {
                            let mut sl = waiter_sessions.write();
                            if let Some(s) = sl.get_mut(&waiter_session_id) {
                                if s.exit_code.is_none() {
                                    s.exit_code = Some(c);
                                }
                            }
                        }
                        thread::sleep(Duration::from_millis(50));
                        let master_to_drop = {
                            let mut sl = waiter_sessions.write();
                            sl.get_mut(&waiter_session_id)
                                .and_then(|s| s.pty_master.take())
                        };
                        // Dropping pty_master (ClosePseudoConsole) drains final output
                        // and delivers clean EOF Ok(0) to pty_reader without racing
                        // shutdown_flag (H01, H02).
                        drop(master_to_drop);
                    })
                {
                    eprintln!(
                        "[vtermrs] Failed to spawn Windows child waiter for {}: {}",
                        win_waiter_session_id, e
                    );
                    let (killer_opt, master_to_drop) = {
                        let mut sl = win_waiter_sessions.write();
                        if let Some(s) = sl.get_mut(&win_waiter_session_id) {
                            (s.child_killer.take(), s.pty_master.take())
                        } else {
                            (None, None)
                        }
                    };
                    if let Some(mut killer) = killer_opt {
                        let _ = killer.kill();
                    }
                    drop(master_to_drop);
                }
            }
        }
        Ok(())
    }

    fn cleanup_dead_sessions(&self) {
        cleanup_dead_sessions_map(&self.sessions);
    }

    fn handle_client(&self, stream: IpcStream) -> Result<()> {
        let peer_id = format!("{:?}", stream.peer_addr());
        eprintln!("[vtermrs] Client connected: {}", peer_id);

        stream.set_nonblocking(false)?;
        let mut reader = BufReader::new(stream.try_clone()?);
        let writer = new_client_writer(&self.sessions, stream)?;
        let mut line = String::new();
        let mut attached_session: Option<String> = None;
        let mut client_mode = ClientMode::Raw;
        let mut blocked_input_seqs: HashMap<String, std::collections::BTreeSet<u64>> =
            HashMap::new();

        const MAX_CLIENT_LINE_BYTES: u64 = 16 * 1024 * 1024;
        const CLIENT_LINE_SHRINK_THRESHOLD: usize = 64 * 1024;
        loop {
            line.clear();
            if line.capacity() > CLIENT_LINE_SHRINK_THRESHOLD {
                line.shrink_to(4096);
            }
            match (&mut reader).take(MAX_CLIENT_LINE_BYTES).read_line(&mut line) {
                Ok(0) => {
                    eprintln!("[vtermrs] Client disconnected: {}", peer_id);
                    break;
                }
                Ok(n) if n as u64 >= MAX_CLIENT_LINE_BYTES && !line.ends_with('\n') => {
                    eprintln!("[vtermrs] Oversized client message (>16MB), closing: {}", peer_id);
                    break;
                }
                Ok(_) => {
                    let msg: ClientMessage = match serde_json::from_str(&line) {
                        Ok(msg) => msg,
                        Err(e) => {
                            eprintln!("[vtermrs] Invalid message: {}", e);
                            if send_message(
                                &writer,
                                &ServerMessage::Error {
                                    code: "INVALID_MESSAGE".to_string(),
                                    message: format!("Failed to parse message: {}", e),
                                },
                            )
                            .is_err()
                            {
                                break;
                            }
                            continue;
                        }
                    };

                    let attach_force = matches!(
                        &msg,
                        ClientMessage::Attach { force: true, .. }
                            | ClientMessage::AttachBinary { force: true, .. }
                    );
                    let response = match self.handle_message(
                        msg,
                        &writer,
                        &mut attached_session,
                        &mut client_mode,
                        &mut blocked_input_seqs,
                    ) {
                        Ok(resp) => resp,
                        Err(e) => {
                            eprintln!("[vtermrs] Handler error for {}: {:#}", peer_id, e);
                            let _ = send_message(
                                &writer,
                                &ServerMessage::Error {
                                    code: "INTERNAL_ERROR".to_string(),
                                    message: format!("{e:#}"),
                                },
                            );
                            continue;
                        }
                    };
                    if matches!(response, ServerMessage::Deferred) {
                        continue;
                    }
                    if let ServerMessage::Attached { ref session_id, .. } = response {
                        // Serialize `Attached -> Initial Snapshot -> Client Registration` under
                        // frame_publish_lock so live frames/output can never precede Attached
                        // or overwrite the initial snapshot (H-02, M-06).
                        let pub_lock_opt = {
                            let sessions = self.sessions.read();
                            sessions
                                .get(session_id)
                                .map(|s| Arc::clone(&s.frame_publish_lock))
                        };
                        let _publish_guard = pub_lock_opt.as_ref().map(|l| l.lock());

                        if send_message(&writer, &response).is_err() {
                            break;
                        }

                        let initial = {
                            let sessions = self.sessions.read();
                            sessions.get(session_id).map(|session| {
                                // Check first-subscriber per exact ClientMode because Frame (JSON)
                                // and FrameBinary maintain independent row hash caches (R11-H02).
                                let is_first =
                                    !session.attached_clients.iter().any(|c| c.mode == client_mode);
                                match client_mode {
                                    ClientMode::FrameBinary => {
                                        let mut snap = session.state_events();
                                        if let Some(dir) = session.current_directory.lock().clone()
                                        {
                                            snap.push(TermEvent::DirectoryChanged(dir));
                                        }
                                        if let Some(title) = session.current_title.lock().clone() {
                                            snap.push(TermEvent::TitleChanged(title));
                                        }
                                        let bev = Session::map_binary_events(&snap);
                                        let bf = if is_first {
                                            session.get_binary_frame_with_events(true, bev)
                                        } else {
                                            session.get_binary_frame_snapshot(bev)
                                        };
                                        (None, Some(bf))
                                    }
                                    ClientMode::Frame => {
                                        let mut snap = session.state_events();
                                        snap.extend(session.image_events());
                                        if let Some(dir) = session.current_directory.lock().clone()
                                        {
                                            snap.push(TermEvent::DirectoryChanged(dir));
                                        }
                                        if let Some(title) = session.current_title.lock().clone() {
                                            snap.push(TermEvent::TitleChanged(title));
                                        }
                                        let f = if is_first {
                                            session.get_frame(true)
                                        } else {
                                            session.get_frame_snapshot()
                                        };
                                        (
                                            Some(ServerMessage::Frame {
                                                frame: f,
                                                events: Session::map_serializable_events(&snap),
                                            }),
                                            None,
                                        )
                                    }
                                    ClientMode::Raw => {
                                        let mut replay: Vec<u8> =
                                            session.raw_replay_buf.lock().iter().copied().collect();
                                        let kitty_bits = session
                                            .interceptor
                                            .lock()
                                            .kitty_keyboard_flags()
                                            .to_bits();
                                        if kitty_bits != 0 {
                                            replay.extend_from_slice(
                                                format!("\x1b[={}u", kitty_bits).as_bytes(),
                                            );
                                        }
                                        if replay.is_empty() {
                                            (None, None)
                                        } else {
                                            (Some(ServerMessage::Output { data: replay }), None)
                                        }
                                    }
                                }
                            })
                        };
                        if let Some((frame_opt, bframe_opt)) = initial {
                            if let Some(frame_msg) = frame_opt {
                                let sent = encode_message(&frame_msg)
                                    .and_then(|bytes| Ok(writer.send_snapshot(bytes)?));
                                if sent.is_err() {
                                    break;
                                }
                            } else if let Some(bframe) = bframe_opt {
                                let sent = encode_binary_frame(&bframe)
                                    .and_then(|bytes| Ok(writer.send_snapshot(bytes)?));
                                if sent.is_err() {
                                    break;
                                }
                            }
                        }

                        // Register client ONLY AFTER Attached + Initial Snapshot are sent (H-02).
                        // When force=true, atomically evict all other clients under the SAME
                        // frame_publish_lock and shut down their sockets so displaced clients
                        // cannot continue sending Input without output.
                        // Gate on `output_finished` (not `is_alive()`) so a session whose child
                        // exited while PTY output is still draining still delivers its final
                        // frames and SessionExit (R11-H01).
                        let mut displaced_writers: Vec<Arc<ClientWriter>> = Vec::new();
                        let already_exited: Option<Option<i32>> = {
                            let mut sessions = self.sessions.write();
                            if let Some(session) = sessions.get_mut(session_id) {
                                if attach_force {
                                    for c in &session.attached_clients {
                                        if !Arc::ptr_eq(&c.writer, &writer) {
                                            displaced_writers.push(Arc::clone(&c.writer));
                                        }
                                    }
                                    session
                                        .attached_clients
                                        .retain(|c| Arc::ptr_eq(&c.writer, &writer));
                                }
                                session
                                    .attached_clients
                                    .retain(|c| !Arc::ptr_eq(&c.writer, &writer));
                                // A finished session has nothing left to send, but
                                // `UntilDetach` ends when its viewers leave.
                                if !session.output_finished
                                    || session.exit_policy == ExitPolicy::UntilDetach
                                {
                                    session.attached_clients.push(AttachedClient {
                                        writer: Arc::clone(&writer),
                                        mode: client_mode,
                                    });
                                }
                                session.exit_seen |= session.output_finished;
                                session.output_finished.then_some(session.exit_code)
                            } else {
                                Some(None)
                            }
                        };
                        for dw in displaced_writers {
                            dw.abort();
                        }
                        if let Some(exit_code) = already_exited {
                            let _ = send_message(
                                &writer,
                                &ServerMessage::SessionExit {
                                    session_id: session_id.clone(),
                                    exit_code,
                                },
                            );
                        }
                    } else if send_message(&writer, &response).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    eprintln!("[vtermrs] Read error: {}", e);
                    break;
                }
            }
        }

        if let Some(session_id) = attached_session {
            let mut sessions = self.sessions.write();
            if let Some(session) = sessions.get_mut(&session_id) {
                session
                    .attached_clients
                    .retain(|c| !Arc::ptr_eq(&c.writer, &writer));
            }
        }

        self.cleanup_dead_sessions();

        Ok(())
    }

    fn find_session_id(&self, id_or_name: &str) -> Option<String> {
        let sessions = self.sessions.read();

        if sessions.contains_key(id_or_name) {
            return Some(id_or_name.to_string());
        }

        for (id, session) in sessions.iter() {
            if session.name.as_deref() == Some(id_or_name) {
                return Some(id.clone());
            }
        }

        None
    }

    fn handle_attach(
        &self,
        session_id: &str,
        writer: &Arc<ClientWriter>,
        client_mode: &mut ClientMode,
        attached_session: &mut Option<String>,
        target_mode: ClientMode,
        force: bool,
    ) -> Result<ServerMessage> {
        let actual_id = self
            .find_session_id(session_id)
            .ok_or_else(|| anyhow::anyhow!("Session '{}' not found", session_id))?;

        // Serialize detaching from any previous session with that session's
        // frame_publish_lock so no in-flight frame from prev_id can arrive after
        // the new session's Attached/initial snapshot (R14-H02).
        if let Some(prev_id) = attached_session.as_ref().cloned() {
            if prev_id != actual_id {
                let prev_lock_opt = {
                    let sessions = self.sessions.read();
                    sessions
                        .get(&prev_id)
                        .map(|s| Arc::clone(&s.frame_publish_lock))
                };
                let _prev_guard = prev_lock_opt.as_ref().map(|l| l.lock());
                let mut sessions = self.sessions.write();
                if let Some(prev_sess) = sessions.get_mut(&prev_id) {
                    prev_sess
                        .attached_clients
                        .retain(|c| !Arc::ptr_eq(&c.writer, writer));
                }
            }
        }

        // Note: force eviction is serialized atomically with client registration
        // inside handle_client's frame_publish_lock section so concurrent force-attaches
        // cannot race and displaced sockets are immediately shut down.
        let _ = force;

        let mut sessions = self.sessions.write();
        if let Some(session) = sessions.get_mut(&actual_id) {
            session.last_attached = Some(chrono::Utc::now());
            *client_mode = target_mode;
            *attached_session = Some(actual_id.clone());

            let rows = session.rows;
            let cols = session.cols;

            drop(sessions);

            eprintln!(
                "[vtermrs] Attached to session: {} (mode: {:?})",
                actual_id, target_mode
            );
            Ok(ServerMessage::Attached {
                session_id: actual_id,
                rows,
                cols,
            })
        } else {
            Ok(ServerMessage::Error {
                code: "SESSION_NOT_FOUND".to_string(),
                message: format!("Session {} does not exist", session_id),
            })
        }
    }

    fn handle_message(
        &self,
        msg: ClientMessage,
        writer: &Arc<ClientWriter>,
        attached_session: &mut Option<String>,
        client_mode: &mut ClientMode,
        blocked_input_seqs: &mut HashMap<String, std::collections::BTreeSet<u64>>,
    ) -> Result<ServerMessage> {
        match msg {
            ClientMessage::Ping => Ok(ServerMessage::Pong),
            ClientMessage::Resync {
                session_id,
                fg_color,
                bg_color,
                cursor_color,
                ansi_colors,
                selection_bg_color,
                selection_fg_color,
            } => {
                // Send a fresh full-frame snapshot serialized under frame_publish_lock
                // so clients can recover from oversized/corrupted frame drops (R12-H05).
                let lookup_id = self
                    .find_session_id(&session_id)
                    .unwrap_or_else(|| session_id.clone());
                let pub_lock_opt = {
                    let sessions = self.sessions.read();
                    sessions.get(&lookup_id).map(|s| {
                        // The theme of the client may be a new one.
                        s.set_default_colors(
                            fg_color.map(|c| (c[0], c[1], c[2])),
                            bg_color.map(|c| (c[0], c[1], c[2])),
                            cursor_color.map(|c| (c[0], c[1], c[2])),
                        );
                        s.set_default_ansi_colors(ansi_colors.unwrap_or_default());
                        s.set_default_selection_colors(selection_bg_color, selection_fg_color);
                        Arc::clone(&s.frame_publish_lock)
                    })
                };
                let _publish_guard = pub_lock_opt.as_ref().map(|l| l.lock());
                if send_session_snapshot(&self.sessions, &lookup_id, writer, *client_mode) {
                    Ok(ServerMessage::Ok)
                } else {
                    Ok(ServerMessage::Error {
                        code: "SESSION_NOT_FOUND".to_string(),
                        message: format!("Session {} does not exist", session_id),
                    })
                }
            }
            ClientMessage::Create {
                name,
                shell,
                args,
                cwd,
                env,
                rows,
                cols,
                backend,
                command,
                log_file,
                fg_color,
                bg_color,
                cursor_color,
                ansi_colors,
                selection_bg_color,
                selection_fg_color,
                on_exit,
                review_secs,
            } => {
                let backend_type = backend.unwrap_or(self.default_backend);
                // Atomically check and reserve session name before spawning PTY so
                // concurrent Create requests with the same name cannot race (R11-H08).
                let _name_reservation = if let Some(ref n) = name {
                    let mut reserved = self.reserved_names.lock();
                    let sessions = self.sessions.read();
                    let exists = reserved.contains(n)
                        || sessions.contains_key(n)
                        || sessions.values().any(|s| s.name.as_deref() == Some(n));
                    if exists {
                        return Ok(ServerMessage::Error {
                            code: "NAME_EXISTS".to_string(),
                            message: format!("Session name '{}' already exists", n),
                        });
                    }
                    reserved.insert(n.clone());
                    Some(NameReservation {
                        reserved_names: Arc::clone(&self.reserved_names),
                        name: n.clone(),
                    })
                } else {
                    None
                };

                let session_id = self.generate_id();
                let (mut session, pty_reader, shutdown_wake_rx) = Session::new(
                    session_id.clone(),
                    name,
                    shell,
                    args,
                    cwd,
                    env,
                    rows,
                    cols,
                    backend_type,
                    command,
                    log_file,
                )?;
                session.exit_policy = on_exit;
                session.review_time = std::time::Duration::from_secs(
                    review_secs.unwrap_or(DEFAULT_REVIEW_SECS).into(),
                );
                session.set_default_colors(
                    fg_color.map(|c| (c[0], c[1], c[2])),
                    bg_color.map(|c| (c[0], c[1], c[2])),
                    cursor_color.map(|c| (c[0], c[1], c[2])),
                );
                session.set_default_ansi_colors(ansi_colors.unwrap_or_default());
                session.set_default_selection_colors(selection_bg_color, selection_fg_color);

                let shutdown_flag = Arc::clone(&session.shutdown);
                let log_writer = session.log_writer.clone();
                let reaping_flag = Arc::clone(&session.reaping);
                let sync_flush_flag = Arc::clone(&session.sync_flush_scheduled);
                let publish_lock = Arc::clone(&session.frame_publish_lock);

                {
                    let mut sessions = self.sessions.write();
                    sessions.insert(session_id.clone(), session);
                }

                if let Err(e) = self.spawn_pty_reader_thread(
                    session_id.clone(),
                    pty_reader,
                    shutdown_wake_rx,
                    shutdown_flag,
                    log_writer,
                    reaping_flag,
                    sync_flush_flag,
                    publish_lock,
                ) {
                    let removed = {
                        let mut sessions = self.sessions.write();
                        sessions.remove(&session_id)
                    };
                    if let Some(mut s) = removed {
                        s.shutdown.store(true, Ordering::Release);
                        if let Some(mut k) = s.child_killer.take() {
                            let _ = k.kill();
                        }
                        if let Some(mut c) = s.child.take() {
                            let _ = c.wait();
                        }
                        s.log_writer.take();
                        if let Some(lf) = s.log_file.take() {
                            let _ = std::fs::remove_file(&lf);
                        }
                    }
                    return Ok(ServerMessage::Error {
                        code: "SPAWN_ERROR".to_string(),
                        message: format!("Failed to spawn PTY reader thread: {}", e),
                    });
                }

                eprintln!(
                    "[vtermrs] Created session: {} (backend: {:?})",
                    session_id, backend_type
                );
                Ok(ServerMessage::Created { session_id })
            }
            ClientMessage::GetLog {
                session_id,
                max_bytes,
            } => {
                let actual_id = self.find_session_id(&session_id);
                let lookup_id = actual_id.unwrap_or(session_id.clone());
                let log_path = {
                    let sessions = self.sessions.read();
                    match sessions.get(&lookup_id) {
                        Some(session) => session.log_file.clone(),
                        None => {
                            return Ok(ServerMessage::Error {
                                code: "SESSION_NOT_FOUND".to_string(),
                                message: format!("Session {} does not exist", session_id),
                            });
                        }
                    }
                };
                match log_path {
                    Some(path) => match read_session_log_file(&path, max_bytes) {
                        Ok((data, truncated)) => Ok(ServerMessage::Log {
                            session_id: lookup_id,
                            data,
                            truncated,
                        }),
                        Err(e) => Ok(ServerMessage::Error {
                            code: "LOG_READ_ERROR".to_string(),
                            message: e.to_string(),
                        }),
                    },
                    None => Ok(ServerMessage::Error {
                        code: "NO_LOG_FILE".to_string(),
                        message: format!("Session {} has no log file configured", lookup_id),
                    }),
                }
            }
            ClientMessage::Attach {
                session_id,
                force,
                raw,
                fg_color,
                bg_color,
                cursor_color,
                ansi_colors,
                selection_bg_color,
                selection_fg_color,
            } => {
                if fg_color.is_some()
                    || bg_color.is_some()
                    || cursor_color.is_some()
                    || ansi_colors.is_some()
                {
                    if let Some(actual_id) = self.find_session_id(&session_id) {
                        if let Some(session) = self.sessions.read().get(&actual_id) {
                            session.set_default_colors(
                                fg_color.map(|c| (c[0], c[1], c[2])),
                                bg_color.map(|c| (c[0], c[1], c[2])),
                                cursor_color.map(|c| (c[0], c[1], c[2])),
                            );
                            session.set_default_ansi_colors(ansi_colors.unwrap_or_default());
                            session.set_default_selection_colors(selection_bg_color, selection_fg_color);
                        }
                    }
                }
                let mode = if raw {
                    ClientMode::Raw
                } else {
                    ClientMode::Frame
                };
                self.handle_attach(
                    &session_id,
                    writer,
                    client_mode,
                    attached_session,
                    mode,
                    force,
                )
            }
            ClientMessage::AttachBinary {
                session_id,
                force,
                fg_color,
                bg_color,
                cursor_color,
                ansi_colors,
                selection_bg_color,
                selection_fg_color,
            } => {
                if fg_color.is_some()
                    || bg_color.is_some()
                    || cursor_color.is_some()
                    || ansi_colors.is_some()
                {
                    if let Some(actual_id) = self.find_session_id(&session_id) {
                        if let Some(session) = self.sessions.read().get(&actual_id) {
                            session.set_default_colors(
                                fg_color.map(|c| (c[0], c[1], c[2])),
                                bg_color.map(|c| (c[0], c[1], c[2])),
                                cursor_color.map(|c| (c[0], c[1], c[2])),
                            );
                            session.set_default_ansi_colors(ansi_colors.unwrap_or_default());
                            session.set_default_selection_colors(selection_bg_color, selection_fg_color);
                        }
                    }
                }
                self.handle_attach(
                    &session_id,
                    writer,
                    client_mode,
                    attached_session,
                    ClientMode::FrameBinary,
                    force,
                )
            }
            ClientMessage::Detach { session_id } => {
                // Resolve canonical session ID (supporting name-based detach) and
                // serialize client removal under frame_publish_lock (R15-H03).
                // Reject unknown non-empty session_id instead of detaching an unrelated session.
                let target_id = if session_id.is_empty() {
                    match attached_session.clone() {
                        Some(id) => id,
                        None => {
                            return Ok(ServerMessage::Error {
                                code: "NOT_ATTACHED".to_string(),
                                message: "Not currently attached to any session".to_string(),
                            });
                        }
                    }
                } else {
                    match self.find_session_id(&session_id) {
                        Some(id) => id,
                        None => {
                            return Ok(ServerMessage::Error {
                                code: "SESSION_NOT_FOUND".to_string(),
                                message: format!("Session '{}' not found", session_id),
                            });
                        }
                    }
                };
                let pub_lock_opt = {
                    let sessions = self.sessions.read();
                    sessions
                        .get(&target_id)
                        .map(|s| Arc::clone(&s.frame_publish_lock))
                };
                let _publish_guard = pub_lock_opt.as_ref().map(|l| l.lock());
                {
                    let mut sessions = self.sessions.write();
                    if let Some(session) = sessions.get_mut(&target_id) {
                        session
                            .attached_clients
                            .retain(|c| !Arc::ptr_eq(&c.writer, writer));
                    }
                }
                if attached_session.as_deref() == Some(target_id.as_str()) {
                    *attached_session = None;
                }
                blocked_input_seqs.remove(&target_id);
                drop(_publish_guard);
                self.cleanup_dead_sessions();
                eprintln!("[vtermrs] Detached from session: {}", target_id);
                Ok(ServerMessage::Ok)
            }
            ClientMessage::List => {
                let mut sessions = self.sessions.write();
                let session_list: Vec<SessionInfo> =
                    sessions.values_mut().map(|s| s.to_info()).collect();

                Ok(ServerMessage::Sessions {
                    sessions: session_list,
                })
            }
            ClientMessage::Kill { session_id } => {
                let actual_id = self.find_session_id(&session_id);
                let id_to_remove = actual_id.unwrap_or(session_id.clone());

                // Serialize session removal + SessionExit notification under
                // frame_publish_lock so an in-flight PTY reader broadcast can never
                // deliver a stale frame after Kill/SessionExit (R16-H01).
                let pub_lock_opt = {
                    let sessions = self.sessions.read();
                    sessions
                        .get(&id_to_remove)
                        .map(|s| Arc::clone(&s.frame_publish_lock))
                };
                let _publish_guard = pub_lock_opt.as_ref().map(|l| l.lock());

                let removed = {
                    let mut sessions = self.sessions.write();
                    sessions.remove(&id_to_remove)
                };
                blocked_input_seqs.remove(&id_to_remove);

                if let Some(mut session) = removed {
                    #[cfg(unix)]
                    {
                        session.shutdown.store(true, Ordering::Release);
                        // Closing wake pipes immediately wakes both PTY reader and writer poll loops (R24-H01, R25-H01)
                        session.shutdown_wake_tx = None;
                        session.writer_wake_tx = None;
                    }
                    session.kill_process();
                    if let Some(mut child) = session.child.take() {
                        let _ = thread::Builder::new()
                            .name("vtermrs-kill-reaper".to_string())
                            .spawn(move || {
                                let _ = child.kill();
                                let _ = child.wait();
                            });
                    }
                    let exit_msg = ServerMessage::SessionExit {
                        session_id: id_to_remove.clone(),
                        exit_code: None,
                    };
                    for client in &session.attached_clients {
                        let _ = send_message(&client.writer, &exit_msg);
                    }
                    // Release frame_publish_lock BEFORE closing pty_master so Windows
                    // ClosePseudoConsole cannot deadlock with pty_reader waiting on publish_lock (R31-H01).
                    drop(_publish_guard);
                    // On Windows ConPTY, close pty_master so ClosePseudoConsole
                    // delivers clean EOF to pty_reader without racing shutdown_flag (H02).
                    #[cfg(windows)]
                    {
                        drop(session.pty_master.take());
                    }
                    session.release_finished_resources();
                    eprintln!("[vtermrs] Killed session: {}", id_to_remove);
                    Ok(ServerMessage::Ok)
                } else {
                    Ok(ServerMessage::Error {
                        code: "SESSION_NOT_FOUND".to_string(),
                        message: format!("Session {} does not exist", session_id),
                    })
                }
            }
            ClientMessage::Input {
                session_id,
                data,
                seq,
            } => {
                let lookup_id = self
                    .find_session_id(&session_id)
                    .unwrap_or_else(|| session_id.clone());
                // Enqueue PTY input onto the session's bounded dedicated writer thread
                // so a stalled child never blocks the client handler thread from
                // processing subsequent Kill/Detach/Resize messages (R24-H02), and defer
                // acknowledgement until the PTY writer finishes writing the bytes (R26-H01).
                let tx_opt = {
                    let sessions = self.sessions.read();
                    sessions
                        .get(&lookup_id)
                        .and_then(|session| session.pty_reply_tx.clone())
                };
                if let Some(tx) = tx_opt {
                    // Per-connection FIFO barrier (R28-H01): if any earlier sequenced input
                    // for this session was rejected with PTY_BUSY, reject all higher seqs
                    // immediately so pipelined inputs can never overtake an earlier chunk.
                    const MAX_BLOCKED_INPUT_SEQS: usize = 4096;
                    if let Some(s) = seq {
                        if let Some(blocked) = blocked_input_seqs.get_mut(&lookup_id) {
                            if let Some(&min_blocked) = blocked.first() {
                                if s > min_blocked {
                                    if blocked.len() < MAX_BLOCKED_INPUT_SEQS {
                                        blocked.insert(s);
                                    }
                                    return Ok(ServerMessage::InputRejected {
                                        code: "PTY_BUSY".to_string(),
                                        message: "PTY input queue is full".to_string(),
                                        seq,
                                    });
                                }
                            }
                        }
                    }
                    match tx.try_send(PtyWriteItem {
                        data,
                        ack_writer: Some(Arc::clone(writer)),
                        seq,
                    }) {
                        Ok(()) => {
                            if let Some(s) = seq {
                                if let Some(blocked) = blocked_input_seqs.get_mut(&lookup_id) {
                                    blocked.remove(&s);
                                    if blocked.is_empty() {
                                        blocked_input_seqs.remove(&lookup_id);
                                    }
                                }
                            }
                            Ok(ServerMessage::Deferred)
                        }
                        Err(crossbeam_channel::TrySendError::Full(_)) => {
                            if let Some(s) = seq {
                                const MAX_BLOCKED_SESSIONS: usize = 64;
                                if blocked_input_seqs.contains_key(&lookup_id)
                                    || blocked_input_seqs.len() < MAX_BLOCKED_SESSIONS
                                {
                                    let entry = blocked_input_seqs
                                        .entry(lookup_id.clone())
                                        .or_default();
                                    if entry.len() < MAX_BLOCKED_INPUT_SEQS {
                                        entry.insert(s);
                                    }
                                }
                            }
                            Ok(ServerMessage::InputRejected {
                                code: "PTY_BUSY".to_string(),
                                message: "PTY input queue is full".to_string(),
                                seq,
                            })
                        }
                        Err(crossbeam_channel::TrySendError::Disconnected(_)) => {
                            blocked_input_seqs.remove(&lookup_id);
                            Ok(ServerMessage::InputRejected {
                                code: "IO_ERROR".to_string(),
                                message: "PTY writer closed".to_string(),
                                seq,
                            })
                        }
                    }
                } else {
                    blocked_input_seqs.remove(&lookup_id);
                    Ok(ServerMessage::InputRejected {
                        code: "SESSION_NOT_FOUND".to_string(),
                        message: format!("Session {} does not exist", session_id),
                        seq,
                    })
                }
            }
            ClientMessage::Resize {
                session_id,
                rows,
                cols,
            } => {
                let lookup_id = self
                    .find_session_id(&session_id)
                    .unwrap_or_else(|| session_id.clone());
                let pub_lock_opt = {
                    let sessions = self.sessions.read();
                    sessions
                        .get(&lookup_id)
                        .map(|s| Arc::clone(&s.frame_publish_lock))
                };
                // Serialize Resize frame publishing with PTY reader & sync-flush watchdog (H-01)
                let _publish_guard = pub_lock_opt.as_ref().map(|l| l.lock());
                let push_payload = {
                    let mut sessions = self.sessions.write();
                    if let Some(session) = sessions.get_mut(&lookup_id) {
                        session.resize(rows.max(1), cols.max(2))?;
                        let has_json = session
                            .attached_clients
                            .iter()
                            .any(|c| c.mode == ClientMode::Frame);
                        let has_binary = session
                            .attached_clients
                            .iter()
                            .any(|c| c.mode == ClientMode::FrameBinary);
                        let json_frame = if has_json {
                            Some(ServerMessage::Frame {
                                frame: session.get_frame(true),
                                events: Vec::new(),
                            })
                        } else {
                            None
                        };
                        // Do NOT drain pending_events during Resize (H-03)
                        let bin_frame = if has_binary {
                            Some(session.get_binary_frame_with_events(true, Vec::new()))
                        } else {
                            None
                        };
                        let clients: Vec<AttachedClient> = session
                            .attached_clients
                            .iter()
                            .map(|c| AttachedClient {
                                writer: Arc::clone(&c.writer),
                                mode: c.mode,
                            })
                            .collect();
                        Some((json_frame, bin_frame, clients))
                    } else {
                        None
                    }
                };

                // Send frames AFTER dropping sessions write lock (S-03), and remove/shutdown
                // any client whose full-frame write fails so diff baselines never diverge (R11-H03).
                if let Some((json_frame, bin_frame, clients)) = push_payload {
                    let mut failed_indices = Vec::new();
                    for (idx, client) in clients.iter().enumerate() {
                        let send_res = match client.mode {
                            ClientMode::Frame => {
                                if let Some(ref msg) = json_frame {
                                    send_message(&client.writer, msg)
                                } else {
                                    Ok(())
                                }
                            }
                            ClientMode::FrameBinary => {
                                if let Some(ref bframe) = bin_frame {
                                    send_binary_frame(&client.writer, bframe)
                                } else {
                                    Ok(())
                                }
                            }
                            ClientMode::Raw => Ok(()),
                        };
                        if send_res.is_err() {
                            failed_indices.push(idx);
                        }
                    }
                    remove_failed_clients(&self.sessions, &lookup_id, &clients, &failed_indices);
                    Ok(ServerMessage::Ok)
                } else {
                    Ok(ServerMessage::Error {
                        code: "SESSION_NOT_FOUND".to_string(),
                        message: format!("Session {} does not exist", session_id),
                    })
                }
            }
            ClientMessage::GetHistory { session_id, epoch, start, end } => {
                let lookup_id = self.find_session_id(&session_id).unwrap_or(session_id);
                let sessions = self.sessions.read();
                Ok(sessions.get(&lookup_id).map_or(
                    ServerMessage::History {
                        epoch,
                        asked: start,
                        start,
                        rows: Vec::new(),
                        links: Vec::new(),
                        wraps: Vec::new(),
                        prompts: Vec::new(),
                    },
                    |session| session.get_history(epoch, start, end),
                ))
            }
            ClientMessage::ClearScrollback { session_id } => {
                let lookup_id = self
                    .find_session_id(&session_id)
                    .unwrap_or_else(|| session_id.clone());
                let pub_lock_opt = {
                    let sessions = self.sessions.read();
                    sessions
                        .get(&lookup_id)
                        .map(|s| Arc::clone(&s.frame_publish_lock))
                };
                let _publish_guard = pub_lock_opt.as_ref().map(|l| l.lock());
                let cleared = {
                    let sessions = self.sessions.read();
                    if let Some(session) = sessions.get(&lookup_id) {
                        session.clear_scrollback();
                        true
                    } else {
                        false
                    }
                };
                if cleared {
                    let frame = self.sessions.read().get(&lookup_id).map(|session| FrameData {
                        rows: Vec::new(),
                        is_full_frame: false,
                        ..session.get_frame_inner(false, false)
                    });
                    if let Some(frame) = frame {
                        broadcast_to_session(
                            &self.sessions,
                            &lookup_id,
                            &ServerMessage::Frame { frame, events: Vec::new() },
                            Some(ClientMode::Frame),
                        );
                    }
                    Ok(ServerMessage::Ok)
                } else {
                    Ok(ServerMessage::Error {
                        code: "SESSION_NOT_FOUND".to_string(),
                        message: format!("Session {} does not exist", session_id),
                    })
                }
            }
        }
    }

    fn run(&self) -> Result<()> {
        let lock_path = {
            let mut os = self.socket_path.as_os_str().to_os_string();
            os.push(".lock");
            PathBuf::from(os)
        };

        #[cfg(unix)]
        let (_lock_file, listener) = {
            use std::os::unix::io::AsRawFd;
            // Acquire an exclusive non-blocking flock on `<socket_path>.lock` for the
            // entire lifetime of this server so a second server instance can never
            // unlink an active server's live Unix socket (H-01).
            let lock_file = {
                use std::os::unix::fs::OpenOptionsExt;
                std::fs::OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&lock_path)
                    .with_context(|| {
                        format!("Failed to open server lock file {}", lock_path.display())
                    })?
            };
            let flock_rc =
                unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if flock_rc != 0 {
                bail!(
                    "Another vtermrs server is already running for socket {}",
                    self.socket_path.display()
                );
            }
            if self.socket_path.exists() {
                std::fs::remove_file(&self.socket_path).context("Failed to remove old socket")?;
            }
            // Restrict umask around bind() to eliminate the TOCTOU window where the Unix
            // socket is world-connectable before set_permissions(0o600) runs.
            let prev_umask = unsafe { libc::umask(0o077) };
            let bind_result = IpcListener::bind(&self.socket_path);
            unsafe {
                libc::umask(prev_umask);
            }
            let listener = bind_result.context("Failed to bind Unix socket")?;
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(
                    &self.socket_path,
                    std::fs::Permissions::from_mode(0o600),
                );
            }
            (lock_file, listener)
        };

        #[cfg(windows)]
        let (_lock_file, listener) = {
            use std::os::windows::fs::OpenOptionsExt;
            let lock_file = std::fs::OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&lock_path)
                .with_context(|| {
                    format!(
                        "Another vtermrs server is already running for {}",
                        self.socket_path.display()
                    )
                })?;
            let listener =
                IpcListener::bind("127.0.0.1:0").context("Failed to bind Windows loopback IPC")?;
            let addr = listener.local_addr()?.to_string();
            if let Some(parent) = self.socket_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&self.socket_path, &addr)
                .context("Failed to write Windows IPC endpoint file")?;
            (lock_file, listener)
        };

        eprintln!("[vtermrs] Listening on: {}", self.socket_path.display());
        eprintln!("[vtermrs] Default backend: {:?}", self.default_backend);
        eprintln!("[vtermrs] Server started successfully");

        for stream in listener.incoming() {
            match stream {
                Ok(stream) => {
                    let sessions = Arc::clone(&self.sessions);
                    let reserved_names = Arc::clone(&self.reserved_names);
                    let socket_path = self.socket_path.clone();
                    let next_id = Arc::clone(&self.next_id);
                    let default_backend = self.default_backend;

                    if let Err(e) = thread::Builder::new()
                        .name("vtermrs-client".to_string())
                        .spawn(move || {
                            let server = Server {
                                sessions,
                                reserved_names,
                                socket_path,
                                next_id,
                                default_backend,
                            };
                            if let Err(e) = server.handle_client(stream) {
                                eprintln!("[vtermrs] Client error: {}", e);
                            }
                        })
                    {
                        eprintln!("[vtermrs] Failed to spawn client thread: {}", e);
                    }
                }
                Err(e) => {
                    eprintln!("[vtermrs] Connection error: {}", e);
                }
            }
        }

        Ok(())
    }
}

/// When to show the output that comes NOW, after the frame of LAST_FRAME. A
/// program's screen comes in pieces: wait for the next one also after a pause,
/// or the first piece is shown with the cursor in the middle of the screen.
#[cfg(unix)]
fn frame_due(last_frame: std::time::Instant, now: std::time::Instant) -> std::time::Instant {
    const FRAME_INTERVAL: Duration = Duration::from_micros(6944); // ~144fps
    const BURST_WAIT: Duration = Duration::from_millis(4);
    (last_frame + FRAME_INTERVAL).max(now + BURST_WAIT)
}

/// Append PTY output to BUF until the next frame is DUE, so a burst becomes one
/// frame per interval. EOF and errors are left for the caller's next read.
#[cfg(unix)]
fn read_until_frame_due(pty: &mut PtyReaderHandle, buf: &mut Vec<u8>, due: std::time::Instant) {
    use std::os::unix::io::AsRawFd;
    const BURST_EXTENSION: Duration = Duration::from_millis(12);
    const MAX_BURST: usize = 256 * 1024;
    let mut chunk = [0u8; 8192];
    let latest = due + BURST_EXTENSION;
    while buf.len() < MAX_BURST {
        let now = std::time::Instant::now();
        if now >= latest {
            return;
        }
        // Past DUE only what comes without a pause still belongs to the frame.
        let left = due.saturating_duration_since(now);
        let mut fd = libc::pollfd {
            fd: pty.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let timeout = left.as_millis().max(1) as libc::c_int;
        if unsafe { libc::poll(&mut fd, 1, timeout) } <= 0 {
            return;
        }
        match pty.read(&mut chunk) {
            Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
            _ => return,
        }
    }
}

fn encode_message(msg: &ServerMessage) -> Result<Vec<u8>> {
    let mut json = serde_json::to_vec(msg)?;
    json.push(b'\n');
    Ok(json)
}

/// Queue MSG for the client. A frame without events may be skipped when the
/// client has fallen behind; a snapshot replaces it later.
fn send_message(writer: &ClientWriter, msg: &ServerMessage) -> Result<()> {
    match msg {
        ServerMessage::Frame { events, .. } if events.is_empty() => {
            if !writer.skips_frames() {
                writer.send_frame(encode_message(msg)?)?;
            }
        }
        _ => writer.send(encode_message(msg)?)?,
    }
    Ok(())
}

/// Unambiguous 4-byte magic prefix for binary rkyv frames on the IPC stream.
/// JSON lines always start with `{` (0x7B) and never `0x00`, so clients can
/// demultiplex binary frames and JSON control replies without length collisions.
const BINARY_FRAME_MAGIC: &[u8; 4] = b"\x00VTB";

fn encode_binary_frame(frame: &BinaryFrameData) -> Result<Vec<u8>> {
    let bytes = rkyv::to_bytes::<rkyv::rancor::Error>(frame)?;
    let mut out = Vec::with_capacity(8 + bytes.len());
    out.extend_from_slice(BINARY_FRAME_MAGIC);
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&bytes);
    Ok(out)
}

/// Binary counterpart of `send_message` for frames.
fn send_binary_frame(writer: &ClientWriter, frame: &BinaryFrameData) -> Result<()> {
    if !frame.events.is_empty() {
        writer.send(encode_binary_frame(frame)?)?;
    } else if !writer.skips_frames() {
        writer.send_frame(encode_binary_frame(frame)?)?;
    }
    Ok(())
}

/// Send the full screen and protocol state of SESSION_ID. Returns false when the
/// session does not exist. The caller must hold the session's publish lock.
fn send_session_snapshot(
    sessions: &Sessions,
    session_id: &str,
    writer: &ClientWriter,
    mode: ClientMode,
) -> bool {
    let encoded = {
        let sessions = sessions.read();
        let Some(session) = sessions.get(session_id) else {
            return false;
        };
        // Include complete protocol mode snapshot (both enabled and disabled
        // states) so it restores mouse/focus/bracketed-paste accurately (R13-H03).
        let full_proto = session.state_events();
        match mode {
            ClientMode::Frame => encode_message(&ServerMessage::Frame {
                frame: session.get_frame_snapshot(),
                events: Session::map_serializable_events(&full_proto),
            }),
            ClientMode::FrameBinary => encode_binary_frame(
                &session.get_binary_frame_snapshot(Session::map_binary_events(&full_proto)),
            ),
            ClientMode::Raw => return true,
        }
    };
    let sent = encoded.and_then(|bytes| Ok(writer.send_snapshot(bytes)?));
    if let Err(e) = sent {
        eprintln!("[vtermrs] Snapshot for session {session_id} failed: {e}");
        writer.abort();
    }
    true
}

/// Replace the frames a slow client skipped with the current screen.
fn resync_client(sessions: &Sessions, writer: &Arc<ClientWriter>) {
    let target = sessions.read().iter().find_map(|(id, session)| {
        let client = session
            .attached_clients
            .iter()
            .find(|c| Arc::ptr_eq(&c.writer, writer))?;
        Some((id.clone(), client.mode, Arc::clone(&session.frame_publish_lock)))
    });
    if let Some((session_id, mode, publish_lock)) = target {
        let _publish_guard = publish_lock.lock();
        // The client may have moved to another session while this waited; its
        // attach already sent it a snapshot then.
        let still_attached = sessions.read().get(&session_id).is_some_and(|s| {
            s.attached_clients
                .iter()
                .any(|c| Arc::ptr_eq(&c.writer, writer))
        });
        if still_attached {
            send_session_snapshot(sessions, &session_id, writer, mode);
        }
    }
}

/// Publish the last screen, ignoring sync_output, before SessionExit. The caller
/// must hold the session's publish lock.
fn publish_final_frame(sessions: &Sessions, session_id: &str) {
    let (final_fmsg, final_bfmsg) = {
        let sl = sessions.read();
        if let Some(s) = sl.get(session_id) {
            let has_f = s
                .attached_clients
                .iter()
                .any(|c| c.mode == ClientMode::Frame);
            let has_b = s
                .attached_clients
                .iter()
                .any(|c| c.mode == ClientMode::FrameBinary);
            let raw_ev = if has_f || has_b {
                s.drain_raw_events()
            } else {
                Vec::new()
            };
            let fm = if has_f {
                Some(ServerMessage::Frame {
                    frame: s.get_frame(true),
                    events: Session::map_serializable_events(&raw_ev),
                })
            } else {
                None
            };
            let bfm = if has_b {
                Some(s.get_binary_frame_with_events(
                    true,
                    Session::map_binary_events(&raw_ev),
                ))
            } else {
                None
            };
            (fm, bfm)
        } else {
            (None, None)
        }
    };
    if let Some(m) = final_fmsg {
        broadcast_to_session(
            sessions,
            session_id,
            &m,
            Some(ClientMode::Frame),
        );
    }
    if let Some(bm) = final_bfmsg {
        broadcast_binary_frame(sessions, session_id, &bm);
    }
    // Nothing follows SessionExit, so clients that skip frames
    // must get the last screen now instead of when they catch up.
    snapshot_skipping_clients(sessions, session_id);
}

/// Send the current screen to the clients of SESSION_ID that are skipping
/// frames. The caller must hold the session's publish lock.
fn snapshot_skipping_clients(sessions: &Sessions, session_id: &str) {
    let behind: Vec<_> = sessions
        .read()
        .get(session_id)
        .into_iter()
        .flat_map(|s| s.attached_clients.iter())
        .filter(|c| c.writer.skips_frames())
        .map(|c| (Arc::clone(&c.writer), c.mode))
        .collect();
    for (writer, mode) in behind {
        send_session_snapshot(sessions, session_id, &writer, mode);
    }
}

/// Create the output queue of a client. Its snapshot requests run on their own
/// thread because they wait for the publish lock, whose holder may in turn be
/// waiting for this client's queue.
fn new_client_writer(sessions: &Sessions, stream: IpcStream) -> Result<Arc<ClientWriter>> {
    let cell: Arc<std::sync::OnceLock<std::sync::Weak<ClientWriter>>> = Arc::default();
    let sessions = Arc::clone(sessions);
    let request_cell = Arc::clone(&cell);
    let writer = ClientWriter::new(stream, move || {
        let Some(writer) = request_cell.get().and_then(|w| w.upgrade()) else {
            return;
        };
        let sessions = Arc::clone(&sessions);
        let spawned = thread::Builder::new()
            .name("vtermrs-client-resync".to_string())
            .spawn({
                let writer = Arc::clone(&writer);
                move || resync_client(&sessions, &writer)
            });
        if let Err(e) = spawned {
            eprintln!("[vtermrs] Cannot resync a slow client: {e}");
            writer.abort();
        }
    })
    .context("Cannot start client writer")?;
    let writer = Arc::new(writer);
    let _ = cell.set(Arc::downgrade(&writer));
    Ok(writer)
}

fn broadcast_to_session(
    sessions: &Sessions,
    session_id: &str,
    msg: &ServerMessage,
    target_mode: Option<ClientMode>,
) {
    let clients: Vec<AttachedClient> = {
        let sessions_lock = sessions.read();
        if let Some(session) = sessions_lock.get(session_id) {
            session
                .attached_clients
                .iter()
                .filter(|c| target_mode.map_or(true, |m| c.mode == m))
                .map(|c| AttachedClient {
                    writer: Arc::clone(&c.writer),
                    mode: c.mode,
                })
                .collect()
        } else {
            return;
        }
    };

    let mut failed_indices = Vec::new();
    for (idx, client) in clients.iter().enumerate() {
        if send_message(&client.writer, msg).is_err() {
            failed_indices.push(idx);
        }
    }

    remove_failed_clients(sessions, session_id, &clients, &failed_indices);
}

fn broadcast_binary_frame(sessions: &Sessions, session_id: &str, frame: &BinaryFrameData) {
    let clients: Vec<AttachedClient> = {
        let sessions_lock = sessions.read();
        if let Some(session) = sessions_lock.get(session_id) {
            session
                .attached_clients
                .iter()
                .filter(|c| c.mode == ClientMode::FrameBinary)
                .map(|c| AttachedClient {
                    writer: Arc::clone(&c.writer),
                    mode: c.mode,
                })
                .collect()
        } else {
            return;
        }
    };

    let mut failed_indices = Vec::new();
    for (idx, client) in clients.iter().enumerate() {
        if send_binary_frame(&client.writer, frame).is_err() {
            failed_indices.push(idx);
        }
    }

    remove_failed_clients(sessions, session_id, &clients, &failed_indices);
}

fn cleanup_dead_sessions_map(sessions: &Sessions) {
    const MAX_RETAINED: usize = 256;
    let now = std::time::Instant::now();
    let mut reviews: Vec<std::time::Duration> = Vec::new();
    let mut map = sessions.write();
    let mut dead_ids: Vec<String> = Vec::new();
    let mut retained: Vec<(i64, String)> = Vec::new();

    for (id, s) in map.iter_mut() {
        // Clean up only AFTER PTY EOF + final frame publish have completed (R12-H01).
        if !s.output_finished {
            continue;
        }
        s.exit_seen |= !s.attached_clients.is_empty();
        let keep = s.command.is_some()
            || match s.exit_policy {
                ExitPolicy::Destroy => false,
                ExitPolicy::UntilDetach => !s.exit_seen,
                ExitPolicy::Review => {
                    let until = *s.review_until.get_or_insert_with(|| {
                        reviews.push(s.review_time);
                        now + s.review_time
                    });
                    now < until
                }
            };
        if s.attached_clients.is_empty() {
            s.release_finished_resources();
            if keep {
                let ts = s.ended_at.unwrap_or(s.created).timestamp();
                retained.push((ts, id.clone()));
            } else {
                dead_ids.push(id.clone());
            }
        }
    }

    if retained.len() > MAX_RETAINED {
        retained.sort_by_key(|(ts, _)| *ts);
        let overflow = retained.len() - MAX_RETAINED;
        for (_, id) in retained.into_iter().take(overflow) {
            dead_ids.push(id);
        }
    }

    for id in dead_ids {
        eprintln!("[vtermrs] Cleaning up dead session: {}", id);
        if let Some(session) = map.get(&id) {
            session.shutdown.store(true, Ordering::Relaxed);
        }
        map.remove(&id);
    }
    drop(map);

    for review_time in reviews {
        let sessions = Arc::clone(sessions);
        let timer = thread::Builder::new()
            .name("vtermrs-review".to_string())
            .spawn(move || {
                thread::sleep(review_time);
                cleanup_dead_sessions_map(&sessions);
            });
        if let Err(e) = timer {
            // The session is still removed by the next cleanup after its deadline.
            eprintln!("[vtermrs] Failed to start review timer: {}", e);
        }
    }
}

fn remove_failed_clients(
    sessions: &Sessions,
    session_id: &str,
    clients: &[AttachedClient],
    failed_indices: &[usize],
) {
    if !failed_indices.is_empty() {
        let failed_writers: Vec<_> = failed_indices
            .iter()
            .filter_map(|&idx| clients.get(idx).map(|c| Arc::clone(&c.writer)))
            .collect();
        {
            let mut sessions_lock = sessions.write();
            if let Some(session) = sessions_lock.get_mut(session_id) {
                session
                    .attached_clients
                    .retain(|c| !failed_writers.iter().any(|fw| Arc::ptr_eq(&c.writer, fw)));
            }
        }
        // Shut down failed sockets in both directions so the client's read loop
        // immediately observes disconnection instead of silently continuing to
        // send keystrokes to a frozen screen (H-05).
        for fw in failed_writers {
            fw.abort();
        }
    }
}

fn get_socket_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("VTERMRS_SOCKET") {
        if !explicit.is_empty() {
            return PathBuf::from(explicit);
        }
    }
    let username = std::env::var("USER")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("USERNAME").ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "unknown".to_string());
    let socket_name = format!("vtermrs-{}.sock", username);
    if let Ok(dir) = std::env::var("VTERMRS_SOCKET_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir).join(socket_name);
        }
    }
    #[cfg(unix)]
    {
        PathBuf::from("/tmp").join(socket_name)
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir().join(socket_name)
    }
}

fn server_is_running(socket_path: &PathBuf) -> bool {
    if !socket_path.exists() {
        return false;
    }

    match connect_to_server(socket_path) {
        Ok(mut stream) => {
            stream.set_read_timeout(Some(Duration::from_secs(1))).ok();
            stream.set_write_timeout(Some(Duration::from_secs(1))).ok();

            let msg = serde_json::to_string(&ClientMessage::Ping).unwrap();
            if stream.write_all(msg.as_bytes()).is_err()
                || stream.write_all(b"\n").is_err()
                || stream.flush().is_err()
            {
                return false;
            }

            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            if reader.read_line(&mut line).is_ok() {
                matches!(
                    serde_json::from_str::<ServerMessage>(&line),
                    Ok(ServerMessage::Pong)
                )
            } else {
                false
            }
        }
        Err(_) => false,
    }
}

fn ensure_server_running(socket_path: &PathBuf, backend: BackendType) -> Result<()> {
    if server_is_running(socket_path) {
        return Ok(());
    }

    #[cfg(unix)]
    {
        let socket_path_clone = socket_path.clone();

        match unsafe { libc::fork() } {
            -1 => bail!("Failed to fork"),
            0 => {
                unsafe {
                    libc::setsid();

                    let dev_null = libc::open(
                        b"/dev/null\0".as_ptr() as *const std::os::raw::c_char,
                        libc::O_RDWR,
                    );
                    if dev_null >= 0 {
                        libc::dup2(dev_null, 0);
                        libc::dup2(dev_null, 1);
                        libc::dup2(dev_null, 2);
                        if dev_null > 2 {
                            libc::close(dev_null);
                        }
                    }
                }

                let server = Server::new(socket_path_clone, backend);
                let _ = server.run();
                std::process::exit(0);
            }
            _pid => {
                for _ in 0..50 {
                    thread::sleep(Duration::from_millis(100));
                    if server_is_running(socket_path) {
                        return Ok(());
                    }
                }
                bail!("Server failed to start within 5 seconds");
            }
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let exe = std::env::current_exe().context("Failed to locate current vtermrs executable")?;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        std::process::Command::new(exe)
            .arg("--backend")
            .arg(backend.as_cli_name())
            .arg("server")
            .env("VTERMRS_SOCKET", socket_path)
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn()
            .context("Failed to spawn detached vtermrs server on Windows")?;
        for _ in 0..50 {
            thread::sleep(Duration::from_millis(100));
            if server_is_running(socket_path) {
                return Ok(());
            }
        }
        bail!("Server failed to start within 5 seconds");
    }
}

fn connect_to_server(socket_path: &PathBuf) -> Result<IpcStream> {
    #[cfg(unix)]
    {
        IpcStream::connect(socket_path).context("Failed to connect to server")
    }
    #[cfg(windows)]
    {
        let addr = std::fs::read_to_string(socket_path)
            .with_context(|| format!("Failed to read Windows IPC endpoint {}", socket_path.display()))?;
        IpcStream::connect(addr.trim()).context("Failed to connect to Windows vtermrs server")
    }
}

struct Client {
    stream: IpcStream,
    reader: BufReader<IpcStream>,
}

impl Client {
    fn new(socket_path: &PathBuf) -> Result<Self> {
        let stream = connect_to_server(socket_path)?;
        let reader = BufReader::new(stream.try_clone()?);
        Ok(Self { stream, reader })
    }

    fn send(&mut self, msg: &ClientMessage) -> Result<ServerMessage> {
        self.send_no_wait(msg)?;

        let mut line = String::new();
        self.reader.read_line(&mut line)?;
        serde_json::from_str(&line).context("Failed to parse server response")
    }

    fn send_no_wait(&mut self, msg: &ClientMessage) -> Result<()> {
        let json = serde_json::to_string(msg)?;
        self.stream.write_all(json.as_bytes())?;
        self.stream.write_all(b"\n")?;
        self.stream.flush()?;
        Ok(())
    }
}

fn get_terminal_size() -> (u16, u16) {
    #[cfg(unix)]
    {
        termion::terminal_size().unwrap_or((80, 24))
    }
    #[cfg(windows)]
    {
        windows_console::console_size().unwrap_or((80, 24))
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        (80, 24)
    }
}

fn get_default_shell() -> String {
    #[cfg(unix)]
    {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string())
    }
    #[cfg(windows)]
    {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string())
    }
}

fn cmd_list(socket_path: &PathBuf, backend: BackendType) -> Result<()> {
    ensure_server_running(socket_path, backend)?;

    let mut client = Client::new(socket_path)?;
    let response = client.send(&ClientMessage::List)?;

    match response {
        ServerMessage::Sessions { sessions } => {
            if sessions.is_empty() {
                println!("No sessions.");
            } else {
                println!(
                    "{:<4} {:<12} {:<8} {:<25} {:<8} {}",
                    "ID", "Name", "Shell", "CWD", "Status", "Clients"
                );
                println!("{}", "-".repeat(75));
                for s in sessions {
                    let status = if s.alive { "alive" } else { "dead" };
                    let shell_name = std::path::Path::new(&s.shell)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or(s.shell.clone());
                    let cwd_char_count = s.cwd.chars().count();
                    let cwd_short = if cwd_char_count > 23 {
                        let tail: String = s.cwd.chars().skip(cwd_char_count - 20).collect();
                        format!("...{}", tail)
                    } else {
                        s.cwd.clone()
                    };
                    let name = s.name.as_deref().unwrap_or("-");
                    println!(
                        "{:<4} {:<12} {:<8} {:<25} {:<8} {}",
                        s.id, name, shell_name, cwd_short, status, s.attached_clients
                    );
                }
            }
        }
        ServerMessage::Error { code, message } => {
            bail!("Error [{}]: {}", code, message);
        }
        _ => bail!("Unexpected response"),
    }

    Ok(())
}

fn cmd_kill(socket_path: &PathBuf, session_id: &str, backend: BackendType) -> Result<()> {
    ensure_server_running(socket_path, backend)?;

    let mut client = Client::new(socket_path)?;
    let response = client.send(&ClientMessage::Kill {
        session_id: session_id.to_string(),
    })?;

    match response {
        ServerMessage::Ok => {
            println!("Session {} killed.", session_id);
        }
        ServerMessage::Error { code, message } => {
            bail!("Error [{}]: {}", code, message);
        }
        _ => bail!("Unexpected response"),
    }

    Ok(())
}

fn cmd_new(
    socket_path: &PathBuf,
    name: Option<String>,
    shell: Option<String>,
    cwd: Option<String>,
    detached: bool,
    backend: BackendType,
) -> Result<()> {
    ensure_server_running(socket_path, backend)?;

    let shell = shell.unwrap_or_else(get_default_shell);
    let cwd = cwd.unwrap_or_else(|| {
        std::env::current_dir()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "/".to_string())
    });

    let (cols, rows) = get_terminal_size();

    let mut client = Client::new(socket_path)?;
    let response = client.send(&ClientMessage::Create {
        name: name.clone(),
        shell: shell.clone(),
        args: vec![],
        cwd: cwd.clone(),
        env: std::env::vars_os()
            .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
            .collect(),
        rows,
        cols,
        backend: Some(backend),
        command: None,
        log_file: None,
        fg_color: None,
        bg_color: None,
        cursor_color: None,
        ansi_colors: None,
        selection_bg_color: None,
        selection_fg_color: None,
        on_exit: ExitPolicy::default(),
        review_secs: None,
    })?;

    match response {
        ServerMessage::Created { session_id } => {
            if detached {
                let display = name.unwrap_or(session_id);
                println!("Created session: {}", display);
            } else {
                drop(client);
                cmd_attach(socket_path, Some(session_id), true, backend)?;
            }
        }
        ServerMessage::Error { code, message } => {
            bail!("Error [{}]: {}", code, message);
        }
        _ => bail!("Unexpected response"),
    }

    Ok(())
}

fn cmd_attach(
    socket_path: &PathBuf,
    session_id: Option<String>,
    force: bool,
    backend: BackendType,
) -> Result<()> {
    ensure_server_running(socket_path, backend)?;

    let session_id = match session_id {
        Some(id) => id,
        None => {
            let mut client = Client::new(socket_path)?;
            let response = client.send(&ClientMessage::List)?;
            match response {
                ServerMessage::Sessions { sessions } => {
                    if sessions.is_empty() {
                        bail!(
                            "No sessions available. Create one with 'vtermrs new' or just 'vtermrs'."
                        );
                    }
                    sessions
                        .iter()
                        .filter(|s| s.alive)
                        .max_by_key(|s| s.last_attached.clone())
                        .or_else(|| sessions.first())
                        .map(|s| s.id.clone())
                        .ok_or_else(|| anyhow::anyhow!("No sessions available"))?
                }
                _ => bail!("Failed to list sessions"),
            }
        }
    };

    let mut client = Client::new(socket_path)?;

    let response = client.send(&ClientMessage::Attach {
        session_id: session_id.clone(),
        force,
        raw: true,
        fg_color: None,
        bg_color: None,
        cursor_color: None,
        ansi_colors: None,
        selection_bg_color: None,
        selection_fg_color: None,
    })?;

    let (session_id, rows, cols) = match response {
        ServerMessage::Attached {
            session_id,
            rows,
            cols,
        } => (session_id, rows, cols),
        ServerMessage::Error { code, message } => {
            bail!("Error [{}]: {}", code, message);
        }
        _ => bail!("Unexpected response"),
    };

    let (term_cols, term_rows) = get_terminal_size();
    if term_rows != rows || term_cols != cols {
        // Use send_no_wait so we do not consume an asynchronous Output or
        // SessionExit message while waiting for Resize's Ok response (H-03).
        let _ = client.send_no_wait(&ClientMessage::Resize {
            session_id: session_id.clone(),
            rows: term_rows,
            cols: term_cols,
        });
    }

    interactive_session(client, &session_id)?;

    Ok(())
}

/// Undo the modes a program in the session may have set on the host terminal:
/// alternate screen, mouse, focus, paste, cursor keys, cursor and colors.
/// Every reset is a no-op when the mode is off, so this can run repeatedly.
fn leave_inner_terminal_modes() {
    let mut stdout = std::io::stdout();
    let _ = stdout.write_all(
        b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?1016l\
          \x1b[?1004l\x1b[?2004l\x1b[?1l\x1b>\x1b[0m\x1b[?1047l\x1b[0 q\x1b[?25h\
          \x1b7\x1b[?6l\x1b[r\x1b8\x1b[?7h",
    );
    let _ = stdout.flush();
}

#[cfg(unix)]
fn interactive_session(client: Client, session_id: &str) -> Result<()> {
    use std::os::fd::BorrowedFd;

    eprint!(
        "[vtermrs] Attached to session {}. Press Ctrl+B d to detach.\r\n",
        session_id
    );

    let stdin_fd = 0i32;
    let stdin_borrowed = unsafe { BorrowedFd::borrow_raw(stdin_fd) };

    let original_termios = nix::sys::termios::tcgetattr(&stdin_borrowed)?;

    let mut raw_termios = original_termios.clone();
    nix::sys::termios::cfmakeraw(&mut raw_termios);
    nix::sys::termios::tcsetattr(
        &stdin_borrowed,
        nix::sys::termios::SetArg::TCSANOW,
        &raw_termios,
    )?;

    // Push baseline Kitty keyboard mode (0) on host terminal so any Kitty mode
    // activated during the session is cleanly popped on detach/exit.
    {
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(b"\x1b[>0u");
        let _ = stdout.flush();
    }

    // Do NOT set O_NONBLOCK on stdin_fd: on a TTY stdin and stdout share the same
    // open file description, so setting O_NONBLOCK on stdin makes stdout non-blocking
    // and causes stdout.write_all() to fail with WouldBlock and drop output (R14-H06).
    // run_interactive_loop uses poll(POLLIN) before reading stdin_fd.
    let result = run_interactive_loop(client, session_id);

    leave_inner_terminal_modes();
    {
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(b"\x1b[<u");
        let _ = stdout.flush();
    }

    let stdin_borrowed = unsafe { BorrowedFd::borrow_raw(stdin_fd) };
    let _ = nix::sys::termios::tcsetattr(
        &stdin_borrowed,
        nix::sys::termios::SetArg::TCSANOW,
        &original_termios,
    );

    result
}

const MAX_CLI_IN_FLIGHT_INPUTS: usize = 64;

struct CliInputTracker {
    next_seq: u64,
    in_flight: std::collections::BTreeMap<u64, Vec<u8>>,
    /// Keyed by original sequence number so consecutive or repeated `PTY_BUSY`
    /// rejections always resend in exact original byte order (R27-H02).
    retry_queue: std::collections::BTreeMap<u64, Vec<u8>>,
    retry_after: Option<std::time::Instant>,
}

impl CliInputTracker {
    fn new() -> Self {
        Self {
            next_seq: 1,
            in_flight: std::collections::BTreeMap::new(),
            retry_queue: std::collections::BTreeMap::new(),
            retry_after: None,
        }
    }

    fn has_pending(&self) -> bool {
        !self.in_flight.is_empty() || !self.retry_queue.is_empty()
    }

    fn register_sent(&mut self, data: Vec<u8>) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1).max(1);
        self.in_flight.insert(seq, data);
        seq
    }

    fn register_retry(&mut self, orig_seq: u64, data: Vec<u8>) -> u64 {
        self.in_flight.insert(orig_seq, data);
        orig_seq
    }

    fn has_credit(&self) -> bool {
        self.in_flight.len() < MAX_CLI_IN_FLIGHT_INPUTS
    }

    fn take_ready_retry(&mut self) -> Option<(u64, Vec<u8>)> {
        if !self.has_credit() || self.retry_queue.is_empty() {
            return None;
        }
        if let Some(deadline) = self.retry_after {
            if std::time::Instant::now() < deadline {
                return None;
            }
        }
        self.retry_after = None;
        self.retry_queue.pop_first()
    }

    fn on_input_ack(&mut self, seq: Option<u64>) {
        if let Some(s) = seq {
            self.in_flight.remove(&s);
        } else if let Some(first_key) = self.in_flight.keys().next().copied() {
            self.in_flight.remove(&first_key);
        }
    }

    fn on_input_rejected(&mut self, code: &str, message: &str, seq: Option<u64>) {
        let rejected = if let Some(s) = seq {
            self.in_flight.remove(&s).map(|chunk| (s, chunk))
        } else if let Some(first_key) = self.in_flight.keys().next().copied() {
            self.in_flight.remove(&first_key).map(|chunk| (first_key, chunk))
        } else {
            None
        };
        if code == "PTY_BUSY" {
            if let Some((orig_seq, chunk)) = rejected {
                // Key by original sequence number so retries always fire in strict FIFO order (R27-H02).
                self.retry_queue.insert(orig_seq, chunk);
                self.retry_after =
                    Some(std::time::Instant::now() + Duration::from_millis(25));
                return;
            }
        }
        let mut stderr = std::io::stderr();
        let _ = stderr.write_all(
            format!("\r\n[vtermrs] Server error [{}]: {}\r\n", code, message).as_bytes(),
        );
        let _ = stderr.flush();
    }
}

/// Streaming filter for CLI `Ctrl+B d` detach sequences across arbitrary read
/// boundaries, supporting both legacy (`0x02 d`) and Kitty CSI-u (`\x1b[98;5u` /
/// `\x1b[98;5:1u` followed by `d` / `\x1b[100u` / `\x1b[100;1u` / `\x1b[100;1:1u`).
/// Preserves exact original bytes when a prefix or follow-up key does not match detach.
#[derive(Default)]
struct DetachEscapeFilter {
    pending_ctrl_b: Option<Vec<u8>>,
    partial: Vec<u8>,
    partial_since: Option<std::time::Instant>,
}

impl DetachEscapeFilter {
    const KITTY_CTRL_B_SEQS: &'static [&'static [u8]] = &[b"\x1b[98;5u", b"\x1b[98;5:1u"];
    const KITTY_D_SEQS: &'static [&'static [u8]] =
        &[b"\x1b[100u", b"\x1b[100;1u", b"\x1b[100;1:1u"];

    fn feed_byte(&mut self, b: u8, out: &mut Vec<u8>) -> bool {
        if !self.partial.is_empty() || b == 0x1b {
            if self.partial.is_empty() {
                self.partial_since = Some(std::time::Instant::now());
            }
            self.partial.push(b);
            let candidates = if self.pending_ctrl_b.is_some() {
                Self::KITTY_D_SEQS
            } else {
                Self::KITTY_CTRL_B_SEQS
            };
            if candidates.iter().any(|seq| *seq == self.partial.as_slice()) {
                self.partial_since = None;
                if self.pending_ctrl_b.is_some() {
                    self.pending_ctrl_b = None;
                    self.partial.clear();
                    return true;
                } else {
                    self.pending_ctrl_b = Some(std::mem::take(&mut self.partial));
                    return false;
                }
            }
            if candidates
                .iter()
                .any(|seq| seq.starts_with(self.partial.as_slice()))
            {
                return false;
            }
            // Mismatch: flush original buffered bytes without corrupting Kitty sequences,
            // then re-feed the mismatched bytes so nested ESC / Ctrl+B sequences still match.
            self.partial_since = None;
            if let Some(cb) = self.pending_ctrl_b.take() {
                out.extend_from_slice(&cb);
                let rejected = std::mem::take(&mut self.partial);
                for rb in rejected {
                    if self.feed_byte(rb, out) {
                        return true;
                    }
                }
            } else {
                let first = self.partial[0];
                let tail = self.partial[1..].to_vec();
                self.partial.clear();
                out.push(first);
                for tb in tail {
                    if self.feed_byte(tb, out) {
                        return true;
                    }
                }
            }
            return false;
        }

        if let Some(cb) = self.pending_ctrl_b.take() {
            if b == b'd' {
                return true;
            } else if b == 0x02 {
                out.extend_from_slice(&cb);
                self.pending_ctrl_b = Some(vec![0x02]);
            } else {
                out.extend_from_slice(&cb);
                out.push(b);
            }
        } else if b == 0x02 {
            self.pending_ctrl_b = Some(vec![0x02]);
        } else {
            out.push(b);
        }
        false
    }

    fn filter(&mut self, data: &[u8]) -> (Vec<u8>, bool) {
        let mut out = Vec::with_capacity(
            data.len()
                + self.partial.len()
                + self.pending_ctrl_b.as_ref().map_or(0, Vec::len),
        );
        for &b in data {
            if self.feed_byte(b, &mut out) {
                return (out, true);
            }
        }
        (out, false)
    }

    fn has_partial(&self) -> bool {
        !self.partial.is_empty()
    }

    /// Flush buffered partial ESC bytes (and any preceding pending Ctrl+B) once
    /// the applicable timeout has elapsed:
    /// - Bare `Esc` (`partial.len() == 1`): short `bare_esc_timeout` (e.g. 30ms)
    ///   so Vim/fzf/TUI mode switching feels instant.
    /// - In-progress CSI sequence (`partial.len() > 1`, e.g. `\x1b[98;`): longer
    ///   `csi_timeout` (e.g. 500ms) so slow/SSH links splitting Kitty CSI-u bytes
    ///   across >30ms never leak the prefix or break detach.
    fn flush_expired_partial(
        &mut self,
        bare_esc_timeout: Duration,
        csi_timeout: Duration,
    ) -> Vec<u8> {
        if self.partial.is_empty() {
            return Vec::new();
        }
        let limit = if self.partial.len() == 1 {
            bare_esc_timeout
        } else {
            csi_timeout
        };
        let expired = self
            .partial_since
            .map_or(true, |since| since.elapsed() >= limit);
        if !expired {
            return Vec::new();
        }
        self.partial_since = None;
        let mut out = Vec::new();
        if let Some(cb) = self.pending_ctrl_b.take() {
            out.extend_from_slice(&cb);
        }
        out.extend(self.partial.drain(..));
        out
    }

    fn flush_pending(&mut self) -> Vec<u8> {
        self.partial_since = None;
        let mut out = Vec::new();
        if let Some(cb) = self.pending_ctrl_b.take() {
            out.extend_from_slice(&cb);
        }
        out.extend(self.partial.drain(..));
        out
    }
}

fn process_cli_server_bytes(
    bytes: &[u8],
    line_buf: &mut Vec<u8>,
    tracker: &mut CliInputTracker,
) -> bool {
    for &byte in bytes {
        if byte == b'\n' {
            if let Ok(line) = std::str::from_utf8(line_buf) {
                if let Ok(msg) = serde_json::from_str::<ServerMessage>(line) {
                    match msg {
                        ServerMessage::Output { data } => {
                            let mut stdout = std::io::stdout();
                            let _ = stdout.write_all(&data);
                            let _ = stdout.flush();
                        }
                        ServerMessage::InputAck { seq } => {
                            tracker.on_input_ack(seq);
                        }
                        ServerMessage::InputRejected { code, message, seq } => {
                            tracker.on_input_rejected(&code, &message, seq);
                        }
                        ServerMessage::Error { code, message } => {
                            let mut stderr = std::io::stderr();
                            let _ = stderr.write_all(
                                format!("\r\n[vtermrs] Server error [{}]: {}\r\n", code, message)
                                    .as_bytes(),
                            );
                            let _ = stderr.flush();
                        }
                        ServerMessage::SessionExit { .. } => {
                            leave_inner_terminal_modes();
                            let mut stdout = std::io::stdout();
                            let _ = stdout.write_all(b"\r\n[vtermrs] Session exited.\r\n");
                            let _ = stdout.flush();
                            line_buf.clear();
                            return true;
                        }
                        ServerMessage::Frame { .. } => {
                            // CLI doesn't use Frame messages
                        }
                        _ => {}
                    }
                }
            }
            line_buf.clear();
        } else {
            line_buf.push(byte);
        }
    }
    false
}

#[cfg(unix)]
fn flush_cli_write_queue(
    stream: &mut IpcStream,
    queue: &mut std::collections::VecDeque<u8>,
) -> Result<()> {
    while !queue.is_empty() {
        let (front, _) = queue.as_slices();
        if front.is_empty() {
            queue.make_contiguous();
            continue;
        }
        match stream.write(front) {
            Ok(0) => bail!("Server socket closed during write"),
            Ok(n) => {
                queue.drain(..n);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn enqueue_cli_message(
    stream: &mut IpcStream,
    queue: &mut std::collections::VecDeque<u8>,
    msg: &ClientMessage,
) -> Result<()> {
    let json = serde_json::to_string(msg)?;
    queue.extend(json.as_bytes());
    queue.push_back(b'\n');
    flush_cli_write_queue(stream, queue)
}

#[cfg(unix)]
fn run_interactive_loop(client: Client, session_id: &str) -> Result<()> {
    use std::os::unix::io::AsRawFd;

    let session_id_owned = session_id.to_string();
    // Preserve any unread bytes already buffered inside BufReader (e.g. early
    // Output or SessionExit arriving right after Attached) before switching to
    // raw non-blocking reads on `stream` (H-03).
    let buffered_initial = client.reader.buffer().to_vec();
    drop(client.reader);
    let mut stream = client.stream;

    stream.set_nonblocking(true)?;

    let stream_fd = stream.as_raw_fd();
    let stdin_fd = 0i32;

    let mut read_buf = [0u8; 8192];
    let mut line_buf = Vec::with_capacity(4096);
    let mut write_queue: std::collections::VecDeque<u8> = std::collections::VecDeque::new();
    let mut input_tracker = CliInputTracker::new();
    let mut input_buf = [0u8; 1024];
    let mut detach_filter = DetachEscapeFilter::default();
    let mut stdin_closed = false;

    setup_sigwinch_handler_simple(&session_id_owned);

    if !buffered_initial.is_empty()
        && process_cli_server_bytes(&buffered_initial, &mut line_buf, &mut input_tracker)
    {
        return Ok(());
    }

    // Bound non-blocking CLI write queue AND in-flight unacknowledged Input
    // messages (credit window 64 < server's 256-slot PTY queue) so stdin
    // backpressure prevents PTY_BUSY drops and preserves input order (R14-H05, R25-H02, R26-H01).
    const MAX_CLI_WRITE_QUEUE_BYTES: usize = 256 * 1024;
    loop {
        // Check SIGWINCH on every iteration, not only on poll() EINTR (M19).
        if RESIZE_FLAG.swap(false, Ordering::SeqCst) {
            let (cols, rows) = get_terminal_size();
            enqueue_cli_message(
                &mut stream,
                &mut write_queue,
                &ClientMessage::Resize {
                    session_id: session_id_owned.clone(),
                    rows,
                    cols,
                },
            )?;
        }

        while write_queue.len() < MAX_CLI_WRITE_QUEUE_BYTES {
            let Some((orig_seq, retry_data)) = input_tracker.take_ready_retry() else {
                break;
            };
            let seq = input_tracker.register_retry(orig_seq, retry_data.clone());
            enqueue_cli_message(
                &mut stream,
                &mut write_queue,
                &ClientMessage::Input {
                    session_id: session_id_owned.clone(),
                    data: retry_data,
                    seq: Some(seq),
                },
            )?;
        }

        if stdin_closed
            && write_queue.is_empty()
            && input_tracker.in_flight.is_empty()
            && input_tracker.retry_queue.is_empty()
        {
            break;
        }

        let can_read_stdin = !stdin_closed
            && write_queue.len() < MAX_CLI_WRITE_QUEUE_BYTES
            && input_tracker.retry_queue.is_empty()
            && input_tracker.has_credit();
        if can_read_stdin {
            let expired = detach_filter
                .flush_expired_partial(Duration::from_millis(30), Duration::from_millis(500));
            if !expired.is_empty() {
                let seq = input_tracker.register_sent(expired.clone());
                enqueue_cli_message(
                    &mut stream,
                    &mut write_queue,
                    &ClientMessage::Input {
                        session_id: session_id_owned.clone(),
                        data: expired,
                        seq: Some(seq),
                    },
                )?;
            }
        }
        let poll_timeout_ms = if !input_tracker.retry_queue.is_empty()
            || detach_filter.has_partial()
        {
            15
        } else {
            100
        };
        let mut poll_fds = [
            libc::pollfd {
                fd: if can_read_stdin { stdin_fd } else { -1 },
                events: if can_read_stdin { libc::POLLIN } else { 0 },
                revents: 0,
            },
            libc::pollfd {
                fd: stream_fd,
                events: libc::POLLIN
                    | if !write_queue.is_empty() {
                        libc::POLLOUT
                    } else {
                        0
                    },
                revents: 0,
            },
        ];

        let poll_result = unsafe { libc::poll(poll_fds.as_mut_ptr(), 2, poll_timeout_ms) };

        if poll_result < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                if RESIZE_FLAG.swap(false, Ordering::SeqCst) {
                    let (cols, rows) = get_terminal_size();
                    enqueue_cli_message(
                        &mut stream,
                        &mut write_queue,
                        &ClientMessage::Resize {
                            session_id: session_id_owned.clone(),
                            rows,
                            cols,
                        },
                    )?;
                }
                continue;
            }
            break;
        }

        if poll_fds[1].revents & libc::POLLOUT != 0 {
            if flush_cli_write_queue(&mut stream, &mut write_queue).is_err() {
                break;
            }
        }

        if poll_fds[1].revents & libc::POLLIN != 0 {
            let mut saw_eof_or_err = false;
            // Drain all available bytes before handling POLLHUP so >8KB trailing
            // server output is never lost when POLLIN and POLLHUP arrive together.
            loop {
                match stream.read(&mut read_buf) {
                    Ok(0) => {
                        saw_eof_or_err = true;
                        break;
                    }
                    Ok(n) => {
                        if process_cli_server_bytes(
                            &read_buf[..n],
                            &mut line_buf,
                            &mut input_tracker,
                        ) {
                            return Ok(());
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        saw_eof_or_err = true;
                        break;
                    }
                }
            }
            if saw_eof_or_err {
                break;
            }
        }

        if poll_fds[1].revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            break;
        }

        if poll_fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            let n = if poll_fds[0].revents & libc::POLLIN != 0 {
                unsafe {
                    libc::read(
                        stdin_fd,
                        input_buf.as_mut_ptr() as *mut libc::c_void,
                        input_buf.len(),
                    )
                }
            } else {
                0
            };

            if n > 0 {
                let data = &input_buf[..n as usize];
                let (forward, should_detach) = detach_filter.filter(data);

                if !forward.is_empty() {
                    let seq = input_tracker.register_sent(forward.clone());
                    enqueue_cli_message(
                        &mut stream,
                        &mut write_queue,
                        &ClientMessage::Input {
                            session_id: session_id_owned.clone(),
                            data: forward,
                            seq: Some(seq),
                        },
                    )?;
                }

                if should_detach {
                    // Wait up to 200ms while still draining server ACKs/retries and
                    // write_queue so preceding input (including PTY_BUSY retries) settles
                    // before sending Detach.
                    let settle_deadline = std::time::Instant::now() + Duration::from_millis(200);
                    while (input_tracker.has_pending() || !write_queue.is_empty())
                        && std::time::Instant::now() < settle_deadline
                    {
                        while let Some((orig_seq, retry_data)) = input_tracker.take_ready_retry() {
                            let new_seq = input_tracker.register_retry(orig_seq, retry_data.clone());
                            let _ = enqueue_cli_message(
                                &mut stream,
                                &mut write_queue,
                                &ClientMessage::Input {
                                    session_id: session_id_owned.clone(),
                                    data: retry_data,
                                    seq: Some(new_seq),
                                },
                            );
                        }
                        if !write_queue.is_empty()
                            && flush_cli_write_queue(&mut stream, &mut write_queue).is_err()
                        {
                            break;
                        }
                        let mut pfd = libc::pollfd {
                            fd: stream.as_raw_fd(),
                            events: libc::POLLIN
                                | if write_queue.is_empty() {
                                    0
                                } else {
                                    libc::POLLOUT
                                },
                            revents: 0,
                        };
                        let prc = unsafe { libc::poll(&mut pfd, 1, 10) };
                        if prc > 0 && (pfd.revents & libc::POLLIN != 0) {
                            loop {
                                match stream.read(&mut read_buf) {
                                    Ok(0) => break,
                                    Ok(rn) => {
                                        if process_cli_server_bytes(
                                            &read_buf[..rn],
                                            &mut line_buf,
                                            &mut input_tracker,
                                        ) {
                                            return Ok(());
                                        }
                                    }
                                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                                    Err(_) => break,
                                }
                            }
                        }
                    }

                    // First, so the message lands on the main screen.
                    leave_inner_terminal_modes();
                    let mut stdout = std::io::stdout();
                    let _ = stdout.write_all(
                        format!(
                            "\r\n[vtermrs] Detached from session {}.\r\n",
                            session_id_owned
                        )
                        .as_bytes(),
                    );
                    let _ = stdout.flush();

                    let _ = enqueue_cli_message(
                        &mut stream,
                        &mut write_queue,
                        &ClientMessage::Detach {
                            session_id: session_id_owned.clone(),
                        },
                    );
                    // Drain Detach message within a 200ms budget before closing.
                    let deadline = std::time::Instant::now() + Duration::from_millis(200);
                    while !write_queue.is_empty() && std::time::Instant::now() < deadline {
                        if flush_cli_write_queue(&mut stream, &mut write_queue).is_err() {
                            break;
                        }
                        if !write_queue.is_empty() {
                            let mut pfd = libc::pollfd {
                                fd: stream.as_raw_fd(),
                                events: libc::POLLOUT,
                                revents: 0,
                            };
                            let _ = unsafe { libc::poll(&mut pfd, 1, 20) };
                        }
                    }
                    return Ok(());
                }
            } else if n < 0 {
                let kind = std::io::Error::last_os_error().kind();
                if kind != std::io::ErrorKind::Interrupted
                    && kind != std::io::ErrorKind::WouldBlock
                {
                    let trailing = detach_filter.flush_pending();
                    if !trailing.is_empty() {
                        let seq = input_tracker.register_sent(trailing.clone());
                        let _ = enqueue_cli_message(
                            &mut stream,
                            &mut write_queue,
                            &ClientMessage::Input {
                                session_id: session_id_owned.clone(),
                                data: trailing,
                                seq: Some(seq),
                            },
                        );
                    }
                    stdin_closed = true;
                }
            } else {
                let trailing = detach_filter.flush_pending();
                if !trailing.is_empty() {
                    let seq = input_tracker.register_sent(trailing.clone());
                    let _ = enqueue_cli_message(
                        &mut stream,
                        &mut write_queue,
                        &ClientMessage::Input {
                            session_id: session_id_owned.clone(),
                            data: trailing,
                            seq: Some(seq),
                        },
                    );
                }
                stdin_closed = true;
            }
        }
    }

    Ok(())
}

#[cfg(unix)]
fn setup_sigwinch_handler_simple(session_id: &str) {
    unsafe {
        RESIZE_SESSION_ID = Some(session_id.to_string());
        libc::signal(libc::SIGWINCH, handle_sigwinch as *const () as usize);
    }
}

#[cfg(unix)]
static RESIZE_FLAG: AtomicBool = AtomicBool::new(false);
#[cfg(unix)]
static mut RESIZE_SESSION_ID: Option<String> = None;

#[cfg(unix)]
extern "C" fn handle_sigwinch(_: i32) {
    RESIZE_FLAG.store(true, Ordering::SeqCst);
}

#[cfg(windows)]
mod windows_console {
    use std::ffi::c_void;

    pub type Handle = *mut c_void;
    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const INVALID_HANDLE_VALUE: isize = -1;

    const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
    const ENABLE_LINE_INPUT: u32 = 0x0002;
    const ENABLE_ECHO_INPUT: u32 = 0x0004;
    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

    #[repr(C)]
    struct Coord {
        x: i16,
        y: i16,
    }

    #[repr(C)]
    struct SmallRect {
        left: i16,
        top: i16,
        right: i16,
        bottom: i16,
    }

    #[repr(C)]
    struct ConsoleScreenBufferInfo {
        dw_size: Coord,
        dw_cursor_position: Coord,
        w_attributes: u16,
        sr_window: SmallRect,
        dw_maximum_window_size: Coord,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> Handle;
        fn GetConsoleMode(h_console_handle: Handle, lp_mode: *mut u32) -> i32;
        fn SetConsoleMode(h_console_handle: Handle, dw_mode: u32) -> i32;
        fn GetConsoleScreenBufferInfo(
            h_console_output: Handle,
            lp_console_screen_buffer_info: *mut ConsoleScreenBufferInfo,
        ) -> i32;
        fn CancelIoEx(h_file: Handle, lp_overlapped: *mut c_void) -> i32;
    }

    pub fn console_size() -> Option<(u16, u16)> {
        unsafe {
            let h_out = GetStdHandle(STD_OUTPUT_HANDLE);
            if h_out.is_null() || (h_out as isize) == INVALID_HANDLE_VALUE {
                return None;
            }
            let mut info = std::mem::zeroed::<ConsoleScreenBufferInfo>();
            if GetConsoleScreenBufferInfo(h_out, &mut info) != 0 {
                let cols = (info.sr_window.right - info.sr_window.left + 1).max(1) as u16;
                let rows = (info.sr_window.bottom - info.sr_window.top + 1).max(1) as u16;
                Some((cols, rows))
            } else {
                None
            }
        }
    }

    pub fn stdin_handle() -> Option<Handle> {
        let h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        if h.is_null() || (h as isize) == INVALID_HANDLE_VALUE {
            None
        } else {
            Some(h)
        }
    }

    pub fn cancel_stdin_io(handle_raw: usize) {
        if handle_raw != 0 {
            unsafe {
                let _ = CancelIoEx(handle_raw as Handle, std::ptr::null_mut());
            }
        }
    }

    /// RAII guard that enables raw + Virtual Terminal input/output modes on Windows
    /// console handles and restores the original modes on drop (R26-H03).
    pub struct ConsoleModeGuard {
        stdin_handle: Option<Handle>,
        orig_in_mode: u32,
        stdout_handle: Option<Handle>,
        orig_out_mode: u32,
    }

    impl ConsoleModeGuard {
        pub fn enter_raw_vt() -> Self {
            let mut guard = Self {
                stdin_handle: None,
                orig_in_mode: 0,
                stdout_handle: None,
                orig_out_mode: 0,
            };
            unsafe {
                let h_in = GetStdHandle(STD_INPUT_HANDLE);
                if !h_in.is_null() && (h_in as isize) != INVALID_HANDLE_VALUE {
                    let mut mode = 0u32;
                    if GetConsoleMode(h_in, &mut mode) != 0 {
                        let raw_mode = (mode
                            & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT))
                            | ENABLE_VIRTUAL_TERMINAL_INPUT;
                        if SetConsoleMode(h_in, raw_mode) != 0 {
                            guard.stdin_handle = Some(h_in);
                            guard.orig_in_mode = mode;
                        }
                    }
                }
                let h_out = GetStdHandle(STD_OUTPUT_HANDLE);
                if !h_out.is_null() && (h_out as isize) != INVALID_HANDLE_VALUE {
                    let mut mode = 0u32;
                    if GetConsoleMode(h_out, &mut mode) != 0 {
                        let vt_mode = mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
                        if SetConsoleMode(h_out, vt_mode) != 0 {
                            guard.stdout_handle = Some(h_out);
                            guard.orig_out_mode = mode;
                        }
                    }
                }
            }
            guard
        }
    }

    impl Drop for ConsoleModeGuard {
        fn drop(&mut self) {
            super::leave_inner_terminal_modes();
            unsafe {
                if let Some(h_in) = self.stdin_handle {
                    let _ = SetConsoleMode(h_in, self.orig_in_mode);
                }
                if let Some(h_out) = self.stdout_handle {
                    let _ = SetConsoleMode(h_out, self.orig_out_mode);
                }
            }
        }
    }
}

#[cfg(windows)]
fn interactive_session(client: Client, session_id: &str) -> Result<()> {
    let _console_guard = windows_console::ConsoleModeGuard::enter_raw_vt();
    let buffered_initial = client.reader.buffer().to_vec();
    drop(client.reader);
    let mut read_stream = client.stream.try_clone()?;
    let write_stream = Arc::new(parking_lot::Mutex::new(client.stream));
    let session_id_owned = session_id.to_string();
    let running = Arc::new(AtomicBool::new(true));
    let input_tracker = Arc::new(parking_lot::Mutex::new(CliInputTracker::new()));
    let stdin_handle_raw = windows_console::stdin_handle()
        .map(|h| h as usize)
        .unwrap_or(0);

    let running_reader = Arc::clone(&running);
    let tracker_reader = Arc::clone(&input_tracker);
    let reader_handle = thread::spawn(move || {
        let mut line_buf = Vec::with_capacity(4096);
        if !buffered_initial.is_empty()
            && process_cli_server_bytes(&buffered_initial, &mut line_buf, &mut tracker_reader.lock())
        {
            running_reader.store(false, Ordering::Release);
            windows_console::cancel_stdin_io(stdin_handle_raw);
            return;
        }
        let mut read_buf = [0u8; 8192];
        loop {
            match read_stream.read(&mut read_buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if process_cli_server_bytes(
                        &read_buf[..n],
                        &mut line_buf,
                        &mut tracker_reader.lock(),
                    ) {
                        break;
                    }
                }
            }
        }
        // Wake and release any pending stdin read so the CLI exits immediately
        // when the server sends SessionExit or closes the connection (R26-H02).
        running_reader.store(false, Ordering::Release);
        windows_console::cancel_stdin_io(stdin_handle_raw);
    });

    // Separate blocking stdin reader from the sender/retry loop via a bounded
    // channel so PTY_BUSY retries fire automatically within 25ms even while
    // stdin is idle (R27-H03), and interactive_session exits immediately on
    // SessionExit driven by reader_handle (R26-H02).
    let (stdin_tx, stdin_rx) = bounded::<Vec<u8>>(32);
    let running_stdin = Arc::clone(&running);
    let _stdin_handle = thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut input_buf = [0u8; 1024];
        while running_stdin.load(Ordering::Acquire) {
            match stdin.read(&mut input_buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if !running_stdin.load(Ordering::Acquire) {
                        break;
                    }
                    if stdin_tx.send(input_buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let shutdown_stream = write_stream.lock().try_clone().ok();
    let _ = write_stream
        .lock()
        .set_write_timeout(Some(Duration::from_secs(2)));
    let running_sender = Arc::clone(&running);
    let tracker_sender = Arc::clone(&input_tracker);
    let write_stream_sender = Arc::clone(&write_stream);
    let sender_handle = thread::spawn(move || {
        let mut detach_filter = DetachEscapeFilter::default();
        let mut stdin_closed = false;
        let mut last_size = get_terminal_size();
        let mut last_size_check = std::time::Instant::now();
        let send_input_chunk = |seq: u64, chunk: Vec<u8>| -> bool {
            let Ok(json) = serde_json::to_string(&ClientMessage::Input {
                session_id: session_id_owned.clone(),
                data: chunk,
                seq: Some(seq),
            }) else {
                return false;
            };
            let mut ws = write_stream_sender.lock();
            ws.write_all(json.as_bytes()).is_ok()
                && ws.write_all(b"\n").is_ok()
                && ws.flush().is_ok()
        };

        while running_sender.load(Ordering::Acquire) {
            // Poll Windows console dimensions periodically and forward Resize
            // events to the server so ConPTY & TUI apps track window resizes.
            if last_size_check.elapsed() >= Duration::from_millis(200) {
                last_size_check = std::time::Instant::now();
                let current_size = get_terminal_size();
                if current_size != last_size {
                    last_size = current_size;
                    if let Ok(json) = serde_json::to_string(&ClientMessage::Resize {
                        session_id: session_id_owned.clone(),
                        rows: current_size.1,
                        cols: current_size.0,
                    }) {
                        let mut ws = write_stream_sender.lock();
                        let _ = ws.write_all(json.as_bytes());
                        let _ = ws.write_all(b"\n");
                        let _ = ws.flush();
                    }
                }
            }
            // Drain any ready PTY_BUSY retries first in strict original seq order.
            loop {
                let next_retry = {
                    let mut t = tracker_sender.lock();
                    t.take_ready_retry().map(|(orig_seq, chunk)| {
                        let seq = t.register_retry(orig_seq, chunk.clone());
                        (seq, chunk)
                    })
                };
                match next_retry {
                    Some((seq, chunk)) => {
                        if !send_input_chunk(seq, chunk) {
                            let _ = write_stream_sender
                                .lock()
                                .shutdown(std::net::Shutdown::Both);
                            return;
                        }
                    }
                    None => break,
                }
            }

            if stdin_closed {
                let trailing = detach_filter.flush_pending();
                if !trailing.is_empty() {
                    let seq = tracker_sender.lock().register_sent(trailing.clone());
                    if !send_input_chunk(seq, trailing) {
                        let _ = write_stream_sender
                            .lock()
                            .shutdown(std::net::Shutdown::Both);
                        break;
                    }
                }
                let all_acked = {
                    let t = tracker_sender.lock();
                    t.in_flight.is_empty() && t.retry_queue.is_empty()
                };
                if all_acked {
                    // Close socket once stdin EOF and all in-flight inputs have settled
                    // so reader_handle exits instead of blocking forever.
                    let _ = write_stream_sender
                        .lock()
                        .shutdown(std::net::Shutdown::Both);
                    break;
                }
                thread::sleep(Duration::from_millis(10));
                continue;
            }

            let can_read_new = {
                let t = tracker_sender.lock();
                t.retry_queue.is_empty() && t.has_credit()
            };
            if !can_read_new {
                thread::sleep(Duration::from_millis(10));
                continue;
            }

            let expired = detach_filter
                .flush_expired_partial(Duration::from_millis(30), Duration::from_millis(500));
            if !expired.is_empty() {
                let seq = tracker_sender.lock().register_sent(expired.clone());
                if !send_input_chunk(seq, expired) {
                    let _ = write_stream_sender
                        .lock()
                        .shutdown(std::net::Shutdown::Both);
                    break;
                }
            }

            match stdin_rx.recv_timeout(Duration::from_millis(15)) {
                Ok(data) => {
                    if !running_sender.load(Ordering::Acquire) {
                        break;
                    }
                    let (forward, should_detach) = detach_filter.filter(&data);
                    if !forward.is_empty() {
                        let seq = tracker_sender.lock().register_sent(forward.clone());
                        if !send_input_chunk(seq, forward) {
                            let _ = write_stream_sender
                                .lock()
                                .shutdown(std::net::Shutdown::Both);
                            break;
                        }
                    }
                    if should_detach {
                        // Wait briefly (up to 200ms) for any in-flight input ACKs while
                        // still pumping due PTY_BUSY retries on this sender thread.
                        let ack_deadline =
                            std::time::Instant::now() + Duration::from_millis(200);
                        while tracker_sender.lock().has_pending()
                            && std::time::Instant::now() < ack_deadline
                        {
                            while let Some((orig_seq, retry_data)) = {
                                let mut tr = tracker_sender.lock();
                                tr.take_ready_retry()
                                    .map(|(os, d)| (tr.register_retry(os, d.clone()), d))
                            } {
                                if !send_input_chunk(orig_seq, retry_data) {
                                    break;
                                }
                            }
                            if tracker_sender.lock().has_pending() {
                                thread::sleep(Duration::from_millis(5));
                            }
                        }
                        let mut stdout = std::io::stdout();
                        let _ = stdout.write_all(
                            format!(
                                "\r\n[vtermrs] Detached from session {}.\r\n",
                                session_id_owned
                            )
                            .as_bytes(),
                        );
                        let _ = stdout.flush();
                        if let Ok(json) = serde_json::to_string(&ClientMessage::Detach {
                            session_id: session_id_owned.clone(),
                        }) {
                            let mut ws = write_stream_sender.lock();
                            let _ = ws.write_all(json.as_bytes());
                            let _ = ws.write_all(b"\n");
                            let _ = ws.flush();
                            let _ = ws.shutdown(std::net::Shutdown::Both);
                        }
                        running_sender.store(false, Ordering::Release);
                        break;
                    }
                }
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    // Keep sender alive until all in-flight and retry inputs settle (R28-H02).
                    stdin_closed = true;
                }
            }
        }
    });

    let _ = reader_handle.join();
    running.store(false, Ordering::Release);
    // Shut down via cloned handle without locking write_stream so a blocked
    // write_all in sender_handle cannot deadlock shutdown.
    if let Some(s) = shutdown_stream {
        let _ = s.shutdown(std::net::Shutdown::Both);
    } else if let Some(ws) = write_stream.try_lock() {
        let _ = ws.shutdown(std::net::Shutdown::Both);
    }
    let _ = sender_handle.join();
    Ok(())
}

fn run_server_foreground(socket_path: PathBuf, backend: BackendType) -> Result<()> {
    let server = Server::new(socket_path.clone(), backend);

    let socket_path_clone = socket_path.clone();
    ctrlc::set_handler(move || {
        eprintln!("\n[vtermrs] Shutting down...");
        let _ = std::fs::remove_file(&socket_path_clone);
        std::process::exit(0);
    })?;

    server.run()
}

fn run_server_daemon(socket_path: PathBuf, backend: BackendType) -> Result<()> {
    if server_is_running(&socket_path) {
        println!("Server is already running at {}", socket_path.display());
        return Ok(());
    }

    #[cfg(unix)]
    {
        use daemonize::Daemonize;

        let daemonize = Daemonize::new().working_directory("/tmp").umask(0o077);

        match daemonize.start() {
            Ok(_) => {
                let server = Server::new(socket_path, backend);
                server.run()
            }
            Err(e) => bail!("Failed to daemonize: {}", e),
        }
    }

    #[cfg(windows)]
    {
        ensure_server_running(&socket_path, backend)
    }
}

fn main() -> Result<()> {
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }

    let cli = Cli::parse();
    let socket_path = get_socket_path();
    let backend = cli.backend;

    if cli.daemon {
        return run_server_daemon(socket_path, backend);
    }

    match cli.command {
        Some(Commands::List) => cmd_list(&socket_path, backend),
        Some(Commands::Attach { session, force }) => {
            cmd_attach(&socket_path, session, force, backend)
        }
        Some(Commands::New {
            name,
            shell,
            cwd,
            detached,
        }) => cmd_new(&socket_path, name, shell, cwd, detached, backend),
        Some(Commands::Kill { session }) => cmd_kill(&socket_path, &session, backend),
        Some(Commands::Server) => run_server_foreground(socket_path, backend),
        None => cmd_new(&socket_path, None, None, None, false, backend),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn test_exit_code_of_signals_and_plain_exits() {
        for (command, code) in [
            ("kill -TERM $$", 143),
            ("kill -KILL $$", 137),
            ("kill -HUP $$", 129),
            ("exit 7", 7),
            ("exit 0", 0),
        ] {
            let status = std::process::Command::new("/bin/sh")
                .args(["-c", command])
                .status()
                .unwrap();
            assert_eq!(exit_code_of(&status.into()), code, "{command}");
        }
    }

    #[test]
    fn test_server_event_channel_captures_osc0_osc2_osc7_and_bell() {
        let ch = emacs_vtermrs::event::create_event_channel();
        let mut interceptor = OscInterceptor::new();
        interceptor.set_event_sender(ch.sender());
        let mut backend =
            create_backend(BackendType::default(), 24, 80, Some(ch.sender())).unwrap();

        let payload = b"\x1b]0;TitleZero\x07\x1b]2;TitleTwo\x07\x1b]7;file://host/tmp/dir\x07\x07";
        let filtered = interceptor.process(payload);
        if !filtered.is_empty() {
            backend.process_input(&filtered).unwrap();
        }
        let events = ch.drain();

        let serialized: Vec<SerializableTermEvent> = events
            .into_iter()
            .filter_map(|e| match e {
                TermEvent::Bell => Some(SerializableTermEvent::Bell),
                TermEvent::TitleChanged(title) | TermEvent::WindowTitleChanged(title) => {
                    Some(SerializableTermEvent::TitleChanged { title })
                }
                TermEvent::DirectoryChanged(path) => {
                    Some(SerializableTermEvent::DirectoryChanged { path })
                }
                TermEvent::ClipboardSet { selection, data } => {
                    Some(SerializableTermEvent::ClipboardSet {
                        selection: Some(format!("{:?}", selection).to_lowercase()),
                        data,
                    })
                }
                _ => None,
            })
            .collect();

        assert!(serialized
            .iter()
            .any(|e| matches!(e, SerializableTermEvent::TitleChanged { title } if title == "TitleZero")));
        assert!(serialized
            .iter()
            .any(|e| matches!(e, SerializableTermEvent::TitleChanged { title } if title == "TitleTwo")));
        assert!(serialized
            .iter()
            .any(|e| matches!(e, SerializableTermEvent::DirectoryChanged { path } if path == "/tmp/dir")));
        assert!(serialized
            .iter()
            .any(|e| matches!(e, SerializableTermEvent::Bell)));
    }

    #[test]
    fn test_server_client_message_malformed_and_row_hash_cache_boundaries() {
        // Malformed / unknown JSON messages must fail deserialization cleanly without panic
        assert!(serde_json::from_str::<ClientMessage>("").is_err());
        assert!(serde_json::from_str::<ClientMessage>("{bad json").is_err());
        assert!(serde_json::from_str::<ClientMessage>(r#"{"type":"UnknownCmd"}"#).is_err());

        // Valid Resize with 0x0 deserializes cleanly (clamped inside Session::resize)
        let msg: ClientMessage =
            serde_json::from_str(r#"{"type":"Resize","session_id":"s1","rows":0,"cols":0}"#)
                .expect("valid resize json");
        assert!(matches!(msg, ClientMessage::Resize { rows: 0, cols: 0, .. }));

        // SerializableCellAttrs preserves CONCEAL as "H":true
        let attrs = SerializableCellAttrs::from(CellAttrs::BOLD | CellAttrs::CONCEAL);
        let json = serde_json::to_string(&attrs).unwrap();
        assert!(json.contains("\"B\":true"));
        assert!(json.contains("\"H\":true"));

        // RowHashCache get/set/OOB/clear_all boundaries
        let cache = RowHashCache::new(3);
        assert_eq!(cache.get(0), 0);
        cache.set(0, 12345);
        assert_eq!(cache.get(0), 12345);
        // Out-of-bounds row index must never panic
        assert_eq!(cache.get(99), 0);
        cache.set(99, 777);
        cache.clear_all();
        assert_eq!(cache.get(0), 0);
    }

    #[test]
    fn test_emacs_can_read_the_hashes_of_rows() {
        // The JSON parser of Emacs 27 to 29 refuses a whole message with an integer
        // that has no place in 64 bits with a sign.
        for i in 0u8..64 {
            let row = [SerializableCell::from(Cell::new(char::from(b'0' + i)))];
            let hash = hash_row(&row);
            assert!(i64::try_from(hash).is_ok(), "{i}: {hash}");
        }
    }

    #[test]
    fn test_server_hash_row_conceal_and_cell_sanitization() {
        // 1. Toggling SGR 8 CONCEAL (hidden) MUST change both JSON & binary row hashes
        let mut plain_cell = Cell::new('S');
        let mut hidden_cell = Cell::new('S');
        hidden_cell.attrs = CellAttrs::CONCEAL;

        let s_plain = SerializableCell::from(plain_cell.clone());
        let s_hidden = SerializableCell::from(hidden_cell.clone());
        assert_ne!(
            hash_row(&[s_plain]),
            hash_row(&[s_hidden]),
            "hash_row must include hidden (CONCEAL) bit so diff frames are not skipped"
        );
        let b_plain = BinaryCell::from(plain_cell.clone());
        let b_hidden = BinaryCell::from(hidden_cell.clone());
        assert_ne!(
            hash_binary_row(&[b_plain.clone()]),
            hash_binary_row(&[b_hidden]),
            "hash_binary_row must include hidden (CONCEAL) bit"
        );
        let mut combined_cell = plain_cell.clone();
        combined_cell.chars[1] = '\u{0301}';
        combined_cell.char_count = 2;
        let b_combined = BinaryCell::from(combined_cell);
        assert_ne!(
            hash_binary_row(&[b_plain]),
            hash_binary_row(&[b_combined]),
            "hash_binary_row must include extra_chars for combining/ZWJ updates"
        );

        // 2. SerializableCell::from must clamp char_count > 6 and sanitize CR/LF to space
        let mut oob_cell = Cell::new('A');
        oob_cell.chars = ['A', '\n', '\r', 'B', '\0', '\0'];
        oob_cell.char_count = 99;
        let s_oob = SerializableCell::from(oob_cell);
        assert!(
            !s_oob.char.contains('\n') && !s_oob.char.contains('\r'),
            "SerializableCell must sanitize CR/LF: {:?}",
            s_oob.char
        );
        assert_eq!(s_oob.char, "AB");

        plain_cell.chars[0] = '\n';
        let s_nl = SerializableCell::from(plain_cell);
        assert_eq!(s_nl.char, " ");
    }

    #[test]
    fn test_server_detached_protocol_and_log_reader() {
        // 1. Backwards-compatible Create deserialization (command/log_file omitted)
        let legacy_json = r#"{"type":"Create","shell":"/bin/sh","cwd":"/tmp","rows":24,"cols":80}"#;
        let parsed: ClientMessage = serde_json::from_str(legacy_json).expect("legacy Create parses");
        match parsed {
            ClientMessage::Create {
                command, log_file, ..
            } => {
                assert!(command.is_none());
                assert!(log_file.is_none());
            }
            _ => panic!("expected ClientMessage::Create"),
        }

        // 2. Detached Create + GetLog serialization/deserialization
        let detached_json = r#"{"type":"Create","shell":"/bin/sh","cwd":"/tmp","rows":24,"cols":80,"command":"echo hi","log_file":"/tmp/test.log"}"#;
        let parsed_detached: ClientMessage =
            serde_json::from_str(detached_json).expect("detached Create parses");
        match parsed_detached {
            ClientMessage::Create {
                command, log_file, ..
            } => {
                assert_eq!(command.as_deref(), Some("echo hi"));
                assert_eq!(log_file.as_deref(), Some("/tmp/test.log"));
            }
            _ => panic!("expected ClientMessage::Create"),
        }

        let get_log: ClientMessage =
            serde_json::from_str(r#"{"type":"GetLog","session_id":"42","max_bytes":1024}"#)
                .expect("GetLog parses");
        match get_log {
            ClientMessage::GetLog {
                session_id,
                max_bytes,
            } => {
                assert_eq!(session_id, "42");
                assert_eq!(max_bytes, Some(1024));
            }
            _ => panic!("expected ClientMessage::GetLog"),
        }

        // 3. SessionExit with exit_code roundtrip
        let exit_msg = ServerMessage::SessionExit {
            session_id: "7".to_string(),
            exit_code: Some(42),
        };
        let json = serde_json::to_string(&exit_msg).expect("serialize SessionExit");
        assert!(json.contains("\"exit_code\":42"));

        // 4. Bounded read_session_log_file tail truncation
        let tmp_path = std::env::temp_dir().join(format!(
            "vtermrs-detached-log-test-{}.log",
            std::process::id()
        ));
        std::fs::write(&tmp_path, b"0123456789abcdef").expect("write temp log");
        let (full, trunc_full) = read_session_log_file(&tmp_path, Some(100)).expect("read full");
        assert_eq!(full, "0123456789abcdef");
        assert!(!trunc_full);

        let (tail, trunc_tail) = read_session_log_file(&tmp_path, Some(6)).expect("read tail");
        assert_eq!(tail, "abcdef");
        assert!(trunc_tail);

        // 5. UTF-8 multibyte tail truncation must align past leading continuation bytes (no U+FFFD)
        std::fs::write(&tmp_path, "한글테스트".as_bytes()).expect("write utf8 log");
        // "한글테스트" is 15 bytes (3 bytes/char); reading last 7 bytes lands mid-"테" (byte 8)
        let (utf8_tail, trunc_utf8) =
            read_session_log_file(&tmp_path, Some(7)).expect("read utf8 tail");
        assert!(trunc_utf8);
        assert!(
            !utf8_tail.contains('\u{FFFD}'),
            "truncated UTF-8 tail must not contain replacement char: {:?}",
            utf8_tail
        );
        assert_eq!(utf8_tail, "스트");
        let _ = std::fs::remove_file(&tmp_path);
    }

    #[test]
    fn detached_command_needs_its_directory() {
        #[cfg(unix)]
        let shell = "/bin/sh".to_string();
        #[cfg(windows)]
        let shell = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string());
        let existing = std::env::temp_dir().to_string_lossy().into_owned();
        let start = |cwd: &str, command: Option<&str>| {
            Session::new(
                "detached-cwd".to_string(),
                None,
                shell.clone(),
                vec![],
                cwd.to_string(),
                HashMap::new(),
                24,
                80,
                BackendType::default(),
                command.map(str::to_string),
                None,
            )
            .map(|_| ())
        };
        // Not in the home directory instead, where the command can do harm.
        let error = start("/no/such/directory", Some("exit 0")).expect_err("no directory");
        assert!(error.to_string().contains("/no/such/directory"), "{error}");
        start(&existing, Some("exit 0")).expect("existing directory");
        start("/no/such/directory", None).expect("interactive session");
    }

    #[test]
    #[cfg(unix)]
    fn command_runs_in_its_directory_or_not_at_all() {
        let variables = [
            ("A.B", "x y"),
            ("BASH_FUNC_cd%%", "() { echo no; }"),
            ("PWD", "/etc"),
            ("OLDPWD", "/usr"),
        ]
        .map(|(name, value)| (name.to_string(), value.to_string()));
        let run = |cwd: &std::path::Path, program: &str, script: &str| -> Result<(u32, String)> {
            let pair = portable_pty::native_pty_system().openpty(PtySize {
                rows: 24,
                cols: 200,
                pixel_width: 0,
                pixel_height: 0,
            })?;
            let args = ["-c", script, "sh", "a  b", "$HOME"].map(String::from);
            let tty = pair.master.tty_name().unwrap();
            let mut reader = pair.master.try_clone_reader()?;
            let mut child =
                spawn_in_directory(&tty, cwd.to_str().unwrap(), program, &args, &variables)?;
            drop(pair.slave);
            let mut output = Vec::new();
            // Linux reports the end as an error.
            let _ = reader.read_to_end(&mut output);
            let status = portable_pty::Child::wait(&mut child)?;
            Ok((status.exit_code(), String::from_utf8(output)?.replace('\r', "")))
        };
        let root = std::env::temp_dir().join(format!("vtermrs-cwd-{}", std::process::id()));
        for name in ["-", "a b", "한글\nx", "$HOME", "'\""] {
            let dir = root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let real = dir.canonicalize().unwrap();
            let script = "pwd -P; echo \"$1|$2\"; test -t 0 && test -t 2 && exit 7";
            let expected = (7, format!("{}\na  b|$HOME\n", real.display()));
            assert_eq!(run(&dir, "/bin/sh", script).unwrap(), expected);
            std::fs::remove_dir(&dir).unwrap();
            assert!(run(&dir, "/bin/sh", script).is_err(), "{name}");
        }
        assert!(run(&root, "/no/such/shell", "true").is_err());
        let exported = run(&root, "bash", "echo \"$PWD\"; env | grep '^A[.]B='; cd /").unwrap();
        assert_eq!(exported, (0, format!("{}\nA.B=x y\nno\n", root.display())));
        // Shells set these themselves; awk shows what it was given.
        let script = r#"exec awk 'BEGIN { print ENVIRON["PWD"] "|" ENVIRON["OLDPWD"] "|" }'"#;
        let given = run(&root, "/bin/sh", script).unwrap();
        assert_eq!(given, (0, format!("{}||\n", root.display())));
        for (cwd, name) in [(root.join(""), root.file_name().unwrap().to_str().unwrap()), ("/".into(), "")] {
            let shown = run(&cwd, "/bin/sh", "echo \"${PWD##*/}\"").unwrap();
            assert_eq!(shown, (0, format!("{name}\n")), "{}", cwd.display());
        }
        std::fs::remove_dir(&root).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn output_of_short_commands_is_not_lost() {
        // A program that ends at once; shells often take too long to start.
        let args = ["hello".to_string()];
        for step in 0..120 {
            let pair = portable_pty::native_pty_system().openpty(PtySize::default()).unwrap();
            let tty = pair.master.tty_name().unwrap();
            let mut reader = pair.master.try_clone_reader().unwrap();
            let mut child: Box<dyn portable_pty::Child + Send + Sync> = if step < 60 {
                Box::new(spawn_in_directory(&tty, "/", "/bin/echo", &args, &[]).unwrap())
            } else {
                let mut cmd = CommandBuilder::new("/bin/echo");
                cmd.args(&args);
                spawn_shell(&pair, cmd).unwrap()
            };
            // It ends at any time around these two.
            thread::sleep(Duration::from_micros(step % 10 * 900));
            drop(pair.slave);
            thread::sleep(Duration::from_micros(step / 10 % 6 * 900));
            let mut output = Vec::new();
            // Linux reports the end as an error.
            let _ = reader.read_to_end(&mut output);
            child.wait().unwrap();
            assert_eq!(String::from_utf8_lossy(&output).trim_end(), "hello", "step {step}");
        }
    }

    /// A terminal that cannot be opened by name, as in some containers.
    #[cfg(unix)]
    struct NamelessTerminal(Box<dyn portable_pty::MasterPty + Send>);

    #[cfg(unix)]
    impl portable_pty::MasterPty for NamelessTerminal {
        fn resize(&self, size: PtySize) -> Result<()> {
            self.0.resize(size)
        }
        fn get_size(&self) -> Result<PtySize> {
            self.0.get_size()
        }
        fn try_clone_reader(&self) -> Result<Box<dyn Read + Send>> {
            self.0.try_clone_reader()
        }
        fn take_writer(&self) -> Result<Box<dyn Write + Send>> {
            self.0.take_writer()
        }
        fn process_group_leader(&self) -> Option<libc::pid_t> {
            self.0.process_group_leader()
        }
        fn as_raw_fd(&self) -> Option<std::os::unix::io::RawFd> {
            self.0.as_raw_fd()
        }
        fn tty_name(&self) -> Option<PathBuf> {
            None
        }
    }

    #[test]
    #[cfg(unix)]
    fn shells_start_on_a_terminal_without_a_name() {
        let mut pair = portable_pty::native_pty_system().openpty(PtySize::default()).unwrap();
        pair.master = Box::new(NamelessTerminal(pair.master));
        let mut cmd = CommandBuilder::new("/bin/sh");
        cmd.args(["-c", "exit 3"]);
        let status = spawn_shell(&pair, cmd).unwrap().wait().unwrap();
        assert_eq!(status.exit_code(), 3);
    }

    #[test]
    #[cfg(unix)]
    fn killing_a_command_ends_all_of_its_processes() {
        let pid_file = std::env::temp_dir().join(format!("vtermrs-kill-{}", std::process::id()));
        let command = format!(
            "trap '' HUP TERM; sleep 60 & echo $! > {0}.new; mv {0}.new {0}; wait",
            pid_file.display()
        );
        let (mut session, _reader, _wake) = Session::new(
            "detached-kill".to_string(),
            None,
            "/bin/sh".to_string(),
            vec![],
            "/tmp".to_string(),
            HashMap::new(),
            24,
            80,
            BackendType::default(),
            Some(command),
            None,
        )
        .expect("start");
        let wait_for = |done: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while !done() && std::time::Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            done()
        };
        assert!(wait_for(&|| pid_file.exists()));
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        std::fs::remove_file(&pid_file).unwrap();
        assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
        session.kill_process();
        let _ = session.child.take().map(|mut child| child.wait());
        assert!(wait_for(&|| unsafe { libc::kill(pid, 0) } != 0), "sleep is left");
    }

    #[test]
    fn test_server_detached_session_command_exit_and_log() {
        let log_path = std::env::temp_dir().join(format!(
            "vtermrs-detached-session-test-{}.log",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&log_path);

        let server = Server::new(
            std::env::temp_dir().join("vtermrs-unused-test.sock"),
            BackendType::default(),
        );
        #[cfg(unix)]
        let (shell, args, cwd, cmd_str) = (
            "/bin/sh".to_string(),
            vec![],
            "/tmp".to_string(),
            Some("echo DETACHED_OK && exit 7".to_string()),
        );
        #[cfg(windows)]
        let (shell, args, cwd, cmd_str) = (
            std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string()),
            vec![],
            std::env::temp_dir().to_string_lossy().into_owned(),
            Some("echo DETACHED_OK && exit 7".to_string()),
        );
        let (session, _pty_reader, _wake_rx) = Session::new(
            "detached-1".to_string(),
            Some("build".to_string()),
            shell,
            args,
            cwd,
            HashMap::new(),
            24,
            80,
            BackendType::default(),
            cmd_str,
            Some(log_path.to_string_lossy().into_owned()),
        )
        .expect("spawn detached session");

        {
            let mut sessions = server.sessions.write();
            sessions.insert("detached-1".to_string(), session);
        }
        server.start_pty_reader("detached-1".to_string());

        // Wait up to 3 seconds for the short command to complete
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut info = None;
        while std::time::Instant::now() < deadline {
            let mut sessions = server.sessions.write();
            if let Some(s) = sessions.get_mut("detached-1") {
                let current = s.to_info();
                // Wait until PTY reader has drained & flushed log_writer (s.log_writer.is_none())
                if !current.alive && current.exit_code.is_some() && s.log_writer.is_none() {
                    info = Some(current);
                    break;
                }
            }
            drop(sessions);
            thread::sleep(Duration::from_millis(25));
        }

        let info = info.expect("detached session should exit and record exit_code");
        assert!(!info.alive);
        assert_eq!(info.exit_code, Some(7));
        assert_eq!(info.command.as_deref(), Some("echo DETACHED_OK && exit 7"));
        assert!(info.ended_at.is_some());
        assert!(info.started_at > 0);

        // cleanup_dead_sessions must retain detached command sessions
        server.cleanup_dead_sessions();
        assert!(
            server.sessions.read().contains_key("detached-1"),
            "cleanup_dead_sessions must keep detached command sessions until explicitly killed"
        );

        // Log file must contain the command output
        let (log_data, truncated) = read_session_log_file(&log_path, None).expect("read log");
        assert!(!truncated);
        assert!(
            log_data.contains("DETACHED_OK"),
            "expected DETACHED_OK in log, got: {:?}",
            log_data
        );

        let _ = std::fs::remove_file(&log_path);
    }

    #[test]
    fn test_cli_input_tracker_credits_and_pty_busy_retry() {
        let mut tracker = CliInputTracker::new();
        let s1 = tracker.register_sent(b"first".to_vec());
        let s2 = tracker.register_sent(b"second".to_vec());
        assert_eq!(tracker.in_flight.len(), 2);

        // InputAck releases only the matching seq
        tracker.on_input_ack(Some(s1));
        assert_eq!(tracker.in_flight.len(), 1);
        assert!(tracker.in_flight.contains_key(&s2));

        // Consecutive PTY_BUSY rejections preserve strict original byte order (R27-H02)
        let s2b = tracker.register_sent(b"second-b".to_vec());
        tracker.on_input_rejected("PTY_BUSY", "PTY input queue is full", Some(s2));
        tracker.on_input_rejected("PTY_BUSY", "PTY input queue is full", Some(s2b));
        assert_eq!(tracker.in_flight.len(), 0);
        assert_eq!(tracker.retry_queue.len(), 2);
        // Immediately after rejection, backoff gates retry
        assert!(tracker.take_ready_retry().is_none());
        // Once backoff expires, exact bytes are returned in original sequence order
        tracker.retry_after = Some(std::time::Instant::now() - Duration::from_millis(1));
        assert_eq!(tracker.take_ready_retry(), Some((s2, b"second".to_vec())));
        assert_eq!(tracker.take_ready_retry(), Some((s2b, b"second-b".to_vec())));
        assert!(tracker.retry_queue.is_empty());

        // Non-retryable error clears in-flight entry without requeueing
        let s3 = tracker.register_sent(b"third".to_vec());
        tracker.on_input_rejected("IO_ERROR", "PTY writer closed", Some(s3));
        assert!(tracker.in_flight.is_empty());
        assert!(tracker.retry_queue.is_empty());
    }

    #[test]
    fn test_filter_detach_escape_across_reads() {
        let mut filter = DetachEscapeFilter::default();
        // Trailing legacy Ctrl+B is buffered, not leaked to PTY
        let (out1, detach1) = filter.filter(&[b'a', 0x02]);
        assert_eq!(out1, b"a");
        assert!(!detach1);
        assert!(filter.pending_ctrl_b.is_some());

        // Next read 'd' triggers detach without leaking Ctrl+B
        let (out2, detach2) = filter.filter(b"d");
        assert!(out2.is_empty());
        assert!(detach2);
        assert!(filter.pending_ctrl_b.is_none());

        // Legacy Ctrl+B followed by non-'d' forwards both in exact order
        let (out3, detach3) = filter.filter(&[0x02]);
        assert!(out3.is_empty());
        assert!(!detach3);
        let (out4, detach4) = filter.filter(b"x");
        assert_eq!(out4, &[0x02, b'x']);
        assert!(!detach4);
        assert!(filter.pending_ctrl_b.is_none());

        // Split Kitty CSI-u Ctrl+B (`\x1b[98;` + `5u`) + split Kitty 'd' (`\x1b[10` + `0u`)
        let (k1, kd1) = filter.filter(b"\x1b[98;");
        assert!(k1.is_empty() && !kd1);
        let (k2, kd2) = filter.filter(b"5u");
        assert!(k2.is_empty() && !kd2);
        let (k3, kd3) = filter.filter(b"\x1b[10");
        assert!(k3.is_empty() && !kd3);
        let (k4, kd4) = filter.filter(b"0u");
        assert!(k4.is_empty() && kd4);

        // Kitty CSI-u Ctrl+B followed by non-'d' preserves exact original `\x1b[98;5u` bytes
        let (m1, md1) = filter.filter(b"\x1b[98;5u");
        assert!(m1.is_empty() && !md1);
        let (m2, md2) = filter.filter(b"x");
        assert_eq!(m2, b"\x1b[98;5ux");
        assert!(!md2);

        // Normal CSI arrow key `\x1b[A` passes through unmodified
        let (a1, ad1) = filter.filter(b"\x1b[A");
        assert_eq!(a1, b"\x1b[A");
        assert!(!ad1);

        // Bare ESC (0x1b) flushes after short bare_esc_timeout, while an in-progress
        // CSI prefix (`\x1b[98;`) waits for the longer csi_timeout so slow links don't break detach.
        let (e1, ed1) = filter.filter(b"\x1b");
        assert!(e1.is_empty() && !ed1 && filter.has_partial());
        assert!(filter
            .flush_expired_partial(Duration::from_secs(10), Duration::from_secs(10))
            .is_empty());
        assert_eq!(
            filter.flush_expired_partial(Duration::ZERO, Duration::from_secs(10)),
            b"\x1b"
        );
        assert!(!filter.has_partial());

        let (p1, pd1) = filter.filter(b"\x1b[98;");
        assert!(p1.is_empty() && !pd1 && filter.has_partial());
        assert!(filter
            .flush_expired_partial(Duration::ZERO, Duration::from_secs(10))
            .is_empty());
        let (p2, pd2) = filter.filter(b"5ud");
        assert!(p2.is_empty() && pd2);
    }

    #[test]
    fn test_server_osc_color_query_replies_precede_da1_barrier() {
        #[cfg(unix)]
        let (shell, cwd) = ("/bin/sh".to_string(), "/tmp".to_string());
        #[cfg(windows)]
        let (shell, cwd) = (
            std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string()),
            std::env::temp_dir().to_string_lossy().into_owned(),
        );
        let (session, _pty_reader, _wake_rx) = Session::new(
            "da1-order-1".to_string(),
            None,
            shell,
            vec![],
            cwd,
            HashMap::new(),
            24,
            80,
            BackendType::default(),
            Some("exit 0".to_string()),
            None,
        )
        .expect("spawn session");

        let (replies, _filtered) = session
            .process_pty_output(b"\x1b]11;?\x07\x1b]10;?\x07\x1b[c")
            .expect("process_pty_output");
        let reply_str = String::from_utf8_lossy(&replies);
        let pos_osc11 = reply_str
            .find("\x1b]11;rgb:")
            .expect("OSC 11 reply must be present");
        let pos_osc10 = reply_str
            .find("\x1b]10;rgb:")
            .expect("OSC 10 reply must be present");
        let pos_da1 = reply_str
            .find("\x1b[?")
            .expect("DA1 reply must be present");
        assert!(
            pos_osc11 < pos_osc10 && pos_osc10 < pos_da1,
            "OSC 10/11 replies must precede DA1 barrier, got: {:?}",
            reply_str
        );
    }

    #[cfg(unix)]
    #[test]
    fn frames_carry_links_and_places_of_images() {
        let (mut session, _pty_reader, _wake_rx) = Session::new(
            "links-1".to_string(),
            None,
            "/bin/sh".to_string(),
            vec![],
            "/tmp".to_string(),
            HashMap::new(),
            5,
            20,
            BackendType::default(),
            Some("exit 0".to_string()),
            None,
        )
        .expect("spawn session");
        let link = |row, col, text: &str| (row, col, text.to_string(), "u:1".to_string());
        assert_eq!(session.get_frame(true).links, None);
        assert_eq!(session.get_frame(true).images, None);

        session
            .process_pty_output(b"see \x1b]8;;u:1\x1b\\open\x1b]8;;\x1b\\\r\n")
            .expect("link");
        assert_eq!(session.get_frame(false).links, Some(vec![link(0, 4, "open")]));
        let frame = serde_json::to_string(&session.get_frame(true)).expect("frame");
        assert!(frame.contains(r#""l":[[0,4,"open","u:1"]]"#), "got: {frame}");

        // An image whose row moves. Links are not followed through that.
        session
            .process_pty_output(b"a\x1bPq#0;2;0;0;0#0~\x1b\\\r\nb\r\nc\r\nd\x1b[2;1H\x1b[L")
            .expect("image");
        let frame = session.get_frame(false);
        assert_eq!(frame.images, Some((0, false, vec![(1, 2, 1, false)])));
        assert_eq!(frame.links, Some(vec![]));
        let events = Session::map_serializable_events(&session.drain_raw_events());
        let events = serde_json::to_string(&events).expect("events");
        let image = r#"[{"event_type":"SixelImage","place":[1,1,1,false]"#;
        assert!(events.starts_with(image), "got: {events}");

        // The main screen's links and images wait behind the alternate one.
        session
            .process_pty_output(b"\x1b[1;1Hsee \x1b]8;;u:1\x1b\\open\x1b]8;;\x1b\\\x1b[?1049h")
            .expect("alternate screen");
        let frame = session.get_frame(false);
        assert_eq!(frame.links, Some(vec![]));
        assert_eq!(frame.images, Some((0, true, vec![(1, 2, 1, false)])));
        session.process_pty_output(b"\x1b[?1049l").expect("main screen");
        assert_eq!(session.get_frame(false).links, Some(vec![link(0, 4, "open")]));
        // A new width wraps the line above the image: the frame of the resize knows.
        session.process_pty_output(b"\x1b[1;1H0123456789").expect("text");
        session.resize(5, 8).expect("resize");
        let frame = session.get_frame(true);
        assert_eq!(frame.links, Some(vec![]));
        assert_eq!(frame.images.map(|(scrolled, _, places)| places[0].1 - scrolled), Some(2));
        // Erasing needs no event either.
        session.process_pty_output(b"\x1b[H\x1b[J").expect("erase");
        assert_eq!(session.get_frame(false).images.map(|(_, _, places)| places), Some(vec![]));
        assert!(Session::map_serializable_events(&session.drain_raw_events()).is_empty());
        // Deleted Kitty images make room, and new data for an id replaces the old.
        session.process_pty_output(b"\x1b_Ga=T,f=24,s=1,v=1,i=9999;AAAA\x1b\\").expect("logo");
        for id in 1..300 {
            let frame = format!(
                "\x1b[3;1H\x1b_Ga=T,f=24,s=1,v=1,i={id};AAAA\x1b\\\x1b_Ga=d,d=I,i={}\x1b\\",
                id - 1
            );
            session.process_pty_output(frame.as_bytes()).expect("animation");
        }
        session
            .process_pty_output(b"\x1b[4;1H\x1b_Ga=T,f=24,s=1,v=1,i=299;AAAA\x1b\\")
            .expect("again");
        let places = session.get_frame(false).images.map(|(_, _, places)| places);
        let numbers: Vec<_> = places.unwrap_or_default().iter().map(|place| place.0).collect();
        assert_eq!(numbers, [2, 302]);
        session.process_pty_output(b"\x1b_Ga=d\x1b\\").expect("delete all");
        assert_eq!(session.get_frame(false).images.map(|(_, _, places)| places), Some(vec![]));
        session.drain_raw_events();
        // Raw clients get every byte at once, backends whole characters.
        let raw = session.process_pty_output(b"caf\xe9").expect("partial character");
        assert_eq!(raw.1, b"caf\xe9");
    }

    #[test]
    fn a_session_can_ask_for_a_backend() {
        let backend = |field: &str| {
            let message = format!(r#"{{"type":"Create","shell":"/bin/sh","rows":24,"cols":80{field}}}"#);
            match serde_json::from_str(&message).expect("message") {
                ClientMessage::Create { backend, .. } => backend,
                other => panic!("not Create: {other:?}"),
            }
        };
        assert_eq!(backend(""), None);
        #[cfg(feature = "backend-libvtermrs")]
        assert_eq!(backend(r#","backend":"libvtermrs""#), Some(BackendType::Libvtermrs));
        // One that this server lacks: it has to use its own.
        assert_eq!(backend(r#","backend":"none-such""#), None);
        assert_eq!(backend(r#","backend":null"#), None);
    }

    #[test]
    fn clients_get_progress_and_the_marks_of_the_shell() {
        use emacs_vtermrs::event::ShellIntegrationMark as Mark;
        use emacs_vtermrs::osc_interceptor::ProgressState;
        let events = Session::map_serializable_events(&[
            TermEvent::Progress(ProgressState::Error(40)),
            TermEvent::Progress(ProgressState::Hidden),
            TermEvent::ShellIntegration(Mark::PromptStart),
            TermEvent::ShellIntegration(Mark::CommandFinished { exit_code: Some(3) }),
        ]);
        assert_eq!(
            serde_json::to_string(&events).expect("events"),
            concat!(
                r#"[{"event_type":"Progress","state":"error","percent":40},"#,
                r#"{"event_type":"Progress","state":"hidden","percent":0},"#,
                r#"{"event_type":"ShellIntegration","mark":"prompt-start","exit_code":null},"#,
                r#"{"event_type":"ShellIntegration","mark":"command-finished","exit_code":3}]"#
            )
        );
    }

    #[cfg(unix)]
    #[test]
    fn later_clients_get_the_images() {
        let (session, _pty_reader, _wake_rx) = Session::new(
            "images-1".to_string(),
            None,
            "/bin/sh".to_string(),
            vec![],
            "/tmp".to_string(),
            HashMap::new(),
            6,
            20,
            BackendType::default(),
            Some("exit 0".to_string()),
            None,
        )
        .expect("spawn session");
        let images = || -> Vec<(String, u64, i64, u32, usize)> {
            let events = Session::map_serializable_events(&session.image_events());
            let events = serde_json::to_value(&events).expect("events");
            let events = events.as_array().expect("list").iter();
            events
                .map(|event| {
                    let kind = event.get("action").unwrap_or(&event["event_type"]);
                    let data = event.get("source_data").or(event.get("data"));
                    (
                        kind.as_str().expect("kind").to_string(),
                        event["place"][0].as_u64().unwrap_or(0),
                        event["place"][1].as_i64().unwrap_or(-1),
                        event["id"].as_u64().unwrap_or(0) as u32,
                        data.and_then(|data| data.as_str()).map_or(0, str::len),
                    )
                })
                .collect()
        };
        let write = |bytes: &[u8]| {
            session.process_pty_output(bytes).expect("output");
        };
        assert_eq!(images(), []);
        // A Sixel image, a Kitty image shown twice, and one that is only sent.
        write(b"\x1b[3;1H\x1bPq#0;2;0;0;0#0~\x1b\\");
        write(b"\x1b[4;1H\x1b_Ga=T,f=24,s=1,v=1,i=7;AAAA\x1b\\\x1b[5;1H\x1b_Ga=p,i=7\x1b\\");
        write(b"\x1b_Ga=t,f=24,s=1,v=1,i=8;AAAA\x1b\\");
        let all = images();
        let data = all[0].4;
        let kitty = |action: &str, number, line, id, size| (action.to_string(), number, line, id, size);
        assert!(data > 0 && all[2].4 > 0);
        assert_eq!(
            all,
            [
                kitty("Transmit", 0, -1, 7, data),
                kitty("Transmit", 0, -1, 8, data),
                kitty("SixelImage", 1, 2, 0, all[2].4),
                kitty("Display", 2, 3, 7, 0),
                kitty("Display", 3, 4, 7, 0),
            ]
        );
        // They are where they are now, and those that are gone do not come.
        write(b"\x1b[1;1H\x1b[L\x1b[5;1H\x1b[J\x1b_Ga=d,d=I,i=8\x1b\\");
        assert_eq!(images(), [kitty("Transmit", 0, -1, 7, data), kitty("SixelImage", 1, 3, 0, all[2].4)]);
        write(b"\x1b[H\x1b[2J\x1b_Ga=d,d=A\x1b\\");
        assert_eq!(images(), []);
        // An image for placeholders has no place, and the last size counts.
        write(b"\x1b[2;1H\x1b_Ga=T,U=1,c=4,r=2,f=24,s=1,v=1,i=9;AAAA\x1b\\\x1b_Ga=p,U=1,c=8,r=4,i=9\x1b\\");
        assert_eq!(session.get_frame(false).images.map(|(_, _, places)| places), Some(vec![]));
        assert_eq!(images(), [kitty("Transmit", 0, -1, 9, data), kitty("Virtual", 0, -1, 9, 0)]);
        write(b"\x1b_Ga=d,d=i,i=9\x1b\\");
        assert_eq!(images(), [kitty("Transmit", 0, -1, 9, data)]);
        write(b"\x1b_Ga=d,d=I,i=9\x1b\\");
        assert_eq!(images(), []);
        // New data for an id: the images with the old one are gone.
        write(b"\x1b[2;1H\x1b_Ga=T,f=24,s=1,v=1,i=1;AAAA\x1b\\\x1b_Ga=t,f=24,s=1,v=1,i=1;BBBB\x1b\\\x1b[4;1H\x1b_Ga=p,i=1\x1b\\");
        let lines: Vec<_> = images().iter().filter(|image| image.0 == "Display").map(|image| image.2).collect();
        assert_eq!(lines, [3]);
        // A placement with a number is only in one place, and goes alone. A client
        // gets its number, and which part of the image it is.
        write(b"\x1b[2;1H\x1b_Ga=p,i=1,p=5\x1b\\\x1b[5;1H\x1b_Ga=p,i=1,p=5,x=1,w=2\x1b\\");
        write(b"\x1b[6;1H\x1b_Ga=p,i=1,p=6\x1b\\");
        let placements = || -> Vec<_> {
            let events = Session::map_serializable_events(&session.image_events());
            let events = serde_json::to_value(&events).expect("events");
            let shown = events.as_array().expect("list").iter().filter(|event| event["action"] == "Display");
            shown
                .map(|event| (event["place"][1].as_i64(), event["placement"].as_u64(), event["source_area"].to_string()))
                .collect()
        };
        let all = |line, number, area: &str| (Some(line), Some(number), area.to_string());
        assert_eq!(placements(), [all(3, 0, "null"), all(4, 5, "[1,0,2,0]"), all(5, 6, "null")]);
        write(b"\x1b_Ga=d,d=I,i=1,p=6\x1b\\");
        assert_eq!(placements(), [all(3, 0, "null"), all(4, 5, "[1,0,2,0]")]);
        write(b"\x1b_Ga=d,d=i,i=1\x1b\\");
        assert_eq!(placements(), []);
        // Images by number that are drawn again at the same place do not add up.
        write(b"\x1b[2;1H\x1b_Ga=T,f=24,s=1,v=1,I=5;AAAA\x1b\\\x1b_Ga=T,f=24,s=1,v=1,I=5;AAAA\x1b\\");
        write(b"\x1b[3;1H\x1b_Ga=T,f=24,s=1,v=1,I=5;AAAA\x1b\\");
        assert_eq!(placements(), [all(1, 0, "null"), all(2, 0, "null")]);
        write(b"\x1b[2J");
        // Images go by their place, which is of cells of 8 by 16 pixels here.
        let png = {
            let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
            png.extend([0, 0, 0, 20, 0, 0, 0, 40]);
            base64_simd::STANDARD.encode_to_string(png)
        };
        let left = |delete: &str| {
            write(b"\x1b_Ga=d,d=A\x1b\\");
            write(format!("\x1b[1;3H\x1b_Ga=T,f=100,i=1;{png}\x1b\\").as_bytes());
            write(b"\x1b[1;10H\x1b_Ga=T,f=100,i=2,c=4,r=2,z=5;YWJj\x1b\\");
            write(format!("\x1b[1;20H\x1b_Ga=p,i=1,c=5\x1b\\\x1b_G{delete}\x1b\\").as_bytes());
            session.tracker.screen_images(0).iter().map(|place| place.2).collect::<Vec<_>>()
        };
        assert_eq!(left("a=d,d=f"), [2, 9, 19]);
        assert_eq!(left("a=d,d=p,x=5,y=3"), [9, 19]);
        assert_eq!(left("a=d,d=p,x=6,y=3"), [2, 9, 19]);
        assert_eq!(left("a=d,d=p,x=5,y=4"), [2, 9, 19]);
        // Five columns of an image with that shape are five rows.
        assert_eq!(left("a=d,d=y,y=5"), [2, 9]);
        assert_eq!(left("a=d,d=x,x=13"), [2, 19]);
        assert_eq!(left("a=d,d=z,z=5"), [2, 19]);
        assert_eq!(left("a=d,d=c"), [2, 9]);
        assert_eq!(left("a=d,d=r,x=2,y=9"), [2, 19]);
        // Sizes that no image has are no reason to stop.
        for keys in ["s=1,v=4294967295,c=4294967295", "s=4294967295,v=1,r=4294967295"] {
            write(format!("\x1b_Ga=T,f=24,i=5,q=2,{keys};AAAA\x1b\\").as_bytes());
        }
        write(b"\x1b_Ga=d,d=A\x1b\\");
        // Large ids that a program chose stay beside each other, those without one do not.
        write(b"\x1b[2;1H\x1b_Ga=T,f=100,i=2000000001,C=1;YWJj\x1b\\\x1b_Ga=T,f=100,i=2000000002,C=1;YWJj\x1b\\");
        write(b"\x1b_Ga=T,f=100,I=7,C=1;YWJj\x1b\\\x1b_Ga=T,f=100,I=7,C=1;YWJj\x1b\\");
        assert_eq!(session.tracker.screen_images(0).len(), 3);
        write(b"\x1b_Ga=d,d=A\x1b\\");
        for id in 1..=1000 {
            write(format!("\x1b_Ga=t,f=24,s=1,v=1,i={id};AAAA\x1b\\").as_bytes());
        }
        assert!(images().len() <= 257, "{}", images().len());
        write(b"\x1b[2J\x1b_Ga=d,d=A\x1b\\");
        // Not without limit: about 3 MB each.
        let row = format!("#0{}-", "!2000~".repeat(1));
        for _ in 0..12 {
            write(format!("\x1b[H\x1bPq#0;2;0;0;0{}\x1b\\\x1b[6;1H\n\n\n", row.repeat(90)).as_bytes());
        }
        let sizes: usize = images().iter().map(|image| image.4).sum();
        assert!((10_000_000..=20 * 1024 * 1024).contains(&sizes), "{sizes}");
    }

    #[cfg(unix)]
    #[test]
    fn later_clients_get_the_state_but_no_old_commands() {
        let (session, _pty_reader, _wake_rx) = Session::new(
            "state-1".to_string(),
            None,
            "/bin/sh".to_string(),
            vec![],
            "/tmp".to_string(),
            HashMap::new(),
            4,
            20,
            BackendType::default(),
            Some("exit 0".to_string()),
            None,
        )
        .expect("spawn session");
        let json = |events: &[TermEvent]| {
            serde_json::to_string(&Session::map_serializable_events(events)).expect("events")
        };
        let color = |target: &str, color: &str| {
            format!(r#"{{"event_type":"ColorChanged","target":"{target}","color":"{color}"}}"#)
        };
        // Nobody is attached.
        session
            .process_pty_output(
                b"\x1b]51;Efind-file \"/tmp/old\"\x07\x1b]1337;RequestAttention=yes\x07\
                  \x1b]11;#445566\x07\x1b]1;icon\x07\x1b]1337;SetBadgeFormat=aGk=\x07",
            )
            .expect("events");
        let waiting = json(&session.drain_raw_events());
        assert!(!waiting.contains("EmacsShellCommand"), "got: {waiting}");
        assert!(!waiting.contains("AttentionRequest"), "got: {waiting}");
        let state = json(&session.state_events());
        for want in [
            color("background", "#445566"),
            color("foreground", ""),
            r#"{"event_type":"BadgeChanged","badge":"hi"}"#.to_string(),
            r#"{"event_type":"IconNameChanged","name":"icon"}"#.to_string(),
        ] {
            assert!(state.contains(&want), "want {want}, got: {state}");
        }
        // Clients learn the colors that a pop restores.
        session
            .process_pty_output(b"\x1b[#P\x1b]11;#000001\x07\x1b[#Q")
            .expect("color stack");
        let events = json(&session.drain_raw_events());
        let last = events.rfind(r#""target":"background""#).expect("background");
        assert!(events[last..].contains("#445566"), "got: {events}");
    }

    #[cfg(unix)]
    #[test]
    fn frames_tell_which_history_exists() {
        let (mut session, _pty_reader, _wake_rx) = Session::new(
            "history-1".to_string(),
            None,
            "/bin/sh".to_string(),
            vec![],
            "/tmp".to_string(),
            HashMap::new(),
            4,
            20,
            BackendType::default(),
            Some("exit 0".to_string()),
            None,
        )
        .expect("spawn session");
        let text = |session: &Session, epoch, start, end| {
            let ServerMessage::History { start, rows, links, .. } =
                session.get_history(epoch, start, end)
            else {
                panic!("not a history reply")
            };
            let rows: Vec<String> = rows
                .iter()
                .map(|row| row.iter().map(|run| run.char.as_str()).collect())
                .collect();
            (start, rows, links)
        };
        let range = |session: &Session| session.get_frame(false).history.expect("history");
        let (epoch, kept, first, end, alt) = range(&session);
        assert_eq!((kept, first, end, alt), (0, 0, 0, false));

        session
            .process_pty_output(
                "1\r\n2 \x1b]8;;u:1\x1b\\open\x1b]8;;\x1b\\\r\n\x1b[31m빨강\x1b[m 3\r\n4\r\n5\r\n6\r\n7".as_bytes(),
            )
            .expect("lines");
        assert_eq!(range(&session), (epoch, 0, 0, 3, false));
        let link = (1, 2, "open".to_string(), "u:1".to_string());
        let lines = |texts: &[&str]| texts.iter().map(|t| t.to_string()).collect::<Vec<_>>();
        assert_eq!(
            text(&session, epoch, -5, 99),
            (0, lines(&["1", "2 open", "빨강 3"]), vec![link])
        );
        assert_eq!(text(&session, epoch, 2, 3), (2, lines(&["빨강 3"]), vec![]));
        assert_eq!(text(&session, epoch + 1, 0, 3).1, lines(&[]));
        let ServerMessage::History { rows, .. } = session.get_history(epoch, 2, 3) else {
            panic!("not a history reply")
        };
        assert_eq!(rows[0].len(), 2, "one run for each look");

        // The alternate screen has no history, but hides the one of the main screen.
        session.process_pty_output(b"\x1b[?1049h\n\n\n\n\n").expect("alternate screen");
        assert_eq!(range(&session), (epoch, 0, 0, 3, true));
        session.process_pty_output(b"\x1b[?1049l").expect("main screen");

        // A higher screen takes lines back, and the frame of the resize knows.
        session.resize(6, 20).expect("resize");
        let (epoch2, kept, first, end, _) = range(&session);
        assert_eq!((epoch2, kept, first, end), (epoch + 1, 1, 0, 1));
        assert_eq!(text(&session, epoch2, 0, 9).1, lines(&["1"]));

        session.process_pty_output(b"\x1b[3J").expect("clear");
        let (epoch3, _, first, end, _) = range(&session);
        assert_eq!((epoch3, first, end), (epoch2, 1, 1));

        // An ended session keeps its history, with the links on their text.
        session.process_pty_output(b"\r\n8\r\n9").expect("more");
        session.release_finished_resources();
        assert_eq!(range(&session), (epoch3, 1, 1, 3, false));
        assert_eq!(
            text(&session, epoch3, 0, 9),
            (1, lines(&["2 open", "빨강 3"]), vec![(0, 2, "open".to_string(), "u:1".to_string())])
        );
    }

    #[cfg(unix)]
    #[test]
    fn frames_and_history_tell_which_rows_go_on() {
        let (session, _pty_reader, _wake_rx) = Session::new(
            "wraps-1".to_string(),
            None,
            "/bin/sh".to_string(),
            vec![],
            "/tmp".to_string(),
            HashMap::new(),
            3,
            5,
            BackendType::default(),
            Some("exit 0".to_string()),
            None,
        )
        .expect("spawn session");
        // The first line ends with two spaces that belong to it.
        session
            .process_pty_output("abc  fgh\r\nabcde한글\r\n12345678".as_bytes())
            .expect("lines");
        let frame = session.get_frame(false);
        assert_eq!(frame.wraps, [(1, 0)]);
        let (epoch, _, first, end, _) = frame.history.expect("history");
        assert_eq!((first, end), (0, 3));
        let wraps = |start, end| match session.get_history(epoch, start, end) {
            ServerMessage::History { wraps, .. } => wraps,
            _ => panic!("not a history reply"),
        };
        assert_eq!(wraps(0, 3), [(0, 2), (2, 0)]);
        // The row after the last one asked for counts too.
        assert_eq!(wraps(2, 3), [(0, 0)]);
        assert_eq!(wraps(1, 2), []);
    }

    #[cfg(unix)]
    #[test]
    fn frames_and_history_have_the_prompts() {
        let (mut session, _pty_reader, _wake_rx) = Session::new(
            "prompts-1".to_string(),
            None,
            "/bin/sh".to_string(),
            vec![],
            "/tmp".to_string(),
            HashMap::new(),
            4,
            20,
            BackendType::default(),
            Some("exit 0".to_string()),
            None,
        )
        .expect("spawn session");
        let prompt = "\x1b]133;A\x07~/src $ \x1b]133;B\x07";
        session
            .process_pty_output(format!("{prompt}a\r\n1\r\n2\r\n{prompt}b\r\n3\r\n{prompt}").as_bytes())
            .expect("prompts");
        let frame = session.get_frame(false);
        assert_eq!(frame.prompts, [(1, 8), (3, 8)]);
        let (epoch, _, _, end, _) = frame.history.expect("history");
        let ServerMessage::History { prompts, .. } = session.get_history(epoch, 0, end) else {
            panic!("not a history reply")
        };
        assert_eq!(prompts, [(0, 8)]);
        session.process_pty_output(b"\x1b[?1049h").expect("alternate screen");
        assert_eq!(session.get_frame(false).prompts, []);
        session.process_pty_output(b"\x1b[?1049l").expect("main screen");
        // The shell clears the screen, and draws its prompt again.
        session
            .process_pty_output(format!("\x1b[H\x1b[2J{prompt}").as_bytes())
            .expect("clear");
        let after = session.get_frame(false).prompts;
        assert_eq!(after, [(0, 8)]);
        // Lines may come back from the scrollback then.
        session.resize(4, 30).expect("resize");
        let frame = session.get_frame(true);
        let rows_with_prompt: Vec<_> = frame
            .rows
            .iter()
            .filter(|row| row.cells.iter().map(|c| c.char.as_str()).collect::<String>().starts_with("~/src $"))
            .map(|row| (row.index, 8))
            .collect();
        assert!(!rows_with_prompt.is_empty());
        assert_eq!(frame.prompts, rows_with_prompt);
    }

    #[cfg(unix)]
    #[test]
    fn long_history_comes_in_parts() {
        let (session, _pty_reader, _wake_rx) = Session::new(
            "history-2".to_string(),
            None,
            "/bin/sh".to_string(),
            vec![],
            "/tmp".to_string(),
            HashMap::new(),
            4,
            400,
            BackendType::default(),
            Some("exit 0".to_string()),
            None,
        )
        .expect("spawn session");
        // Every cell looks different, which makes messages large.
        let row: String = (0..400).map(|i| format!("\x1b[38;2;{};{};1mx", i % 256, i / 2)).collect();
        for _ in 0..100 {
            session.process_pty_output(format!("{row}\r\n").as_bytes()).expect("row");
        }
        let (epoch, _, first, end, _) = session.get_frame(false).history.expect("history");
        let mut start = first;
        while start < end {
            let message = session.get_history(epoch, start, end);
            let size = encode_message(&message).expect("message").len();
            assert!(size < 512 * 1024, "{size}");
            let ServerMessage::History { rows, .. } = message else {
                panic!("not a history reply")
            };
            assert!(!rows.is_empty());
            start += rows.len() as i64;
        }
        assert_eq!(start, end);

        let mut history = History::new(3000);
        let line = emacs_vtermrs::scrollback::ScrollbackLine { cells: Vec::new(), wrapped: false };
        history.record(&vec![TermEvent::ScrollbackPush(line); 5000], 5000);
        assert_eq!((history.first(), history.end), (2000, 5000));
    }

    #[cfg(all(unix, feature = "backend-libvtermrs"))]
    #[test]
    fn libvtermrs_server_history_rewraps_past_1000_lines() {
        let (mut session, _pty_reader, _wake_rx) = Session::new(
            "history-libvtermrs-rewrap".to_string(),
            None,
            "/bin/sh".to_string(),
            vec![],
            "/tmp".to_string(),
            HashMap::new(),
            24,
            80,
            BackendType::Libvtermrs,
            Some("exit 0".to_string()),
            None,
        )
        .expect("spawn session");
        let mut input = String::new();
        for i in 0..1150 {
            let line = format!("S{i:04}-{}", "y".repeat(45));
            assert_eq!(line.len(), 51);
            input.push_str(&line);
            input.push_str("\r\n");
        }
        session.process_pty_output(input.as_bytes()).expect("output");
        session.resize(24, 40).expect("resize to 40");

        let (epoch, _, first, end, _) = session.get_frame(false).history.expect("history");
        assert!(end - first >= 2200, "expected >=2200 wrapped history rows, got {}", end - first);
        let mut start = first;
        let mut overwide = Vec::new();
        while start < end {
            let ServerMessage::History { rows, .. } = session.get_history(epoch, start, end) else {
                panic!("expected history reply");
            };
            assert!(!rows.is_empty());
            for (idx, row) in rows.iter().enumerate() {
                let width: usize = row.iter().map(|c| c.char.chars().count()).sum();
                if width > 40 {
                    overwide.push((start + idx as i64, width));
                }
            }
            start += rows.len() as i64;
        }
        assert!(
            overwide.is_empty(),
            "found {} history rows wider than 40 cols after resize (sample: {:?})",
            overwide.len(),
            &overwide[..overwide.len().min(5)]
        );
    }

    #[cfg(all(unix, feature = "backend-libvtermrs"))]
    #[test]
    fn server_scrollback_images_follow_history_and_clear_on_csi3j() {
        let (mut session, _pty_reader, _wake_rx) = Session::new(
            "history-images-parity".to_string(),
            None,
            "/bin/sh".to_string(),
            vec![],
            "/tmp".to_string(),
            HashMap::new(),
            4,
            20,
            BackendType::Libvtermrs,
            Some("exit 0".to_string()),
            None,
        )
        .expect("spawn session");
        // Valid 1x1 PNG inline image (iTerm2 OSC 1337).
        const PNG_1X1_B64: &str =
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        let img_seq = format!("IMG\x1b]1337;File=inline=1:{PNG_1X1_B64}\x07\r\n");
        session.process_pty_output(img_seq.as_bytes()).expect("image");
        // Scroll 1,200 lines (> old hardcoded 1,000 limit, well within 10,000 History limit).
        let mut lines = String::new();
        for i in 0..1200 {
            lines.push_str(&format!("line-{i}\r\n"));
        }
        session.process_pty_output(lines.as_bytes()).expect("scroll");

        let images_before = session
            .get_frame(false)
            .images
            .map(|(_, _, places)| places)
            .unwrap_or_default();
        assert_eq!(
            images_before.len(),
            1,
            "scrollback image within 10,000-line history must not be dropped at 1,000 lines: {images_before:?}"
        );
        assert_eq!(
            session.image_events().len(),
            1,
            "reattaching client must still receive scrollback image within history"
        );

        // Place a main-screen image and an alt-screen image alongside the scrollback image.
        let main_img = format!("MAIN\x1b]1337;File=inline=1:{PNG_1X1_B64}\x07");
        session.process_pty_output(main_img.as_bytes()).expect("main image");
        let alt_img = format!("\x1b[?1049hALT\x1b]1337;File=inline=1:{PNG_1X1_B64}\x07");
        session.process_pty_output(alt_img.as_bytes()).expect("alt image");
        // CSI 3 J drops scrollback image while preserving both main-screen and alt-screen images.
        session.process_pty_output(b"\x1b[3J").expect("csi 3 j");
        let images_on_alt = session
            .get_frame(false)
            .images
            .map(|(_, _, places)| places)
            .unwrap_or_default();
        assert_eq!(
            images_on_alt.len(),
            2,
            "CSI 3 J must drop scrollback image while keeping main-screen and alt-screen images: {images_on_alt:?}"
        );
        assert!(images_on_alt.iter().any(|p| p.3), "alt-screen image must survive CSI 3 J");
        assert!(images_on_alt.iter().any(|p| !p.3), "main-screen image must survive CSI 3 J");
        // Exit alt screen; main-screen image remains, scrollback image stays gone.
        session.process_pty_output(b"\x1b[?1049l").expect("exit alt");
        let main_after: Vec<_> = session
            .get_frame(false)
            .images
            .map(|(_, _, places)| places)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| !p.3)
            .collect();
        assert_eq!(
            main_after.len(),
            1,
            "only main-screen image should remain after CSI 3 J + alt exit: {main_after:?}"
        );

        // Kitty image transmitted+placed in scrollback, cleared by CSI 3 J, then re-placed via a=p.
        let kitty_t = format!("\x1b_Ga=T,f=100,i=42,q=2;{PNG_1X1_B64}\x1b\\\r\n1\r\n2\r\n3\r\n4\r\n5\r\n");
        session.process_pty_output(kitty_t.as_bytes()).expect("kitty transmit");
        session.process_pty_output(b"\x1b[3J").expect("csi 3 j kitty");
        let main_after_kitty_clear: Vec<_> = session
            .get_frame(false)
            .images
            .map(|(_, _, places)| places)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| !p.3)
            .collect();
        assert!(
            main_after_kitty_clear.is_empty(),
            "cleared kitty scrollback placement must be dropped: {main_after_kitty_clear:?}"
        );
        session.process_pty_output(b"\x1b_Ga=p,i=42,q=2;\x1b\\").expect("kitty re-place");
        let kitty_re: Vec<_> = session
            .get_frame(false)
            .images
            .map(|(_, _, places)| places)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| !p.3)
            .collect();
        assert_eq!(kitty_re.len(), 1, "kitty image data must survive prune for a=p re-place");
        assert!(
            session.image_events().len() >= 2,
            "late client must get both kitty transmit data and re-placed display"
        );

        // Finalized/exited session ClearScrollback preserves history.end, drops scrollback
        // images (while keeping main-screen ones), and refreshes get_frame().images.
        session.process_pty_output(b"\r\n1\r\n2\r\n3\r\n4\r\n5\r\n").expect("scroll kitty");
        session.process_pty_output(main_img.as_bytes()).expect("final main image");
        let end_before_exit = session.history.lock().end;
        assert!(end_before_exit > 1000);
        session.release_finished_resources();
        session.clear_scrollback();
        let (first_after, end_after) = {
            let h = session.history.lock();
            (h.first(), h.end)
        };
        assert_eq!(end_after, end_before_exit, "exited ClearScrollback must preserve history.end");
        assert_eq!(first_after, end_before_exit, "exited ClearScrollback must empty history");
        let final_main_images: Vec<_> = session
            .get_frame(false)
            .images
            .map(|(_, _, places)| places)
            .unwrap_or_default()
            .into_iter()
            .filter(|p| !p.3)
            .collect();
        assert_eq!(
            final_main_images.len(),
            1,
            "exited ClearScrollback must refresh frame.images (drop scrollback, keep main): {final_main_images:?}"
        );
        assert!(
            final_main_images[0].1 >= end_before_exit,
            "remaining image on exited session must be on main screen: {final_main_images:?}"
        );
    }

    #[cfg(all(unix, feature = "backend-libvtermrs"))]
    #[test]
    fn server_osc30001_push_notifies_and_color_events_coalesce() {
        let (session, _pty_reader, _wake_rx) = Session::new(
            "color-stack-coalesce".to_string(),
            None,
            "/bin/sh".to_string(),
            vec![],
            "/tmp".to_string(),
            HashMap::new(),
            4,
            20,
            BackendType::Libvtermrs,
            Some("exit 0".to_string()),
            None,
        )
        .expect("spawn session");

        // 1. OSC 30001 with fg/bg overrides must forward ColorChanged events to clients.
        session
            .process_pty_output(b"\x1b]30001;10;rgb:ff/11/22;11;rgb:33/44/55\x07")
            .expect("osc 30001");
        let events = session.drain_raw_events();
        let fg_notified = events.iter().any(|ev| {
            matches!(
                ev,
                TermEvent::ColorChanged {
                    target: emacs_vtermrs::osc_interceptor::ColorTarget::Foreground,
                    color: Some(c),
                } if (c.r, c.g, c.b) == (0xff, 0x11, 0x22)
            )
        });
        let bg_notified = events.iter().any(|ev| {
            matches!(
                ev,
                TermEvent::ColorChanged {
                    target: emacs_vtermrs::osc_interceptor::ColorTarget::Background,
                    color: Some(c),
                } if (c.r, c.g, c.b) == (0x33, 0x44, 0x55)
            )
        });
        assert!(
            fg_notified && bg_notified,
            "OSC 30001 color stack push with fg/bg overrides must notify clients: {events:?}"
        );

        // 2. Rapid OSC 10/11/1/badge bursts must coalesce per target in pending_events.
        let mut burst = String::new();
        for i in 1..=25u8 {
            burst.push_str(&format!(
                "\x1b]10;#{i:02x}0000\x07\x1b]11;#00{i:02x}00\x07\x1b]1;icon-{i}\x07"
            ));
        }
        session.process_pty_output(burst.as_bytes()).expect("burst");
        let coalesced = session.drain_raw_events();
        let fg_count = coalesced
            .iter()
            .filter(|ev| {
                matches!(
                    ev,
                    TermEvent::ColorChanged {
                        target: emacs_vtermrs::osc_interceptor::ColorTarget::Foreground,
                        ..
                    }
                )
            })
            .count();
        let bg_count = coalesced
            .iter()
            .filter(|ev| {
                matches!(
                    ev,
                    TermEvent::ColorChanged {
                        target: emacs_vtermrs::osc_interceptor::ColorTarget::Background,
                        ..
                    }
                )
            })
            .count();
        let icon_count = coalesced
            .iter()
            .filter(|ev| matches!(ev, TermEvent::IconNameChanged(_)))
            .count();
        assert_eq!(fg_count, 1, "expected 1 coalesced fg ColorChanged, got {fg_count}");
        assert_eq!(bg_count, 1, "expected 1 coalesced bg ColorChanged, got {bg_count}");
        assert_eq!(icon_count, 1, "expected 1 coalesced IconNameChanged, got {icon_count}");

        // 3. ColorOverrides snapshot applies palette, fg/bg, underline_color, and fast-paths defaults.
        let default_ov = ColorOverrides {
            palette: [None; 256],
            fg: None,
            bg: None,
            has_any: false,
        };
        let mut cell = Cell::new('A');
        cell.fg = Color::Indexed(1);
        cell.bg = Color::Default;
        cell.underline_color = Some(Color::Indexed(2));
        let unchanged = default_ov.apply(cell.clone());
        assert_eq!(unchanged.fg, Color::Indexed(1));
        assert_eq!(unchanged.bg, Color::Default);
        assert_eq!(unchanged.underline_color, Some(Color::Indexed(2)));

        let mut custom_palette = [None; 256];
        custom_palette[1] = Some((10, 20, 30));
        custom_palette[2] = Some((40, 50, 60));
        let custom_ov = ColorOverrides {
            palette: custom_palette,
            fg: Some((1, 2, 3)),
            bg: Some((4, 5, 6)),
            has_any: true,
        };
        let resolved = custom_ov.apply(cell);
        assert_eq!(resolved.fg, Color::Rgb(10, 20, 30));
        assert_eq!(resolved.bg, Color::Rgb(4, 5, 6));
        assert_eq!(resolved.underline_color, Some(Color::Rgb(40, 50, 60)));
    }

    #[test]
    fn cells_that_look_the_same_are_one_run() {
        let cell = |c: &str, width: u8, bold: bool| SerializableCell {
            char: c.to_string(),
            fg: SerializableColor::Default,
            bg: SerializableColor::Default,
            attrs: if bold { CellAttrs::BOLD } else { CellAttrs::empty() }.into(),
            width,
        };
        let row = vec![
            cell("a", 1, false), cell("한", 2, false), cell("", 0, false), cell("", 1, false),
            cell("b", 1, true), cell(" ", 1, false), cell(" ", 1, false),
        ];
        let text = |runs: Vec<SerializableCell>| runs.into_iter().map(|r| r.char).collect::<Vec<_>>();
        // The screen keeps the empty end of its rows, the scrollback does not.
        assert_eq!(text(cell_runs(row.clone().into_iter())), ["a한 ", "b", "  "]);
        assert_eq!(text(cell_runs_without_end(row.into_iter())), ["a한 ", "b"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_screen_in_pieces_is_one_frame() {
        use std::io::Write;
        use std::os::unix::net::UnixStream;
        let (mut program, pty) = UnixStream::pair().expect("pair");
        let mut pty: PtyReaderHandle = std::os::fd::OwnedFd::from(pty).into();
        let now = std::time::Instant::now();
        let due = frame_due(now - Duration::from_secs(1), now);
        assert!(due > now, "the first piece after a pause is not a frame");
        program.write_all(&[b'x'; 8192]).expect("write");
        let mut buf = vec![b'x'];
        // Already late: what is there still belongs to the frame.
        read_until_frame_due(&mut pty, &mut buf, std::time::Instant::now());
        assert!(buf.len() == 8193, "got only {} bytes", buf.len());
    }

    #[cfg(unix)]
    #[test]
    fn programs_know_a_dark_theme() {
        let (mut session, _pty_reader, _wake_rx) = Session::new(
            "theme-1".to_string(),
            None,
            "/bin/sh".to_string(),
            vec![],
            "/tmp".to_string(),
            HashMap::new(),
            24,
            80,
            BackendType::default(),
            Some("exit 0".to_string()),
            None,
        )
        .expect("spawn session");
        let (tx, rx) = bounded(8);
        session.pty_query_reply_tx = Some(tx);
        let ask = |bytes: &[u8]| {
            let (replies, _) = session.process_pty_output(bytes).expect("query");
            String::from_utf8_lossy(&replies).into_owned()
        };
        // The colors that a client sends with its theme, and what the program is told.
        let theme = |bg: (u8, u8, u8)| {
            session.set_default_colors(None, Some(bg), None);
            rx.try_iter().map(|b| String::from_utf8_lossy(&b).into_owned()).collect::<Vec<_>>()
        };
        assert_eq!(theme((0xf0, 0xf0, 0xf0)), [""; 0]);
        assert_eq!(ask(b"\x1b[?996n"), "\x1b[?997;2n");
        assert_eq!(ask(b"\x1b[?2031h\x1b[?2031$p"), "\x1b[?2031;1$y");
        assert_eq!(theme((0x10, 0x10, 0x10)), ["\x1b[?997;1n"]);
        assert_eq!(theme((0x20, 0x20, 0x20)), [""; 0]);
        assert_eq!(ask(b"\x1b[?996n"), "\x1b[?997;1n");
        // The colors as Kitty asks for them.
        assert_eq!(
            ask(b"\x1b]21;background=?;foreground=red;foreground=?;visual_bell=?;x=?\x07"),
            "\x1b]21;background=rgb:2020/2020/2020;foreground=rgb:ffff/0000/0000;visual_bell=;unknown=eA\x1b\\"
        );
        session.set_default_selection_colors(Some([1, 2, 3]), None);
        assert_eq!(
            ask(b"\x1b]10;red\x07\x1b]21;selection_background=?\x07\x1b]110\x07\x1b]1337;ReportCellSize\x07"),
            "\x1b]21;selection_background=rgb:0101/0202/0303\x1b\\\x1b]1337;ReportCellSize=16.0;8.0;1.0\x1b\\"
        );
        // A program with a background of its own sees that one.
        assert_eq!(ask(b"\x1b]11;#ffffff\x07\x1b[?996n\x1b]111\x07"), "\x1b[?997;2n");
        ask(b"\x1b[!p");
        assert_eq!(theme((0xf0, 0xf0, 0xf0)), [""; 0]);
    }

    #[test]
    fn test_v0150_server_protocol_parity_theme_colors_stack_kitty_and_clipboard() {
        #[cfg(unix)]
        let (shell, cwd) = ("/bin/sh".to_string(), "/tmp".to_string());
        #[cfg(windows)]
        let (shell, cwd) = (
            std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string()),
            std::env::temp_dir().to_string_lossy().into_owned(),
        );
        let (session, _pty_reader, _wake_rx) = Session::new(
            "parity-1".to_string(),
            None,
            shell,
            vec![],
            cwd,
            HashMap::new(),
            24,
            80,
            BackendType::default(),
            Some("exit 0".to_string()),
            None,
        )
        .expect("spawn session");

        // 1. Theme defaults drive OSC 10/11/12 queries
        session.set_default_colors(
            Some((0xd0, 0xd0, 0xd0)),
            Some((0x12, 0x14, 0x16)),
            Some((0xaa, 0xbb, 0xcc)),
        );
        let (replies, _) = session
            .process_pty_output(b"\x1b]10;?\x07\x1b]11;?\x07\x1b]12;?\x07")
            .expect("theme color queries");
        let s = String::from_utf8_lossy(&replies);
        assert!(s.contains("\x1b]10;rgb:d0d0/d0d0/d0d0\x1b\\"), "got: {:?}", s);
        assert!(s.contains("\x1b]11;rgb:1212/1414/1616\x1b\\"), "got: {:?}", s);
        assert!(s.contains("\x1b]12;rgb:aaaa/bbbb/cccc\x1b\\"), "got: {:?}", s);

        // The first 16 colors are those that the client shows, except for overrides
        let ask = b"\x1b]4;1;?\x07\x1b]4;16;?\x07";
        let reply = |bytes: &[u8]| {
            let (replies, _) = session.process_pty_output(bytes).expect("palette query");
            String::from_utf8_lossy(&replies).into_owned()
        };
        assert!(reply(ask).contains("\x1b]4;1;rgb:cdcd/0000/0000\x1b\\"));
        let mut colors = vec![[0u8; 3]; 16];
        colors[1] = [0xef, 0x29, 0x2a];
        session.set_default_ansi_colors(colors);
        let s = reply(ask);
        assert!(s.contains("\x1b]4;1;rgb:efef/2929/2a2a\x1b\\"), "got: {:?}", s);
        assert!(s.contains("\x1b]4;16;rgb:0000/0000/0000\x1b\\"), "got: {:?}", s);
        reply(b"\x1b]4;1;rgb:01/02/03\x07");
        assert!(reply(ask).contains("\x1b]4;1;rgb:0101/0202/0303\x1b\\"));
        reply(b"\x1b]104;1\x07");
        assert!(reply(ask).contains("\x1b]4;1;rgb:efef/2929/2a2a\x1b\\"));

        // 2. Extended color targets: OSC 13/14 (mouse), 17/19 (selection bg/fg), 5;0 (bold)
        let (replies2, _) = session
            .process_pty_output(
                b"\x1b]13;rgb:11/22/33\x07\x1b]14;rgb:44/55/66\x07\x1b]17;rgb:77/88/99\x07\x1b]19;rgb:aa/bb/cc\x07\x1b]5;0;rgb:dd/ee/ff\x07\x1b]13;?\x07\x1b]14;?\x07\x1b]17;?\x07\x1b]19;?\x07\x1b]5;0;?\x07",
            )
            .expect("extended color queries");
        let s2 = String::from_utf8_lossy(&replies2);
        assert!(s2.contains("\x1b]13;rgb:1111/2222/3333\x1b\\"), "got: {:?}", s2);
        assert!(s2.contains("\x1b]14;rgb:4444/5555/6666\x1b\\"), "got: {:?}", s2);
        assert!(s2.contains("\x1b]17;rgb:7777/8888/9999\x1b\\"), "got: {:?}", s2);
        assert!(s2.contains("\x1b]19;rgb:aaaa/bbbb/cccc\x1b\\"), "got: {:?}", s2);
        assert!(s2.contains("\x1b]5;0;rgb:dddd/eeee/ffff\x1b\\"), "got: {:?}", s2);

        // 3. OSC 30001 push -> override (bg, mouse_fg, special bold) -> OSC 30101 pop restores all
        let (replies3, _) = session
            .process_pty_output(b"\x1b]30001\x07\x1b]11;rgb:ff/00/00\x07\x1b]13;rgb:ff/00/00\x07\x1b]5;0;rgb:00/ff/00\x07\x1b]11;?\x07\x1b]30101\x07\x1b]11;?\x07\x1b]13;?\x07\x1b]5;0;?\x07")
            .expect("color stack");
        let s3 = String::from_utf8_lossy(&replies3);
        let p_red = s3.find("\x1b]11;rgb:ffff/0000/0000\x1b\\").expect("red override");
        let p_restored = s3.find("\x1b]11;rgb:1212/1414/1616\x1b\\").expect("restored theme bg");
        assert!(p_red < p_restored, "got: {:?}", s3);
        assert!(s3.contains("\x1b]13;rgb:1111/2222/3333\x1b\\"), "mouse_fg must be restored, got: {:?}", s3);
        assert!(s3.contains("\x1b]5;0;rgb:dddd/eeee/ffff\x1b\\"), "special bold must be restored, got: {:?}", s3);

        // 4. Kitty Graphics a=q precedes DA1 barrier
        let (replies4, _) = session
            .process_pty_output(b"\x1b_Ga=q,i=42,s=1,v=1,f=24;AAAA\x1b\\\x1b[c")
            .expect("kitty query + da1");
        let s4 = String::from_utf8_lossy(&replies4);
        let p_kitty = s4.find("\x1b_Gi=42;OK\x1b\\").expect("kitty OK");
        let p_da1 = s4.find("\x1b[?").expect("DA1");
        assert!(p_kitty < p_da1, "Kitty OK must precede DA1, got: {:?}", s4);

        // 5. OSC 52 clipboard query & custom ClipboardSet preserve raw selection code
        let _ = session
            .process_pty_output(b"\x1b]52;c;?\x07\x1b]52;s0;aGVsbG8=\x07")
            .expect("osc 52 query and set");
        let events = Session::map_serializable_events(&session.drain_raw_events());
        assert!(
            events.iter().any(|e| matches!(e, SerializableTermEvent::ClipboardQuery { selection } if selection == "c")),
            "expected ClipboardQuery in frame events, got: {:?}",
            events
        );
        assert!(
            events.iter().any(|e| matches!(e, SerializableTermEvent::ClipboardSet { selection: Some(ref s), ref data } if s == "s0" && data == "hello")),
            "expected ClipboardSet with raw selection \"s0\", got: {:?}",
            events
        );

        // 6. >64KiB single UTF-8 burst into raw_replay_buf never starts with UTF-8 continuation bytes
        let mut big_utf8 = vec![b'a'];
        while big_utf8.len() < 70 * 1024 {
            big_utf8.extend_from_slice("한".as_bytes());
        }
        session.push_raw_replay(&big_utf8);
        let replay_bytes: Vec<u8> = session.raw_replay_buf.lock().iter().copied().collect();
        assert!(!replay_bytes.is_empty());
        assert_ne!(
            replay_bytes[0] & 0xC0,
            0x80,
            "raw_replay_buf must not start with orphaned UTF-8 continuation byte"
        );
    }
}
