#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$PROJECT_ROOT"

TARGETS=(
    "x86_64-unknown-linux-musl"
    "aarch64-unknown-linux-musl"
    "x86_64-apple-darwin"
    "aarch64-apple-darwin"
    "x86_64-pc-windows-gnu"
    "x86_64-pc-windows-msvc"
    "aarch64-pc-windows-msvc"
)

# Default features for Unix (no ghostty to avoid Zig dependency)
FEATURES_UNIX="backend-libvtermrs,backend-wezterm,backend-alacritty"
# Windows-only features (pure Rust backends only)
FEATURES_WINDOWS="backend-wezterm,backend-alacritty"
# To include ghostty on Unix: --features "backend-libvtermrs,backend-wezterm,backend-ghostty"
# Requires: ZIG=/path/to/zig environment variable

# Default to Unix features (will be overridden per-target unless --features is passed)
FEATURES="$FEATURES_UNIX"
CUSTOM_FEATURES=0

usage() {
    cat <<EOF
Usage: $0 [OPTIONS]

Cross-compile emacs-vtermrs for multiple platforms.

OPTIONS:
    -t, --target TARGET     Build for specific target (default: all)
    -f, --features FEATURES Cargo features (default: $FEATURES)
    -r, --release           Build in release mode (default)
    -d, --debug             Build in debug mode
    -h, --help              Show this help message

TARGETS:
    ${TARGETS[@]}

EXAMPLES:
    $0                                                    # Build all targets in release mode
    $0 --target x86_64-unknown-linux-musl                # Build specific target
    $0 --debug                                            # Build all targets in debug mode
    $0 --features backend-libvtermrs,backend-ghostty     # Build with ghostty backend (requires Zig)

NOTES:
    - ghostty backend requires Zig 0.15.2: ZIG=/path/to/zig $0 --features "backend-libvtermrs,backend-wezterm,backend-ghostty"
    - Windows ARM (aarch64-pc-windows-msvc) requires Windows 11 ARM64 host or cargo-xwin

EOF
}

BUILD_MODE="release"
SELECTED_TARGETS=("${TARGETS[@]}")

while [[ $# -gt 0 ]]; do
    case $1 in
        -t|--target)
            SELECTED_TARGETS=("$2")
            shift 2
            ;;
        -f|--features)
            FEATURES="$2"
            CUSTOM_FEATURES=1
            shift 2
            ;;
        -r|--release)
            BUILD_MODE="release"
            shift
            ;;
        -d|--debug)
            BUILD_MODE="debug"
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $1"
            usage
            exit 1
            ;;
    esac
done

install_rust_target() {
    local target=$1
    echo "==> Installing Rust target: $target"
    rustup target add "$target" || true
}

install_cross_tools() {
    local target=$1
    
    case "$target" in
        aarch64-*-linux-musl)
            if ! command -v aarch64-linux-musl-gcc &> /dev/null; then
                echo "==> WARNING: aarch64-linux-musl-gcc not found for $target"
                if [[ "$OSTYPE" == "darwin"* ]] && command -v brew &> /dev/null; then
                    brew install filosottile/musl-cross/musl-cross
                fi
            fi
            ;;
        *-linux-musl)
            if ! command -v musl-gcc &> /dev/null; then
                echo "==> Installing musl cross-compilation tools"
                if [[ "$OSTYPE" == "linux-gnu"* ]]; then
                    if command -v apt-get &> /dev/null; then
                        sudo apt-get update
                        sudo apt-get install -y musl-tools musl-dev
                    elif command -v dnf &> /dev/null; then
                        sudo dnf install -y musl-gcc musl-libc-static
                    fi
                elif [[ "$OSTYPE" == "darwin"* ]]; then
                    if command -v brew &> /dev/null; then
                        brew install filosottile/musl-cross/musl-cross
                    fi
                fi
            fi
            ;;
        aarch64-*-linux-*)
            if ! command -v aarch64-linux-gnu-gcc &> /dev/null; then
                echo "==> Installing aarch64 cross-compilation tools"
                if [[ "$OSTYPE" == "linux-gnu"* ]]; then
                    if command -v apt-get &> /dev/null; then
                        sudo apt-get update
                        sudo apt-get install -y gcc-aarch64-linux-gnu
                    fi
                fi
            fi
            ;;
        *-pc-windows-gnu)
            if ! command -v x86_64-w64-mingw32-gcc &> /dev/null; then
                echo "==> Installing MinGW-w64 cross-compilation tools"
                if [[ "$OSTYPE" == "linux-gnu"* ]]; then
                    if command -v apt-get &> /dev/null; then
                        sudo apt-get update
                        sudo apt-get install -y mingw-w64
                    elif command -v dnf &> /dev/null; then
                        sudo dnf install -y mingw64-gcc mingw64-gcc-c++
                    fi
                elif [[ "$OSTYPE" == "darwin"* ]]; then
                    if command -v brew &> /dev/null; then
                        brew install mingw-w64
                    fi
                fi
            fi
            ;;
        *-pc-windows-msvc)
            echo "==> Windows MSVC target requires Windows host or cross/xwin setup"
            echo "    Attempting build with cargo-xwin if available..."
            if ! command -v cargo-xwin &> /dev/null; then
                echo "    cargo-xwin not found. Install with: cargo install cargo-xwin"
                echo "    Skipping MSVC build."
                return 1
            fi
            ;;
    esac
}

