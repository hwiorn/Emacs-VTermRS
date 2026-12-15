#!/usr/bin/env bash
# Local CI verification script for emacs-vtermrs
# Mirrors GitHub Actions CI checks locally to avoid cloud runner costs.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

QUICK=0
RUST_ONLY=0
ELISP_ONLY=0
RUN_CLIPPY=0
USE_LOCAL_PATCH=1
CUSTOM_FEATURES=""

usage() {
  cat <<'EOF'
Usage: ./scripts/ci-local.sh [OPTIONS]

Run full local CI checks (Rust release build, Rust tests, pure-Rust feature
matrix check, Emacs ERT + byte-compile audit, and workflow YAML lint).

Options:
  --quick            Skip feature-matrix check (build + Rust tests + ERT only)
  --rust-only        Run only Rust build, tests, and feature-matrix check
  --elisp-only       Run only Emacs ERT + byte-compile audit (./run_test.sh)
  --clippy           Also run cargo clippy --lib --bin vtermrs
  --no-local-patch   Do not auto-patch sibling ../libvterm-rs crate
  --features LIST    Override Cargo features for build & test
  -h, --help         Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --quick)
      QUICK=1
      shift
      ;;
    --rust-only)
      RUST_ONLY=1
      shift
      ;;
    --elisp-only)
      ELISP_ONLY=1
      shift
      ;;
    --clippy)
      RUN_CLIPPY=1
      shift
      ;;
    --no-local-patch)
      USE_LOCAL_PATCH=0
      shift
      ;;
    --features)
      if [[ $# -lt 2 ]]; then
        echo "Error: --features requires an argument" >&2
        exit 2
      fi
      CUSTOM_FEATURES="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

CARGO_PATCH_ARGS=()
if [[ "${USE_LOCAL_PATCH}" -eq 1 && -f "${REPO_ROOT}/../libvterm-rs/Cargo.toml" ]]; then
  CARGO_PATCH_ARGS=(--config 'patch."https://github.com/hwiorn/libvterm-rs.git".libvterm-rs.path="../libvterm-rs"')
fi

CARGO_FEATURE_ARGS=()
if [[ -n "${CUSTOM_FEATURES}" ]]; then
  CARGO_FEATURE_ARGS=(--no-default-features --features "${CUSTOM_FEATURES}")
fi

TOTAL_START="$(date +%s)"
STEP_NUM=0

run_step() {
  local title="$1"
  shift
  STEP_NUM=$((STEP_NUM + 1))
  local start_ts
  start_ts="$(date +%s)"
  echo ""
  echo "============================================================"
  echo "[CI Step ${STEP_NUM}] ${title}"
  echo "============================================================"
  "$@"
  local end_ts
  end_ts="$(date +%s)"
  echo "[OK] ${title} ($((end_ts - start_ts))s)"
}

echo "=== emacs-vtermrs Local CI ==="
echo "Repo: ${REPO_ROOT}"
if [[ "${#CARGO_PATCH_ARGS[@]}" -gt 0 ]]; then
  echo "Sibling patch: ../libvterm-rs (auto-detected)"
fi

if [[ "${RUST_ONLY}" -eq 1 && "${ELISP_ONLY}" -eq 1 ]]; then
  echo "[ERROR] --rust-only and --elisp-only cannot be used together." >&2
  exit 1
fi

if [[ "${ELISP_ONLY}" -eq 0 ]]; then
  run_step "Rust release build (--lib --bin vtermrs)" \
    cargo build --release --lib --bin vtermrs "${CARGO_FEATURE_ARGS[@]}" "${CARGO_PATCH_ARGS[@]}"

  run_step "Rust release tests (--lib --bin vtermrs)" \
    cargo test --release --lib --bin vtermrs "${CARGO_FEATURE_ARGS[@]}" "${CARGO_PATCH_ARGS[@]}"

  if [[ "${QUICK}" -eq 0 && -z "${CUSTOM_FEATURES}" ]]; then
    run_step "Pure-Rust feature-matrix check (wezterm + alacritty)" \
      cargo check --lib --no-default-features --features "backend-wezterm,backend-alacritty" "${CARGO_PATCH_ARGS[@]}"
  fi

  if [[ "${RUN_CLIPPY}" -eq 1 ]]; then
    run_step "Rust clippy lint (--lib --bin vtermrs)" \
      cargo clippy --lib --bin vtermrs "${CARGO_FEATURE_ARGS[@]}" "${CARGO_PATCH_ARGS[@]}"
  fi
fi

if [[ "${RUST_ONLY}" -eq 0 ]]; then
  run_step "Emacs ERT & byte-compile audit (./run_test.sh)" \
    bash "${REPO_ROOT}/run_test.sh"
fi

if command -v ruby >/dev/null 2>&1 && [[ -f "${REPO_ROOT}/.github/workflows/build.yml" ]]; then
  run_step "GitHub Actions workflow YAML syntax check" \
    ruby -ryaml -e 'YAML.load_file(".github/workflows/build.yml"); puts "YAML OK"'
fi

TOTAL_END="$(date +%s)"
echo ""
echo "============================================================"
echo "[PASS] Local CI completed successfully in $((TOTAL_END - TOTAL_START))s"
echo "============================================================"
