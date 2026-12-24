<p align="center">
  <img src="docs/logo.svg" alt="emacs-vtermrs logo" width="128" height="128">
</p>

<h1 align="center">emacs-vtermrs</h1>

<p align="center">
  <em>Pronounced: "vee-term-ers" or "vee-term-R-S"</em>
</p>

<p align="center">
  <strong>High-performance multi-backend terminal emulator for Emacs, written in Rust</strong>
</p>

<p align="center">
  <a href="#quick-start">Quick Start</a> •
  <a href="#backends">Backends</a> •
  <a href="#features">Features</a> •
  <a href="#benchmarks">Benchmarks</a> •
  <a href="#installation">Installation</a> •
  <a href="#session-server--tramp">Session Server</a> •
  <a href="#testing">Testing</a>
</p>

<p align="center">
  <img src="docs/demo.gif" alt="emacs-vtermrs live demo in GNU Emacs 31.1" width="100%">
</p>

---

## Overview

**emacs-vtermrs** is a fast, memory-safe Rust terminal emulator dynamic module and standalone session server for GNU Emacs, designed as a modern successor to [emacs-libvterm](https://github.com/akermu/emacs-libvterm) (with a drop-in compatibility layer in `vtermrs-compat.el`).

### Highlights

- **4 Production VT Backends (runtime-swappable)**:
  - **`libvtermrs`** — Pure Rust port of `libvterm` with ARM64 NEON / x86_64 SSE2 SIMD ASCII scanning
  - **`ghostty`** — Powered by official [`ghostty-vt`](https://crates.io/crates/ghostty-vt) (`libghostty-vt` 1.0 prebuilt static library, **no Zig required**)
  - **`wezterm`** — Pure Rust (`tattoy-wezterm-term`) with `SequenceNo` partial row damage tracking
  - **`alacritty`** — Pure Rust (`alacritty_terminal` 0.26) with `TermDamage` partial row tracking
- **Zero-Overlay Batched Emacs Renderer**:
  - 100% `put-text-property` (no `make-overlay` overhead) with batched single `delete-region` + `insert`
  - `xxh3_64` SIMD row hashing, 144fps PTY frame coalescing, and 0ms terminal query (`CPR`/`DA1`) flush
  - **4,588 – 7,390 FPS** full 24×80 multi-color CJK + ASCII rendering and **51,200 – 87,700+ FPS** incremental 1-row typing in Emacs 31.1
- **O(1) Tiered Ring-Buffer & `zstd` Scrollback Compression**: Hot tier (1,024 recent lines uncompressed for O(1) access) + Cold tier (256-line `zstd` level-3 compressed blocks with O(1) head-offset eviction & 1-block decode cache — up to **94× / -98.9%** cold-tier memory reduction); full wide-char (CJK/Hangul/emoji) and color preservation
- **Modern Terminal Protocols**: OSC 0/1/2/4/7/8/10–14/52/133/1337, Kitty Graphics & Keyboard (CSI-u), Sixel, DEC Mouse 1000/1002/1003/1005/1006/1015/1016, DEC 2026 Synchronized Output
- **Persistent Session Server & TRAMP**: Sessions survive Emacs restarts/crashes via Unix socket IPC and SSH tunneling
- **Prebuilt Multi-Platform Releases**: Automated GitHub Actions builds for **6 platforms** — macOS (Apple Silicon / Intel), Linux (`x86_64` / `aarch64`), and Windows (`x86_64` / `aarch64`)

---

## Quick Start

### Option 1: Download Prebuilt Binary (Fastest)

```elisp
(add-to-list 'load-path "/path/to/emacs-vtermrs")
(require 'vtermrs)

;; Download both the prebuilt dynamic module and standalone session server binary
;; M-x vtermrs-download-module-and-server
;; (Or individually: M-x vtermrs-download-module / M-x vtermrs-install-server)

;; Start a terminal
;; M-x vtermrs
```

### Option 2: Build from Source

```bash
# Build all 4 backends (no Zig or C libvterm required)
cargo build --release --lib --bin vtermrs

# Add to ~/.emacs.d/init.el
echo '(add-to-list '\''load-path "/path/to/emacs-vtermrs")' >> ~/.emacs.d/init.el
echo '(require '\''vtermrs)' >> ~/.emacs.d/init.el
```

---

## Backends

Switch backends at any time via `vtermrs-backend` (`'libvtermrs`, `'ghostty`, `'wezterm`, `'alacritty`, or `'auto`):

```elisp
(setq vtermrs-backend 'ghostty)    ; Fastest bulk output (700+ MB/s)
(setq vtermrs-backend 'alacritty)  ; Fastest Emacs typing & full-frame FPS
(setq vtermrs-backend 'libvtermrs) ; Fastest small input & Korean parsing
(setq vtermrs-backend 'wezterm)    ; Fastest resize & pure Rust
```

### Platform Compatibility

| Backend | macOS (arm64/x64) | Linux (x64/arm64/armv7) | Windows (x64/arm64)¹ | Notes |
|---|:---:|:---:|:---:|---|
| **`libvtermrs`** | ✅ | ✅ | ✅ | Pure Rust port of libvterm (NEON/SSE2 SIMD) |
| **`ghostty`** | ✅ | ✅ | ✅ | Official `ghostty-vt` 0.9 (`libghostty-vt` 1.0 prebuilt) |
| **`wezterm`** | ✅ | ✅ | ✅ | Pure Rust (`tattoy-wezterm-term`) |
| **`alacritty`** | ✅ | ✅ | ✅ | Pure Rust (`alacritty_terminal` 0.26) |

> **¹ Windows note:** All 4 VT backends are compiled and bundled in the Windows (`x86_64` / `aarch64`) prebuilt dynamic module via CI. However, Windows interactive PTY (ConPTY) and Unix-socket session server IPC are still experimental compared to macOS/Linux.

---

## Benchmarks

Measured on **Apple M2 Max** (`aarch64-apple-darwin25.6.0`) with `--release` (`v0.1.28`, `./target/release/backend_bench`, and **GNU Emacs 31.1**).

### Live Emacs 31.1 Buffer Rendering (24×80 Colored CJK + ASCII)

Measured via `vtermrs--redraw` across 500 full frames (all 24 rows updated with 24-bit RGB + Korean `한글` + ASCII per frame) and 2,000 incremental 1-row typing frames:

| Backend | Full 24×80 Frame (All 24 Rows Changed) | Incremental Typing (1-Row Update) |
|---|---:|---:|
| **alacritty** | **7,390 FPS** (0.14 ms/frame) | **87,704 FPS** (0.011 ms/frame) |
| **libvtermrs** | **6,213 FPS** (0.16 ms/frame) | **79,265 FPS** (0.013 ms/frame) |
| **ghostty** | **4,980 FPS** (0.20 ms/frame) | **51,237 FPS** (0.020 ms/frame) |
| **wezterm** | **4,588 FPS** (0.22 ms/frame) | **71,157 FPS** (0.014 ms/frame) |

### Pure VT Backend Throughput (`--release`, `./target/release/backend_bench`)

| Metric | libvtermrs | ghostty | wezterm | alacritty |
|---|---:|---:|---:|---:|
| `process_input` (ops/s) | **1.47M** | 880K | 907K | 1.40M |
| `large_output` (MB/s) | 53.9 | **942.4** | 40.4 | 130.6 |
| `korean_output` (MB/s) | **75.8** | 61.9 | 42.5 | 68.7 |
| `ls_style_output` (MB/s) | 69.6 | **244.3** | 42.6 | 149.9 |
| `get_cell` (M cells/s) | 102.6M | 50.7M | 94.9M | **118.9M** |
| `get_rows_batch` (ops/s) | 78.4K | 22.0K | **131.9K** | 117.4K |
| `resize` (ops/s) | 72.9K | 49.4K | **587.8K** | 3.5K |
| `prerender_frame 24×80` (ops/s) | 26.6K | **35.4K** | 32.4K | 30.0K |
| `render_cells_to_hash` (ops/s) | 1.10M | **1.12M** | 1.10M | 1.06M |

### OSC Interceptor, SIMD & Scrollback Compression (`--release`)

| Component | Measured Result |
|---|---|
| Plain text passthrough (`memchr` SIMD) | **2,590.3 MB/s** (`large_passthrough`: **1,951.9 MB/s**) |
| OSC sequence parsing | **2.32M – 3.10M ops/s** (Kitty Keyboard: **10.46M ops/s**) |
| Image protocols (64 KB) | iTerm2: **567.9 MB/s** / Kitty chunked: **613.8 MB/s** |
| Base64 SIMD decode (`base64-simd`, 1 MB) | **9.71 GB/s** (`9,709.5 MB/s`) |
| `zstd` Cold-Tier Scrollback (3,000 colored 80-col lines, 7 cold blocks) | `1,603,868 B` → `17,034 B` (**94.2×**, **-98.9%** memory) |

---

## Features

### Terminal Protocols

| Protocol | Status | Description |
|---|:---:|---|
| OSC 0 / 1 / 2 | ✅ | Window title & icon name |
| OSC 4 / 10–12 | ✅ | Color palette queries & updates |
| OSC 7 | ✅ | Current working directory tracking (`file://`) |
| OSC 8 | ✅ | Clickable hyperlinks |
| OSC 52 | ✅ | Clipboard read/write |
| OSC 133 | ✅ | Shell integration (prompt jumping) |
| OSC 1337 | ✅ | iTerm2 inline images & file transfers |
| Kitty Graphics | ✅ | APC G chunked images, shared memory, images at Unicode placeholders |
| Sixel Graphics | ✅ | DCS Pq palette images |
| Kitty Keyboard | ✅ | Enhanced keyboard protocol (`CSI > u` / `< u` / `? u`) |
| Mouse Modes | ✅ | DEC 1000 / 1002 / 1003 / 1006 (SGR) |
| Underline Styles | ✅ | Single, Double, Curly (wave), Dotted, Dashed + underline color |

---

## Installation & Configuration

### `use-package` Example

```elisp
(use-package vtermrs
  :load-path "/path/to/emacs-vtermrs"
  :commands (vtermrs vtermrs-direct vtermrs-session-server vtermrs-remote)
  :custom
  (vtermrs-backend 'auto)               ; or 'ghostty, 'alacritty, 'libvtermrs, 'wezterm
  (vtermrs-render-method 'normal)       ; 100% text-property batched renderer (recommended)
  (vtermrs-enable-frame-coalescing t)   ; 144fps coalescing
  (vtermrs-version "latest")            ; or pinned tag like "0.1.0"
  (vtermrs-max-scrollback 10000))
```

### Drop-in `vterm.el` Compatibility

```elisp
(require 'vtermrs-compat)
;; Existing packages expecting `vterm-mode` / `vterm-send-string` work seamlessly.
```

- `M-x vterm` goes to the terminal `*vterm*` or creates it. A number (`C-u 2 M-x vterm`)
  means the terminal with that number, and a plain `C-u` always creates a new one.
- [multi-vterm](https://github.com/suonlight/multi-vterm) works: load `vtermrs-compat`
  before it. Its terminals always run in Direct mode.
- Options of `vterm.el` that count: `vterm-shell`, `vterm-tramp-shells`, `vterm-buffer-name`,
  `vterm-buffer-name-string`, `vterm-max-scrollback`, `vterm-kill-buffer-on-exit`,
  `vterm-environment`, `vterm-term-environment-variable`, `vterm-eval-cmds`,
  `vterm-keymap-exceptions`, `vterm-copy-exclude-prompt` and
  `vterm-clear-scrollback-when-clearing`.
- Terminals can be bookmarked (`C-x r m`).
- Packages that advise `vterm--filter` or `vterm--window-adjust-process-window-size`, such as
  claude-code.el and claude-code-ide.el, get the output and the size of the terminals.
  Load `vtermrs-compat` before the first terminal for that.

### Evil

With [evil](https://github.com/emacs-evil/evil), `vtermrs-evil.el` is loaded by itself. It needs
neither evil-collection nor `vtermrs-compat`, and works with both.

| State | Keys | |
|---|---|---|
| insert | `C-a` `C-e` `C-r` `C-w` `C-d` … | Go to the shell |
| insert | `ESC` | Normal state; after `C-c C-z` it goes to the program, for vim in this terminal |
| normal | `i` `a` `I` `A` `x` `X` `d` `D` `c` `C` `s` `S` `r` `p` `P` `u` | Change the command line, also one that wraps, with counts, registers and motions |
| normal | `[[` `]]` `gk` `gj` | Previous and next prompt |
| normal | `G` | Cursor of the terminal |
| copy mode | `RET` / `q` `i` `a` | Copy and leave / leave |

In the lists of sessions, `K` is for `k` and `gr` for `g`. Set `vtermrs-evil-bindings` to nil
before loading to have none of this.

### Images of Claude Code and Other Programs

Graphical frames show images of the Kitty, iTerm2 and Sixel protocols, also in
sessions of the server. Some programs show images only in terminals that they
know by name. Claude Code, for example, shows its image thumbnails in Kitty and
Ghostty only. Let new terminals pass for one of these:

```elisp
(setq vtermrs-identify-as 'ghostty) ; or 'kitty
```

Programs may then use other features of that terminal too, some of which vtermrs lacks.

### Mouse

Programs that use the mouse get clicks, drags and the wheel, also in `emacs -nw` with
`xterm-mouse-mode`. In programs that show a whole screen without using the mouse, such as
`less` and `man`, the wheel sends arrow keys. With Shift, Control or Meta it scrolls the
window; set `vtermrs-alternate-scroll` to nil to have that always.

### Several Terminals

| Key | Command | |
|---|---|---|
| `C-c C-b` | `vtermrs-switch-buffer` | Choose one of the open terminals; with `C-u` in another window |
| `C-c >` / `C-c <` | `vtermrs-next-buffer` / `vtermrs-previous-buffer` | Go through them in the order of their names |

These include the terminals of `vterm`, multi-vterm and the session server. From other
buffers, use `M-x vtermrs-switch-buffer`. `M-x vtermrs-list-sessions` is for sessions of the
server, tmux or Zellij, which need no buffer.

### Prebuilt Binary Commands

- `M-x vtermrs-download-module-and-server` — Download both prebuilt Emacs module and `vtermrs` server binary in one step
- `M-x vtermrs-download-module` — Download prebuilt Emacs module only from GitHub Releases
- `M-x vtermrs-compile-module` — Compile module locally with `cargo`
- `M-x vtermrs-install-server` — Download `vtermrs` server binary only (local or remote over TRAMP)
- `M-x vtermrs-start-server` / `M-x vtermrs-start-remote-server` — Start local or remote session daemon

---

## Session Server & TRAMP

The standalone `vtermrs` binary manages persistent PTY sessions independently of Emacs:

```bash
# Start the session daemon
vtermrs -b ghostty server

# Or let Emacs start and connect automatically
```

```elisp
(setq vtermrs-enable-session-management t)
(setq vtermrs-session-backend 'server)
```

`M-x vtermrs` automatically picks the best mode:
- **TRAMP buffer + remote `vtermrs` server** → Remote Server mode over SSH tunnel
- **Local + `vtermrs` server running** → Local Server mode (sessions survive Emacs crashes)
- **Otherwise** → Direct mode (Emacs-managed local PTY)

Explicit commands: `M-x vtermrs-direct`, `M-x vtermrs-session-server`, `M-x vtermrs-remote`.

---

## Testing

```bash
# Full local CI (Rust release build, 1,215 lib + 7 bin tests, 597 ERT tests, byte-compile audit, YAML check)
./scripts/ci-local.sh --quick

# Server integration tests (12 passed)
cargo test --test server_integration

# Release benchmarks
cargo build --release --bin backend_bench
./target/release/backend_bench
./target/release/backend_bench --interceptor
```

---

## Architecture

```
Emacs (vtermrs.el)
  ├── Direct Mode: PTY -> OscInterceptor -> VtBackend -> RingScrollback -> Batched Text-Property Renderer
  └── Server Mode: Unix Socket (JSON/rkyv) <-> vtermrs daemon (portable-pty + VtBackend)

VtBackend Trait:
  ├── LibvtermrsBackend (libvterm-rs, Pure Rust + NEON/SSE2 SIMD)
  ├── GhosttyBackend    (ghostty-vt 0.9 / libghostty-vt 1.0)
  ├── WeztermBackend    (tattoy-wezterm-term, Pure Rust)
  └── AlacrittyBackend  (alacritty_terminal 0.26, Pure Rust)
```

---

## License & Acknowledgments

- Inspired by [emacs-libvterm](https://github.com/akermu/emacs-libvterm), [ghostel](https://github.com/dakra/ghostel), and [emacs-libgterm](https://github.com/rwc9u/emacs-libgterm)
- Built with [emacs-module-rs](https://github.com/ubolonton/emacs-module-rs), [ghostty-vt](https://crates.io/crates/ghostty-vt), [alacritty_terminal](https://github.com/alacritty/alacritty), [tattoy-wezterm-term](https://crates.io/crates/tattoy-wezterm-term), and [libvterm-rs](https://github.com/hwiorn/libvterm-rs)