build_target() {
    local target=$1
    local mode=$2
    
    local target_features="$FEATURES"
    if [[ "$CUSTOM_FEATURES" -eq 0 ]] && [[ "$target" == *"-windows-"* ]]; then
        target_features="$FEATURES_WINDOWS"
    fi
    
    echo ""
    echo "=========================================="
    echo "Building for: $target ($mode)"
    echo "Features: $target_features"
    echo "=========================================="
    
    install_rust_target "$target"
    if ! install_cross_tools "$target"; then
        echo "WARNING: Cross-compilation prerequisites unavailable for $target; skipping."
        return 0
    fi
    
    local cargo_args=(
        "build"
        "--target" "$target"
        "--no-default-features"
        "--features" "$target_features"
    )
    
    if [[ "$mode" == "release" ]]; then
        cargo_args+=("--release")
    fi
    
    if [[ "$target" == *"-apple-darwin" ]] && [[ "$OSTYPE" != "darwin"* ]]; then
        echo "WARNING: Cannot cross-compile to macOS from non-macOS host"
        echo "Skipping $target"
        return 0
    fi
    
    if [[ "$target" == *"-pc-windows-msvc" ]]; then
        if command -v cargo-xwin &> /dev/null; then
            echo "==> Building with cargo-xwin for MSVC target"
            cargo xwin "${cargo_args[@]}"
        else
            echo "WARNING: cargo-xwin not available, skipping MSVC build"
            return 0
        fi
    else
        cargo "${cargo_args[@]}"
    fi
    
    local binary_dir="target/$target/$mode"
    local output_dir="dist/$target"
    mkdir -p "$output_dir"
    
    local copied=0
    if [[ -f "$binary_dir/libemacs_vtermrs.so" ]]; then
        cp "$binary_dir/libemacs_vtermrs.so" "$output_dir/"
        echo "==> Copied: $output_dir/libemacs_vtermrs.so"
        copied=$((copied + 1))
    fi
    
    if [[ -f "$binary_dir/libemacs_vtermrs.dylib" ]]; then
        cp "$binary_dir/libemacs_vtermrs.dylib" "$output_dir/"
        echo "==> Copied: $output_dir/libemacs_vtermrs.dylib"
        copied=$((copied + 1))
    fi
    
    if [[ -f "$binary_dir/emacs_vtermrs.dll" ]]; then
        cp "$binary_dir/emacs_vtermrs.dll" "$output_dir/"
        echo "==> Copied: $output_dir/emacs_vtermrs.dll"
        copied=$((copied + 1))
    fi
    
    if [[ -f "$binary_dir/vtermrs" ]]; then
        cp "$binary_dir/vtermrs" "$output_dir/"
        echo "==> Copied: $output_dir/vtermrs"
        copied=$((copied + 1))
    fi

    if [[ -f "$binary_dir/vtermrs.exe" ]]; then
        cp "$binary_dir/vtermrs.exe" "$output_dir/"
        echo "==> Copied: $output_dir/vtermrs.exe"
        copied=$((copied + 1))
    fi

    if [[ "$copied" -eq 0 ]]; then
        echo "ERROR: No build artifacts found in $binary_dir for $target" >&2
        return 1
    fi
    
    echo "==> Build complete: $target ($copied artifact(s))"
}

main() {
    echo "Cross-compilation build script for emacs-vtermrs"
    echo "Project root: $PROJECT_ROOT"
    echo "Build mode: $BUILD_MODE"
    echo "Targets: ${SELECTED_TARGETS[*]}"
    echo ""
    
    for target in "${SELECTED_TARGETS[@]}"; do
        build_target "$target" "$BUILD_MODE"
    done
    
    echo ""
    echo "=========================================="
    echo "All builds complete!"
    echo "=========================================="
    echo ""
    echo "Artifacts:"
    ls -lh dist/*/
}

main
