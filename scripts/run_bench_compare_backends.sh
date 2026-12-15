#!/bin/bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

pushd "$PROJECT_ROOT" >/dev/null

case "$(uname -s)" in
	Darwin*) MODULE_FILE="libemacs_vtermrs.dylib" ;;
	MINGW*|MSYS*|CYGWIN*) MODULE_FILE="emacs_vtermrs.dll" ;;
	*) MODULE_FILE="libemacs_vtermrs.so" ;;
esac

if [ ! -f "$PROJECT_ROOT/target/release/$MODULE_FILE" ] && [ ! -f "$PROJECT_ROOT/target/debug/$MODULE_FILE" ]; then
	echo "[ERROR] Build artifacts ($MODULE_FILE) not found. Run cargo build --release first." >&2
	popd >/dev/null
	exit 1
fi

RUST_BENCH_OUT="$(mktemp)"
RAN_RUST_BENCH=0
trap 'rm -f "$RUST_BENCH_OUT"' EXIT

echo "=== Rust-Level Backend Benchmarks ==="
echo ""
if [ -f "$PROJECT_ROOT/target/release/backend_bench" ]; then
	"$PROJECT_ROOT/target/release/backend_bench" | tee "$RUST_BENCH_OUT"
	RAN_RUST_BENCH=1
else
	echo "[WARN] backend_bench not found. Skipping Rust benchmarks."
	echo "       Run: cargo build --release --bin backend_bench --features 'backend-libvterm,backend-wezterm,backend-ghostty'"
fi

echo ""
echo "=== Emacs-Level Backend Benchmarks ==="
echo ""

emacs -Q --batch \
	-L "$PROJECT_ROOT" \
	-L "$PROJECT_ROOT/test" \
	-l test/vterm-bench-compare.el

