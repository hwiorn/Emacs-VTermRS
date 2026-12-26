# emacs-vtermrs - Architecture & Development Guide

## Project Overview

A Rust rewrite of emacs-libvterm's C module with multiple VT backend support, SIMD-accelerated protocols, and O(1) scrollback.

## Architecture

```
┌─────────────────────────────────────────────────────────────────┐
│                        Emacs (elisp)                            │
│  vtermrs.el: PTY management, process filter, key handling       │
├─────────────────────────────────────────────────────────────────┤
│                    vtermrs-module (Rust)                        │
│  ┌──────────────────────────────────────────────────────────┐   │
│  │              OSC Interceptor (SIMD-accelerated)           │   │
│  │  Clipboard, Hyperlinks, Images, Shell Integration         │   │
│  └──────────────────────────────────────────────────────────┘   │
│  ┌──────────────────────────────────────────────────────────┐   │
│  │                   VT Backend Trait                        │   │
│  │  ┌─────────────┐  ┌─────────────┐  ┌─────────────────┐   │   │
│  │  │ libvterm    │  │ wezterm     │  │ ghostty         │   │   │
│  │  │ (C FFI)     │  │ (Pure Rust) │  │ (Zig)           │   │   │
│  │  └─────────────┘  └─────────────┘  └─────────────────┘   │   │
│  │  ┌─────────────┐                                         │   │
│  │  │ alacritty   │                                         │   │
│  │  │ (Pure Rust) │                                         │   │
│  │  └─────────────┘                                         │   │
│  └──────────────────────────────────────────────────────────┘   │
│  ┌──────────────────────────────────────────────────────────┐   │
│  │                    Core Components                        │   │
│  │  RingScrollback O(1) │ BatchRenderer │ ImageStorage      │   │
│  └──────────────────────────────────────────────────────────┘   │
└─────────────────────────────────────────────────────────────────┘
```

## File Structure

```
emacs-vtermrs/
├── src/
│   ├── lib.rs                 # Module entry, Emacs FFI (#[defun])
│   ├── backend/
│   │   ├── mod.rs             # VtBackend trait, Cell, Color types
│   │   ├── libvterm.rs        # libvterm C FFI wrapper
│   │   ├── libvtermrs.rs      # libvterm-rs Pure Rust backend
│   │   ├── wezterm.rs         # tattoy-wezterm-term backend
│   │   ├── ghostty.rs         # ghostty_vt backend
│   │   └── alacritty.rs       # alacritty_terminal 0.25 backend
│   ├── renderer.rs            # Batch rendering strategies
│   ├── scrollback.rs          # O(1) ring buffer
│   ├── osc_interceptor.rs     # Terminal protocol handler
│   ├── image_storage.rs       # Large image handling
│   ├── event.rs               # TermEvent types
│   ├── tracker.rs             # Feeds backends; follows links and images (module and server)
│   ├── image_update.rs        # Image events for clients of the session server
│   ├── prompts.rs             # Where the prompts of the shell are
│   ├── server_message.rs      # Messages of the session server as Lisp, with rows as text
│   └── terminal_state.rs      # Thread-safe state wrapper
├── crates/
│   ├── ghostty_vt/            # Zig FFI bindings
│   └── ghostty_vt_sys/        # Raw Zig bindings
├── vtermrs.el                 # Main Emacs package
├── vtermrs-compat.el          # vterm.el compatibility layer
├── vtermrs-evil.el            # Bindings for evil, loaded once evil is there
├── benches/backend_bench.rs   # Performance benchmarks
├── test/vterm-test.el         # ERT tests (188 cases)
└── src/bin/vtermrs.rs         # Session server binary
```

---

## Implementation Status

### VT Backends

| Backend | Status | Performance | Notes |
|---------|--------|-------------|-------|
| **libvtermrs(Rust)** | ✅ Production | **Fastest process_input** | Pure Rust port of libvterm, O(1) scroll |
| **wezterm** | ✅ Production | Best prerender_frame | Pure Rust, tattoy-wezterm-term |
| **ghostty** | ✅ Production | Best large_output | Zig-based, requires Zig 0.15.2 |
| **alacritty** | ✅ Production | Best large_output (no Zig) | Pure Rust, alacritty_terminal 0.25 |

**Note**: `backend-libvterm` and `backend-libvtermrs` cannot be enabled simultaneously due to FFI symbol conflicts.

#### Why libvterm(C) and libvtermrs(Rust) Cannot Coexist

