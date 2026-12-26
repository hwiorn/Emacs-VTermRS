# Session Management

## Overview

vtermrs supports session management to allow terminal sessions to survive Emacs crashes and be shared across multiple Emacs instances. Three backends are available:

1. **vtermrs server** - Native Rust server (recommended)
2. **tmux** - Popular terminal multiplexer
3. **Zellij** - Modern terminal workspace

## Quick Start

```elisp
;; Enable session management
(setq vtermrs-enable-session-management t)

;; Auto-detect backend (vtermrs server > tmux > zellij > none)
(setq vtermrs-session-backend 'auto)

;; Start with auto-detected backend
M-x vtermrs-with-session

;; Or use specific backend
M-x vtermrs server  ; Native server
M-x vtermrs-tmux            ; tmux
M-x vtermrs-zellij          ; Zellij
```

## Architecture

### vtermrs server (Native Backend)

```
┌─────────────────────────────────────────┐
│  vtermrs server (separate process)
│  ┌─────────────────────────────────────┐│
│  │ Session 1: PTY ←→ Shell             ││
│  │ Session 2: PTY ←→ Shell             ││
│  │ ...                                 ││
│  └─────────────────────────────────────┘│
│  Unix Socket: /tmp/vtermrs-$USER.sock   │
└─────────────────────────────────────────┘
          ↑
    Unix Socket IPC
          ↓
┌─────────────────────────────────────────┐
│  Emacs + vtermrs-module (client)        │
│  - Connect/reconnect                    │
│  - Rendering                            │
│  - Input forwarding                     │
└─────────────────────────────────────────┘
```

**Features:**
- Native Emacs integration
- Full vtermrs feature support (OSC, images, scrollback)
- No external dependencies
- JSON-based IPC protocol
- Scrollback: the server keeps up to 10,000 lines for each session, and Emacs shows the last `vtermrs-max-scrollback` of them, also after it attaches to a running session

**Status:** ✅ Implemented (server binary ready, PTY integration pending)

### tmux Integration

Uses tmux as session backend. Each vtermrs buffer attaches to a tmux session.

**Pros:**
- Mature, battle-tested
- Rich ecosystem
- Widely available

**Cons:**
- External dependency
- Potential keybinding conflicts
- Loses some vtermrs features (images, OSC protocols)

**Status:** ✅ Fully implemented

### Zellij Integration

Uses Zellij as session backend. Modern alternative to tmux.

**Pros:**
- Modern UI
- Better defaults
- Rust-based

**Cons:**
- Less mature than tmux
- Smaller ecosystem
- Loses some vtermrs features

**Status:** ✅ Fully implemented

## Configuration

### Backend Selection