if [ "$RAN_RUST_BENCH" -eq 1 ] && [ -s "$RUST_BENCH_OUT" ]; then
	echo ""
	echo "# Rust-Level Backend Comparison"
	echo ""

	# Extract values using grep and sed (portable); match libvterm(C), libvtermrs(Rust), or libvterm
	lib_process=$(grep -E "libvterm(\(C\)|rs\(Rust\))?: process_input" "$RUST_BENCH_OUT" | head -n 1 | sed 's/.*(\([0-9.]*\) ops.*/\1/' || echo "0")
	gh_process=$(grep "ghostty: process_input" "$RUST_BENCH_OUT" | head -n 1 | sed 's/.*(\([0-9.]*\) ops.*/\1/' || echo "0")
	wez_process=$(grep "wezterm: process_input" "$RUST_BENCH_OUT" | head -n 1 | sed 's/.*(\([0-9.]*\) ops.*/\1/' || echo "0")

	lib_getcell=$(grep -E "libvterm(\(C\)|rs\(Rust\))?: get_cell" "$RUST_BENCH_OUT" | head -n 1 | sed 's/.*(\([0-9.]*\) cells.*/\1/' || echo "0")
	gh_getcell=$(grep "ghostty: get_cell" "$RUST_BENCH_OUT" | head -n 1 | sed 's/.*(\([0-9.]*\) cells.*/\1/' || echo "0")
	wez_getcell=$(grep "wezterm: get_cell" "$RUST_BENCH_OUT" | head -n 1 | sed 's/.*(\([0-9.]*\) cells.*/\1/' || echo "0")

	lib_large=$(grep -E "libvterm(\(C\)|rs\(Rust\))?: large_output" "$RUST_BENCH_OUT" | head -n 1 | sed 's/.*(\([0-9.]*\) MB.*/\1/' || echo "0")
	gh_large=$(grep "ghostty: large_output" "$RUST_BENCH_OUT" | head -n 1 | sed 's/.*(\([0-9.]*\) MB.*/\1/' || echo "0")
	wez_large=$(grep "wezterm: large_output" "$RUST_BENCH_OUT" | head -n 1 | sed 's/.*(\([0-9.]*\) MB.*/\1/' || echo "0")

	lib_resize=$(grep -E "libvterm(\(C\)|rs\(Rust\))?: resize" "$RUST_BENCH_OUT" | head -n 1 | sed 's/.*(\([0-9.]*\) ops.*/\1/' || echo "0")
	gh_resize=$(grep "ghostty: resize" "$RUST_BENCH_OUT" | head -n 1 | sed 's/.*(\([0-9.]*\) ops.*/\1/' || echo "0")
	wez_resize=$(grep "wezterm: resize" "$RUST_BENCH_OUT" | head -n 1 | sed 's/.*(\([0-9.]*\) ops.*/\1/' || echo "0")

	echo "| Metric | libvterm | ghostty | wezterm | Best |"
	echo "| :--- | ---: | ---: | ---: | :---: |"

	# Format numbers with commas using printf
	format_num() {
		printf "%'d" "${1%.*}" 2>/dev/null || printf "%d" "${1%.*}"
	}

	# process_input comparison
	best="libvterm"
	if (($(echo "$gh_process > $lib_process && $gh_process > $wez_process" | bc -l))); then
		best="**ghostty**"
	elif (($(echo "$wez_process > $lib_process && $wez_process > $gh_process" | bc -l))); then
		best="**wezterm**"
	elif (($(echo "$lib_process > $gh_process && $lib_process > $wez_process" | bc -l))); then
		best="**libvterm**"
	fi
	printf "| process_input (ops/sec) | %s | %s | %s | %s |\n" \
		"$(format_num "$lib_process")" "$(format_num "$gh_process")" "$(format_num "$wez_process")" "$best"

	# get_cell comparison
	best="libvterm"
	if (($(echo "$gh_getcell > $lib_getcell && $gh_getcell > $wez_getcell" | bc -l))); then
		best="**ghostty**"
	elif (($(echo "$wez_getcell > $lib_getcell && $wez_getcell > $gh_getcell" | bc -l))); then
		best="**wezterm**"
	elif (($(echo "$lib_getcell > $gh_getcell && $lib_getcell > $wez_getcell" | bc -l))); then
		best="**libvterm**"
	fi
	printf "| get_cell (M cells/sec) | %.0f | %.0f | %.0f | %s |\n" \
		"$(echo "$lib_getcell / 1000000" | bc -l)" "$(echo "$gh_getcell / 1000000" | bc -l)" "$(echo "$wez_getcell / 1000000" | bc -l)" "$best"

	# large_output comparison
	best="libvterm"
	if (($(echo "$gh_large > $lib_large && $gh_large > $wez_large" | bc -l))); then
		best="**ghostty**"
	elif (($(echo "$wez_large > $lib_large && $wez_large > $gh_large" | bc -l))); then
		best="**wezterm**"
	elif (($(echo "$lib_large > $gh_large && $lib_large > $wez_large" | bc -l))); then
		best="**libvterm**"
	fi
	printf "| large_output (MB/sec) | %.1f | %.1f | %.1f | %s |\n" "$lib_large" "$gh_large" "$wez_large" "$best"

	# resize comparison
	best="libvterm"
	if (($(echo "$gh_resize > $lib_resize && $gh_resize > $wez_resize" | bc -l))); then
		best="**ghostty**"
	elif (($(echo "$wez_resize > $lib_resize && $wez_resize > $gh_resize" | bc -l))); then
		best="**wezterm**"
	elif (($(echo "$lib_resize > $gh_resize && $lib_resize > $wez_resize" | bc -l))); then
		best="**libvterm**"
	fi
	printf "| resize (ops/sec) | %s | %s | %s | %s |\n" \
		"$(format_num "$lib_resize")" "$(format_num "$gh_resize")" "$(format_num "$wez_resize")" "$best"

	echo ""
	echo "## Analysis"
	echo ""
	echo "- **process_input**: VT parsing speed (higher = better)"
	echo "- **get_cell**: Cell access speed for rendering (higher = better)"
	echo "- **large_output**: Throughput for large data (higher = better)"
	echo "- **resize**: Terminal resize handling (higher = better)"
	echo ""
	echo "Note: Rust-level benchmarks measure raw backend performance without Emacs overhead."
	echo "Emacs-level benchmarks include rendering to Emacs buffer."
fi

popd >/dev/null