Both backends export the same C FFI symbols (e.g., `vterm_new`, `vterm_free`, `vterm_lookup_encoding`, etc.) with `#[no_mangle]` attribute. When both are linked into the same binary:

1. **Symbol collision**: The linker sees duplicate definitions of the same symbols
2. **Version script conflict**: Rust's linker generates a version script expecting these symbols, but only one implementation can provide them
3. **Runtime ambiguity**: Even if linking succeeded, the wrong implementation might be called

**Solution**: Use `--no-default-features` and enable only ONE of `backend-libvterm` or `backend-libvtermrs`:

```bash
# Use libvterm (C) - production ready
cargo build --no-default-features --features "backend-libvterm,backend-wezterm"

# Use libvtermrs (Rust) - experimental
cargo build --no-default-features --features "backend-libvtermrs,backend-wezterm"
```

### Terminal Protocols (OSC Interceptor)

| Protocol | Status | Description |
|----------|--------|-------------|
| OSC 0/1/2 | ✅ | Window title, icon name |
| OSC 4/10-12 | ✅ | Color palette |
| OSC 21 | ✅ | Colors of Kitty by name; no transparency, `cursor_text` or `visual_bell`. Names of X11 colors also count in OSC 4 and 10 to 19 |
| OSC 7 | ✅ | Directory change, also with OSC 51;A of vterm's shell files |
| OSC 8 | ✅ | Hyperlinks, also on the alternate screen |
| OSC 52 | ✅ | Clipboard |
| OSC 133 | ✅ | Shell integration; `C-c C-p` and `C-c C-n` move between prompts |
| OSC 1337 | ✅ | iTerm2 images/files |
| Kitty Graphics | ✅ | APC G sequences, chunked transfer, shared memory (t=s), display size (c/r), delete by image, place, z-index or all; the capital letters of the selectors by place do not free the data, images at Unicode placeholders (U=1, `vtermrs--show-placeholders`). Animation (a=f/a) and composition (a=c) are parsed but not rendered |
| Sixel Graphics | ✅ | DCS Pq sequences, palette support |
| Kitty Keyboard | ✅ | CSI > u, < u, ? u |
| Mouse Modes | ✅ | DEC 1000/1002/1003 with 1005/1006/1015/1016; the wheel sends arrow keys on the alternate screen (`vtermrs-alternate-scroll`), whatever mode 1007 says |
| Dark or light theme | ✅ | CSI ? 996 n, and mode 2031 to be told when it changes |
| OSC 99 | ✅ | Notifications of Kitty in parts; no icons, buttons or sounds |

### Rendering

| Feature | Status | Notes |
|---------|--------|-------|
| Overlay rendering | ✅ | Full screen updates |
| Text-property rendering | ✅ | Partial updates |
| Row-diff rendering | ✅ | Hash-based change detection |
| Char-diff rendering | ✅ | similar crate |
| Pre-rendering | ✅ | Rust prepares frame data |
| Frame coalescing | ✅ | 144fps default |
| Rayon parallel rendering | ✅ | `prerender_frame()`, `prerender_diff()` |
| Underline style rendering | ✅ | Single, Double, Curly (wave), Dotted, Dashed |
| Underline color rendering | ✅ | `:underline (:color "#RGB" :style ...)` |

### Other Features

| Feature | Status | Notes |
|---------|--------|-------|
| Ring buffer scrollback | ✅ | O(1) push/pop |
| Virtual scrollback | ✅ | Lazy load, sliding window |
| Image storage | ✅ | Chunked, FIFO eviction, 64KB threshold |
| SIMD base64 | ✅ | base64-simd, 8-9 GB/sec |
| LUT hex parsing | ✅ | LUT-based, 33333M ops/sec for color parsing |
| Async event channel | ✅ | Emacs 27+ (timer polling), Emacs 28+ (`open_channel`) |
| Input methods of Emacs | ✅ | `C-c C-e` reads text in the minibuffer; they do not work in the terminal itself |
| Session management | ✅ | tmux/Zellij ✅, vtermrs server ✅ |

---

## Completed Features ✅

### Recently Implemented

**Server Mode (vtermrs server):**
- ✅ vtermrs server PTY integration (portable-pty)
- ✅ Unix socket IPC in vtermrs.el (JSON protocol)
- ✅ Session create/attach/detach/list/kill operations
- ✅ Process state tracking (alive/dead detection)
- ✅ PTY resize support
- ✅ VT parsing on server side (Frame protocol)
- ✅ The module reads the messages of the server and makes the text of the rows (`src/server_message.rs`); without it, or with an older one, Elisp does so more slowly
- ✅ Links and images in server mode, also for a client that attaches later (at most 20 MB of images)
- ✅ Scrollback in server mode, also on attach: frames say which lines the server has (at most 10,000), and Emacs asks for the ones it lacks (`GetHistory`), up to `vtermrs-max-scrollback`
- ✅ DWIM mode selection (`M-x vtermrs` auto-detects best mode)

