#!/bin/bash
# run_vanilla.sh - Run vtermrs in vanilla Emacs environment
#
# This script starts Emacs with no user configuration, loading only vtermrs.
# Useful for testing vtermrs without interference from other packages.
#
# Usage:
#   ./scripts/run_vanilla.sh                    # Run with auto-detected backend
#   ./scripts/run_vanilla.sh --backend wezterm  # Run with specific backend
#   ./scripts/run_vanilla.sh -nw                # Run in terminal mode
#   ./scripts/run_vanilla.sh --debug            # Run with debug output
#   ./scripts/run_vanilla.sh --build            # Build module before running
#
# Available backends: libvtermrs, wezterm, ghostty, alacritty

set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(dirname "$SCRIPT_DIR")"

RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m'

echo -e "${GREEN}vtermrs - High-performance terminal emulator for Emacs${NC}"
echo "======================================================="
echo ""

EMACS_ARGS=""
DEBUG_MODE=""
BUILD_MODE=""
BACKEND=""

while [[ $# -gt 0 ]]; do
	case $1 in
	--debug)
		DEBUG_MODE="1"
		shift
		;;
	--build)
		BUILD_MODE="1"
		shift
		;;
	--backend|-b)
		BACKEND="$2"
		shift 2
		;;
	--backend=*)
		BACKEND="${1#*=}"
		shift
		;;
	*)
		EMACS_ARGS="$EMACS_ARGS $1"
		shift
		;;
	esac
done

if [ -n "$BACKEND" ]; then
	case "$BACKEND" in
	libvtermrs|wezterm|ghostty|alacritty)
		echo -e "Backend: ${GREEN}$BACKEND${NC}"
		;;
	*)
		echo -e "${RED}Error: Unknown backend '$BACKEND'${NC}"
		echo "Available backends: libvtermrs, wezterm, ghostty, alacritty"
		exit 1
		;;
	esac
else
	echo -e "Backend: ${YELLOW}auto-detect${NC}"
fi

# Check for Emacs
if ! command -v emacs &>/dev/null; then
	echo -e "${RED}Error: Emacs not found in PATH${NC}"
	exit 1
fi

EMACS_VERSION=$(emacs --version | head -1)
echo -e "Emacs: ${EMACS_VERSION}"

# Check Emacs version (need 27+ for dynamic modules)
EMACS_MAJOR=$(emacs --version | head -1 | grep -oE '[0-9]+' | head -1)
if [ "$EMACS_MAJOR" -lt 27 ]; then
	echo -e "${RED}Error: vtermrs requires Emacs 27+ for dynamic module support${NC}"
	echo -e "${RED}Current version: $EMACS_MAJOR${NC}"
	exit 1
fi

echo ""

# Build module if requested
if [ -n "$BUILD_MODE" ]; then
	echo "Building vtermrs module..."
	cd "$PROJECT_ROOT"
	BUILD_FEATURES="backend-libvtermrs,backend-wezterm,backend-alacritty"
	if [ "${BACKEND:-}" = "ghostty" ]; then
		BUILD_FEATURES="${BUILD_FEATURES},backend-ghostty"
	fi
	cargo build --release --no-default-features --features "$BUILD_FEATURES"
	echo -e "${GREEN}Build complete${NC}"
	echo ""
fi

# Check for Rust module
echo "Checking for vtermrs module..."

MODULE_EXT=".so"
if [ "$(uname)" = "Darwin" ]; then
	MODULE_EXT=".dylib"
fi

# Look for module in various locations
MODULE_PATH=""
CANDIDATES=(
	"$PROJECT_ROOT/target/release/libemacs_vtermrs$MODULE_EXT"
	"$PROJECT_ROOT/target/debug/libemacs_vtermrs$MODULE_EXT"
	"$PROJECT_ROOT/vtermrs-module$MODULE_EXT"
)

for candidate in "${CANDIDATES[@]}"; do
	if [ -f "$candidate" ]; then
		MODULE_PATH="$candidate"
		break
	fi