```elisp
(defcustom vtermrs-session-backend 'auto
  "Session management backend to use.
- `auto': Automatically detect (vtermrs server > tmux > zellij > none)
- `server': Use vtermrs server
- `tmux': Use tmux
- `zellij': Use Zellij
- `none': No session management")
```

### Session Behavior

```elisp
(defcustom vtermrs-session-on-shell-exit 'keep-for-review
  "What to do when shell exits in session mode.
- `destroy': Immediate cleanup
- `keep-for-review': Keep session for N seconds
- `keep-until-detach': Keep until client detaches")

(defcustom vtermrs-session-review-timeout 30
  "Seconds to keep dead session for review.")

;; Both options apply to vtermrs server sessions and are sent when a session
;; is created. A kept session is listed as dead; attaching to it shows its
;; last screen.

(defcustom vtermrs-auto-reattach 'last
  "Auto-reattach behavior when vtermrs server is running.
- `last': Reattach to most recently used session that no terminal here shows
- `ask': Prompt user to select session
- nil: Always create new session")
```

### Process Management

```elisp
(defcustom vtermrs-confirm-kill-processes t
  "Ask before killing running processes on Emacs exit.
When non-nil, prompt user if processes are running.
When nil with session management enabled, sessions are preserved.
When nil without session management, processes are killed silently.")
```

### Buffer Naming

```elisp
(defcustom vtermrs-buffer-name-function #'vtermrs--default-buffer-name
  "Function to generate buffer names for vtermrs terminals.
The function receives a plist with :shell, :cwd, and :title keys
and should return a string for the buffer name.")
```

### Backend-Specific Settings

```elisp
;; tmux
(defcustom vtermrs-tmux-session-prefix "emacs"
  "Prefix for tmux session names created by vtermrs.")

;; Zellij
(defcustom vtermrs-zellij-session-prefix "emacs"
  "Prefix for Zellij session names created by vtermrs.")

;; vtermrs server
(defcustom vtermrs server-path "vtermrs server"
  "Path to vtermrs server executable.")
```

## Usage

### Basic Commands

```elisp
;; Start with auto-detected backend
M-x vtermrs-with-session

;; Use specific backend
M-x vtermrs server
M-x vtermrs-tmux
M-x vtermrs-zellij

;; List all sessions
M-x vtermrs-list-sessions

;; Attach to session
M-x vtermrs-attach-session

;; Kill session
M-x vtermrs-kill-session
```

### Session List UI

`M-x vtermrs-list-sessions` opens an interactive buffer:

| Key | Action |
|-----|--------|
| `RET` | Attach to session |
| `d` | Kill session |
| `n` | Create new session |
| `g` | Refresh list |
| `q` | Quit |

### Mode-line Indicators

Real-time status display:
- `[session:running]` - Session mode, command running
- `[session:idle]` - Session mode, idle
- `[running]` - Direct mode, command running
- (empty) - Direct mode, idle

## Workflows

### Normal Usage

```
1. M-x vtermrs-with-session  → Auto-start backend, create session, attach
2. Work...
3. C-x k (kill buffer)        → Detach (session stays alive)
4. M-x vtermrs-with-session   → Reattach to existing session
```

### Emacs Crash Recovery

```
1. Running long build in terminal
2. Emacs crashes → kill -9 emacs
3. Build continues (backend owns PTY)
4. Restart Emacs
5. M-x vtermrs-list-sessions  → Session visible
6. Attach                     → See build progress
```

### Multiple Emacs Instances

```
1. Emacs A: Attached to session-1 (read-write)
2. Emacs B: M-x vtermrs-attach-session "session-1"
   → Behavior depends on backend:
   - tmux/zellij: Shared session (both can read/write)
   - vtermrs server: Exclusive (second client rejected)
```

## Building vtermrs server

```bash
# Build the server
cargo build --bin vtermrs server --release --no-default-features --features "backend-libvtermrs,backend-wezterm"

# Install (optional)
cp target/release/vtermrs server ~/.local/bin/

# Run manually
./target/release/vtermrs server
```

## IPC Protocol (vtermrs server)

### Client → Server Messages

```json
// Create session
{"type": "Create", "shell": "/bin/zsh", "args": ["-l"], "cwd": "/home/user", "env": {}, "rows": 24, "cols": 80}

// Attach to session
{"type": "Attach", "session_id": "session-abc123", "force": false}

// Detach from session
{"type": "Detach", "session_id": "session-abc123"}

// Send input
{"type": "Input", "session_id": "session-abc123", "data": [104, 101, 108, 108, 111]}

// Resize terminal
{"type": "Resize", "session_id": "session-abc123", "rows": 30, "cols": 120}

// List sessions
{"type": "List"}

// Kill session
{"type": "Kill", "session_id": "session-abc123"}
```

### Server → Client Messages

```json
// Session created
{"type": "Created", "session_id": "session-abc123"}

// Session attached
{"type": "Attached", "session_id": "session-abc123"}

// List of sessions
{"type": "Sessions", "sessions": [...]}

// Success
{"type": "Ok"}

// Error
{"type": "Error", "message": "Session not found"}
```

## Implementation Status

| Feature | vtermrs server | tmux | Zellij |
|---------|------------------------|------|--------|
| Session creation | ✅ | ✅ | ✅ |
| Session listing | ✅ | ✅ | ✅ |
| Session attach | ⏳ PTY pending | ✅ | ✅ |
| Session detach | ⏳ PTY pending | ✅ | ✅ |
| Session kill | ✅ | ✅ | ✅ |
| Auto-reattach | ⏳ | ✅ | ✅ |
| Multi-client | ⏳ | ✅ | ✅ |
| Screen restoration | ⏳ | ✅ | ✅ |
| OSC protocols | ⏳ | ❌ | ❌ |
| Image support | ✅ | ❌ | ❌ |

**Legend:**
- ✅ Implemented
- ⏳ Planned/In Progress
- ❌ Not Supported

## Troubleshooting

### vtermrs server not found

```elisp
;; Set explicit path
(setq vtermrs server-path "/path/to/vtermrs server")
```

### tmux not detected

```bash
# Check if tmux is in PATH
which tmux

# Install tmux
# Ubuntu/Debian: sudo apt install tmux
# macOS: brew install tmux
```

### Zellij not detected

```bash
# Check if zellij is in PATH
which zellij

# Install Zellij
# See: https://zellij.dev/documentation/installation
```

### Session not reattaching

```elisp
;; Check backend status
(vtermrs--get-session-backend)  ; Should return 'server, 'tmux, 'zellij, or 'none

;; List available sessions
M-x vtermrs-list-sessions
```

## Future Enhancements

### vtermrs server (Planned)

1. **PTY Integration** - Full terminal session management
2. **Screen Restoration** - Restore screen state on attach
3. **Multi-client Support** - Exclusive/takeover/shared policies
4. **Image Handling** - Preserve images across sessions

### All Backends

1. **Session Naming** - Custom session names
2. **Session Groups** - Organize sessions by project
3. **Session Persistence** - Save/restore sessions across reboots
4. **Session Sharing** - Share sessions between users

## References

- [tmux](https://github.com/tmux/tmux) - Terminal multiplexer
- [Zellij](https://zellij.dev/) - Modern terminal workspace
- [diss](https://github.com/yazgoo/diss) - Rust dtach implementation
- [dtach](https://github.com/crigler/dtach) - Original detach tool
- [abduco](https://github.com/martanne/abduco) - Session management