**TRAMP Integration:**
- ✅ Remote vtermrs server connection via SSH tunnel
- ✅ Remote server binary installation (`M-x vtermrs-install-server`)
- ✅ Remote server startup (`M-x vtermrs-start-remote-server`)
- ✅ Fallback to Direct mode if remote server unavailable

**Installation & Compilation:**
- ✅ Prebuilt module download from GitHub releases
- ✅ Module compilation via `cargo build`
- ✅ First-run installation prompt (download or compile)
- ✅ Server binary installation (local and remote)

**Backend Improvements:**
- ✅ libvtermrs default colors (VTermColor::rgb API)
- ✅ Resize callback (window-size-change-functions)

**Build System:**
- ✅ Linux releases need glibc 2.28 or newer (`scripts/check-glibc.sh`); musl only by building from source
- ✅ Zig musl configuration for ghostty backend
- ✅ Cross-compilation build script (scripts/build-cross.sh)
- ✅ GitHub Actions CI workflow

**Supported Platforms:**
- ✅ Linux x86_64 (glibc 2.28)
- ✅ Linux aarch64 (glibc 2.28)
- ✅ macOS x86_64
- ✅ macOS aarch64 (Apple Silicon)
- 🚧 Windows x86_64 (MSVC/GNU) - Build infrastructure ready, runtime support incomplete
- 🚧 Windows aarch64 (MSVC) - Build infrastructure ready, runtime support incomplete

**Platform/Backend Compatibility Matrix:**

| Backend | Linux | macOS | Windows | Notes |
|---------|-------|-------|---------|-------|
| **libvtermrs** | ✅ | ✅ | ⚠️ | C FFI (libvterm-rs), not verified on Windows |
| **wezterm** | ✅ | ✅ | ✅ | Pure Rust, recommended for Windows |
| **alacritty** | ✅ | ✅ | ✅ | Pure Rust, alacritty_terminal 0.25 |
| **ghostty** | ✅ | ✅ | ❌ | Requires Zig 0.15.2, Unix only |
| **libvterm** | ✅ | ✅ | ❌ | C library, Unix only |

**Default Backend Selection:**
- Unix (Linux/macOS): `libvtermrs` → `wezterm` → `ghostty` → `alacritty`
- Windows: `wezterm` → `alacritty` (pure Rust only)

The backend is auto-selected via `vtermrs--effective-backend` which queries available backends at runtime.

## Remaining Features

### Low Priority

| Feature | Effort | Status | Description |
|---------|--------|--------|-------------|
| Windows runtime support | 8-16hr | 🚧 | PTY alternatives (ConPTY), Named pipes, PostMessage. Build infrastructure complete. |
| Session naming/grouping | 2-4hr | ⏳ | Advanced session management features |

### Not Applicable

| Feature | Reason |
|---------|--------|
| Kitty remote control | Protocol for controlling Kitty app externally, not a terminal emulator feature |

---

## Development Guide

### Building

```bash
# Default (libvtermrs + wezterm + alacritty, no Zig needed)
cargo build --release --no-default-features --features "backend-libvtermrs,backend-wezterm,backend-alacritty"

# With ghostty (requires Zig 0.15.2)
ZIG=/path/to/zig cargo build --release --features "backend-ghostty"

# Windows-compatible build (pure Rust backends only)
cargo build --release --no-default-features --features "backend-wezterm,backend-alacritty"

# Build session server binary
cargo build --release --bin vtermrs --no-default-features --features "backend-libvtermrs,backend-wezterm"

# Cross-compilation for all platforms
./scripts/build-cross.sh
```

### Session Server

The `vtermrs` binary is a standalone session server that manages terminal sessions independently of Emacs:

```bash
# Run the session server
./target/release/vtermrs

# In Emacs, enable session management
(setq vtermrs-enable-session-management t)
(setq vtermrs-session-backend 'server)
```

**Features:**
- Sessions survive Emacs crashes
- PTY management via `portable-pty`
- Unix socket IPC (JSON protocol)
- Session create/attach/detach/list/kill operations

See [docs/SESSION_MANAGEMENT.md](docs/SESSION_MANAGEMENT.md) for details.