done

if [ -n "$MODULE_PATH" ]; then
	echo -e "${GREEN}✓ Module found: $MODULE_PATH${NC}"
else
	echo -e "${YELLOW}⚠ Module not found. Build with: cargo build --release${NC}"
	echo -e "${YELLOW}  Or run with --build flag: ./scripts/run_vanilla.sh --build${NC}"
	echo ""
	echo "Attempting to build..."
	cd "$PROJECT_ROOT"
	AUTO_BUILD_FEATURES="backend-libvtermrs,backend-wezterm,backend-alacritty"
	if [ "${BACKEND:-}" = "ghostty" ]; then
		AUTO_BUILD_FEATURES="${AUTO_BUILD_FEATURES},backend-ghostty"
	fi
	cargo build --release --no-default-features --features "$AUTO_BUILD_FEATURES"
	MODULE_PATH="$PROJECT_ROOT/target/release/libemacs_vtermrs$MODULE_EXT"
	if [ -f "$MODULE_PATH" ]; then
		echo -e "${GREEN}✓ Build successful${NC}"
	else
		echo -e "${RED}Build failed${NC}"
		exit 1
	fi
fi

# Create symlink if needed
SYMLINK_PATH="$PROJECT_ROOT/vtermrs-module$MODULE_EXT"
if [ ! -e "$SYMLINK_PATH" ] && [ -f "$MODULE_PATH" ]; then
	echo "Creating symlink for module..."
	ln -sf "$MODULE_PATH" "$SYMLINK_PATH"
	echo -e "${GREEN}✓ Symlink created${NC}"
fi

echo ""
echo "Starting vtermrs..."
echo ""

# Create temporary init file
INIT_FILE=$(mktemp /tmp/vtermrs-init.XXXXXX.el)
trap "rm -f $INIT_FILE" EXIT

cat >"$INIT_FILE" <<'ELISP'
;;; vtermrs Vanilla Init -*- lexical-binding: t; -*-

(setq inhibit-startup-message t)
(setq inhibit-startup-echo-area-message t)
(setq initial-scratch-message nil)

(when (fboundp 'tool-bar-mode) (tool-bar-mode -1))
(when (fboundp 'scroll-bar-mode) (scroll-bar-mode -1))

(setq ring-bell-function 'ignore)
(setq visible-bell nil)

(add-to-list 'load-path "VTERMRS_PATH")

(require 'vtermrs)

VTERMRS_BACKEND_CONFIG

(global-set-key (kbd "C-c t") #'vtermrs)

(message "vtermrs loaded. Press C-c t to open a terminal, or M-x vtermrs")

(add-hook 'emacs-startup-hook
          (lambda ()
            (vtermrs)
            (message "vtermrs ready. Backend: %s" (or vtermrs-backend "auto"))))
ELISP

if [ "$(uname)" = "Darwin" ]; then
	sed -i '' "s|VTERMRS_PATH|$PROJECT_ROOT|g" "$INIT_FILE"
else
	sed -i "s|VTERMRS_PATH|$PROJECT_ROOT|g" "$INIT_FILE"
fi

BACKEND_CONFIG=""
if [ -n "$BACKEND" ]; then
	BACKEND_CONFIG="(setq vtermrs-backend '$BACKEND)"
fi

if [ "$(uname)" = "Darwin" ]; then
	sed -i '' "s|VTERMRS_BACKEND_CONFIG|$BACKEND_CONFIG|g" "$INIT_FILE"
else
	sed -i "s|VTERMRS_BACKEND_CONFIG|$BACKEND_CONFIG|g" "$INIT_FILE"
fi

# Debug mode
if [ -n "$DEBUG_MODE" ]; then
	echo "Debug mode enabled"
	echo "Init file contents:"
	echo "---"
	cat "$INIT_FILE"
	echo "---"
	echo ""
	export RUST_LOG=debug
fi

# Run Emacs
exec emacs -Q -l "$INIT_FILE" $EMACS_ARGS