### Installation

vtermrs supports automatic installation of both the Emacs module and the session server binary.

**Module Installation:**
```elisp
;; On first run, vtermrs prompts: [d]ownload prebuilt, [c]ompile from source, [q]uit?

;; Manual commands:
M-x vtermrs-download-module   ; Download prebuilt from GitHub releases
M-x vtermrs-compile-module    ; Compile from source with cargo
```

**Server Binary Installation:**
```elisp
;; Local installation
M-x vtermrs-install-server    ; Install to ~/.local/bin/vtermrs
M-x vtermrs-start-server      ; Start local server (installs if needed)

;; Remote installation (from TRAMP buffer)
M-x vtermrs-install-server    ; Install on remote host
M-x vtermrs-start-remote-server ; Start remote server (installs if needed)
```

**Configuration:**
```elisp
;; Module installation directory
(setq vtermrs-install-dir "~/.emacs.d/vtermrs/")

;; Server binary installation directory
(setq vtermrs-server-install-dir "~/.local/bin/")

;; Cargo features for compilation
(setq vtermrs-compile-features '("backend-libvtermrs" "backend-wezterm" "backend-alacritty"))
```

### DWIM Mode Selection

`M-x vtermrs` automatically selects the best mode:

| Situation | Mode Selected |
|-----------|---------------|
| TRAMP path + remote server running | Server mode (SSH tunnel) |
| TRAMP path + no remote server | Direct mode (fallback) |
| Local + vtermrs server running | Server mode |
| Local + no server | Direct mode |

**Explicit mode commands:**
- `M-x vtermrs-direct` - Always use Direct mode (local PTY)
- `M-x vtermrs-session-server` - Always use Server mode (requires server)
- `M-x vtermrs-remote` - Always use remote server (requires TRAMP path)

### Testing

```bash
# Rust tests
cargo test --features "backend-libvterm,backend-wezterm" --lib

# ERT tests (GitHub runs them on Linux with Emacs 27.1 to 30.2, see .github/workflows/test.yml,
# also test/vtermrs-gui-test.el on a graphical frame and test/vtermrs-server-e2e.el)
./run_test.sh

# Benchmarks
cargo build --release --bin backend_bench --features "backend-libvterm,backend-wezterm"
./target/release/backend_bench              # Backend benchmarks
./target/release/backend_bench --interceptor # OSC interceptor benchmarks
```

### Releasing

A tag `v*` starts `.github/workflows/build.yml`: it checks the version, runs all of
`test.yml`, builds for six platforms, and publishes a GitHub release with the archives,
modules, servers and `SHA256SUMS.txt`. Nothing is published if any of these fails.

```bash
# After setting the same version in Cargo.toml, vtermrs.el (twice), vtermrs-compat.el,
# vtermrs-evil.el and vtermrs-detached.el:
./scripts/check-version.sh refs/tags/v0.1.63

# First the same without publishing, as only this builds and tests on Windows:
gh workflow run build.yml --ref BRANCH

# Once that passed for the commit:
git tag v0.1.63 && git push origin v0.1.63
```

### Adding a New Backend

1. Create `src/backend/mybackend.rs`
2. Implement `VtBackend` trait
3. Add feature flag in `Cargo.toml`
4. Register in `src/lib.rs` backend selection

### Adding a New Protocol

1. Add parsing in `src/osc_interceptor.rs`
2. Define event in `src/event.rs`
3. Handle in `src/lib.rs` `drain_events()`
4. Add Elisp handler in `vtermrs.el`

---

## Benchmarks

### Backend Performance

| Metric | libvtermrs(Rust) | wezterm | alacritty |
|--------|------------------|---------|-----------|
| process_input | **518K ops/s** | 380K ops/s | 238K ops/s |
| large_output | 18.7 MB/s | 17.7 MB/s | **23.3 MB/s** |
| resize | **53.6M ops/s** | 304K ops/s | 2.3K ops/s |
| get_rows_batch | 25.4K ops/s | **56.3K ops/s** | 36.2K ops/s |
| korean_output | **31.5 MB/s** | 18.6 MB/s | 13.6 MB/s |
| prerender_frame (24x80) | 7.1K ops/s | **9.7K ops/s** | 7.9K ops/s |

**Note**: libvtermrs(Rust) outperforms wezterm in process_input after O(1) scroll optimization. ghostty backend requires Zig 0.15.2 and is not included in this benchmark.

### OSC Interceptor Performance

| Protocol | Throughput |
|----------|------------|
| Plain text | 273 MB/sec |
| Large TUI | 547 MB/sec |
| OSC sequences | 2.0-2.9M ops/sec |
| iTerm2 image (64KB) | 901 MB/sec |
| Base64 SIMD | 8-9 GB/sec |

---

## Key Design Decisions

### PTY Management: Emacs-side

PTY is managed by Emacs (`make-process`), not Rust. This maintains compatibility with existing vterm.el patterns.

```
Shell stdout → Emacs process filter → vtermrs--write-input → VT parser → Screen state
Key press → vtermrs--update → VT keyboard → output_read() → Emacs → Shell stdin
```

### Unified Scrollback Layer

All backends convert to unified `Cell` structure → `RingScrollback` → single `Renderer`. This avoids N renderers for N backends.

### OSC Interceptor Before Backend

Terminal protocols (OSC, APC) are intercepted before reaching the VT backend. This makes protocol support backend-agnostic.

```
PTY Output → OscInterceptor → Backend (libvterm/wezterm/ghostty/alacritty)
                   │
                   ▼
            TermEvent → Elisp Handler
```

---

## Backend Limitations

### Alacritty Backend

The alacritty backend uses `alacritty_terminal 0.25` crate. Some terminal escape sequences behave differently:

| Sequence | Expected | Alacritty Behavior | Test Status |
|----------|----------|-------------------|-------------|
| CSI ?1048 h/l | Save/restore cursor position | Does not restore cursor position correctly | Skipped |

**CSI ?1048 h/l (DECSET/DECRST 1048)**: This sequence should save cursor position on `h` and restore on `l`. Alacritty's implementation does not restore the cursor to the saved position. This is a known behavioral difference in alacritty_terminal. The test `test_cursor_save_1048` is skipped for alacritty backend.

Overlines (SGR 53) are not shown: `alacritty_terminal` does not know them.

Moving the cursor up or down by a count (CSI A, B, E, F) does not stop at the margins of the scrolling region (DECSTBM).

### Wezterm Backend

- A wide character is put into a single free last column instead of the next row.
- A blank row with a background loses it beyond the width of a narrower screen, also when the screen gets wider again.
- While left and right margins (mode 69) are on, ICH does nothing outside of the rows of the scrolling region.
- Of bold and faint, only the last one counts. The other backends keep both.
- On screens of a few short rows, a row of emoji or rare characters can lose the mark of its wrap, so that copied text has a newline there.

- wezterm and ghostty ignore an empty last parameter of SGR (`CSI 9;m`), which resets the attributes elsewhere.
- wezterm and ghostty give an emoji of several characters, such as one with the color of its skin, two cells. Emacs counts the cells of each character, so clicks right of it in the same line are off. This also holds for sessions of the server with these backends.

### Ghostty Backend

Inserting and deleting lines (CSI L, M) moves the cursor to the first column, as the manuals of DEC say. The other backends leave it in its column.

### evil-collection

`vtermrs-evil.el` binds the commands of normal state after evil-collection does, as those of evil-collection take a row of the screen for the line. In insert state the keys of evil-collection count. Motions by words stop where a row wraps, also within a word.

### Performance Characteristics

- **Resize**: Alacritty has significantly slower resize performance (2.2K ops/s vs 309K ops/s for wezterm, **140x slower**) due to its full grid reflow algorithm that recalculates line wrapping for all rows including history
- **Process Input**: Moderate performance (253K ops/s), 2.4x faster than libvterm
- **Large Output**: Good throughput (24.3 MB/s), 2.3x faster than libvterm
- **Recommended for**: Fixed-size terminals, pure Rust preference (no Zig/C dependencies)
- **Not recommended for**: Frequent window resizing, tmux/screen usage

---

## References

- [emacs-libvterm](https://github.com/akermu/emacs-libvterm) - Original C implementation
- [emacs-module-rs](https://github.com/ubolonton/emacs-module-rs) - Rust Emacs bindings
- [tattoy-wezterm-term](https://crates.io/crates/tattoy-wezterm-term) - WezTerm fork
- [ghostty](https://github.com/ghostty-org/ghostty) - Zig terminal

See also:
- [docs/OPTIMIZATION.md](docs/OPTIMIZATION.md) - Rendering optimization details
- [docs/BACKEND_OPTIMIZATION_SUMMARY.md](docs/BACKEND_OPTIMIZATION_SUMMARY.md) - Backend benchmarks
- [docs/SCROLLBACK_FIX.md](docs/SCROLLBACK_FIX.md) - Scrollback implementation
