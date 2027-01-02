#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

ORIG_ARGS=("$@")

usage() {
  cat <<'EOF'
Usage: ./tools/run_ci_checks.sh [MODE...] [--base-ref <ref>] [--locked] [--offline] [--full-feature-matrix]

Modes (default: --all):
  --all                  Run --rust-quality, --test, and --guardrails
  --rust-quality         Run rustfmt, warning-free rustdoc, and tier-grouped Tier 1 & Tier 2 Clippy
  --cross-os-clippy      Run cross-OS tier-grouped Tier 1 & Tier 2 Clippy checks
  --test                 Run workspace tests with --profile fast-test and -D warnings
  --guardrails           Run check_ci_guardrails.py self-test, static/PR-diff checks, and Rust CPD

Options:
  --base-ref <ref>       Optional git base ref (e.g. origin/main) for PR-diff guardrail checks
  --locked               Pass --locked to Cargo metadata, doc, clippy, and test commands
  --offline              Pass --offline to Cargo metadata, doc, clippy, and test commands
  --full-feature-matrix  Force --all-features and --no-default-features Clippy passes even when zero workspace features exist
  -h, --help             Show this help message
EOF
}

RUN_ALL=0
RUN_RUST_QUALITY=0
RUN_CROSS_OS_CLIPPY=0
RUN_TEST=0
RUN_GUARDRAILS=0
MODE_SELECTED=0
BASE_REF=""
CARGO_LOCKED=0
CARGO_OFFLINE=0
FULL_FEATURE_MATRIX=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --all)
      RUN_ALL=1
      MODE_SELECTED=1
      shift
      ;;
    --rust-quality)
      RUN_RUST_QUALITY=1
      MODE_SELECTED=1
      shift
      ;;
    --cross-os-clippy)
      RUN_CROSS_OS_CLIPPY=1
      MODE_SELECTED=1
      shift
      ;;
    --test)
      RUN_TEST=1
      MODE_SELECTED=1
      shift
      ;;
    --guardrails)
      RUN_GUARDRAILS=1
      MODE_SELECTED=1
      shift
      ;;
    --base-ref)
      if [[ $# -lt 2 || -z "$2" ]]; then
        echo "Error: --base-ref requires a non-empty git ref argument." >&2
        exit 1
      fi
      BASE_REF="$2"
      shift 2
      ;;
    --base-ref=*)
      BASE_REF="${1#--base-ref=}"
      if [[ -z "${BASE_REF}" ]]; then
        echo "Error: --base-ref requires a non-empty git ref argument." >&2
        exit 1
      fi
      shift
      ;;
    --locked)
      CARGO_LOCKED=1
      shift
      ;;
    --offline)
      CARGO_OFFLINE=1
      shift
      ;;
    --full-feature-matrix)
      FULL_FEATURE_MATRIX=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Error: unknown argument: $1" >&2
      usage >&2
      exit 1
      ;;
  esac
done

if [[ "${MODE_SELECTED}" -eq 0 || "${RUN_ALL}" -eq 1 ]]; then
  RUN_RUST_QUALITY=1
  RUN_TEST=1
  RUN_GUARDRAILS=1
fi

CARGO_FLAGS=()
if [[ "${CARGO_LOCKED}" -eq 1 ]]; then
  CARGO_FLAGS+=(--locked)
fi
if [[ "${CARGO_OFFLINE}" -eq 1 ]]; then
  CARGO_FLAGS+=(--offline)
fi

NEEDS_CARGO=0
if [[ "${RUN_RUST_QUALITY}" -eq 1 || "${RUN_CROSS_OS_CLIPPY}" -eq 1 || "${RUN_TEST}" -eq 1 ]]; then
  NEEDS_CARGO=1
fi

# On macOS local runs without CI or CARGO_TARGET_DIR, delegate to the RAM disk wrapper.
if [[ "${NEEDS_CARGO}" -eq 1 && "$(uname -s)" == "Darwin" && -z "${CI:-}" && -z "${CARGO_TARGET_DIR:-}" ]]; then
  if [[ ${#ORIG_ARGS[@]} -gt 0 ]]; then
    exec ./tools/with_ramdisk.sh ./tools/run_ci_checks.sh "${ORIG_ARGS[@]}"
  else
    exec ./tools/with_ramdisk.sh ./tools/run_ci_checks.sh
  fi
fi

TIER1_FLAGS=(
  -A clippy::all -D clippy::correctness -D clippy::suspicious
  -D clippy::todo -D clippy::unimplemented -D clippy::disallowed_methods
  -D clippy::undocumented_unsafe_blocks -D warnings
)

TIER2_FLAGS=(
  -A clippy::all -D clippy::correctness -D clippy::suspicious
  -D clippy::perf -D clippy::panic -D clippy::panic_in_result_fn
  -D clippy::unwrap_used -D clippy::expect_used
  -D clippy::checked_conversions -D clippy::undocumented_unsafe_blocks
  -D clippy::collapsible_if -D clippy::collapsible_match
  -D clippy::todo -D clippy::unimplemented -D clippy::disallowed_methods
  -D warnings
)

resolve_python() {
  if command -v python3 >/dev/null 2>&1 && python3 -B -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 0) else 1)' >/dev/null 2>&1; then
    PYTHON_CMD=(python3)
  elif command -v py >/dev/null 2>&1 && py -3 -B -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 0) else 1)' >/dev/null 2>&1; then
    PYTHON_CMD=(py -3)
  elif command -v python >/dev/null 2>&1 && python -B -c 'import sys; raise SystemExit(0 if sys.version_info >= (3, 0) else 1)' >/dev/null 2>&1; then
    PYTHON_CMD=(python)
  else
    echo "Error: Python 3 interpreter not found (tried 'python3', 'py -3', 'python')." >&2
    exit 1
  fi
}

count_workspace_features() {
  cargo metadata ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --no-deps --format-version 1 \
    | "${PYTHON_CMD[@]}" -B -c '
import json
import sys

metadata = json.loads(sys.stdin.buffer.read().decode("utf-8"))
member_ids = set(metadata.get("workspace_members", []))
feature_count = sum(
    len(pkg.get("features") or {})
    for pkg in metadata.get("packages", [])
    if pkg.get("id") in member_ids
)
print(feature_count)
'
}

resolve_feature_matrix_mode() {
  if [[ "${FULL_FEATURE_MATRIX}" -eq 1 ]]; then
    RUN_FEATURE_MATRIX=1
    echo "==> Feature-matrix Clippy passes enabled (--full-feature-matrix); running tier-grouped feature matrix"
    return
  fi

  export PYTHONDONTWRITEBYTECODE=1
  resolve_python

  local feature_count
  feature_count="$(count_workspace_features)"
  if [[ "${feature_count}" -gt 0 ]]; then
    RUN_FEATURE_MATRIX=1
    echo "==> Detected ${feature_count} workspace Cargo feature(s); running tier-grouped feature-matrix Clippy passes"
  else
    RUN_FEATURE_MATRIX=0
    echo "==> Zero workspace Cargo features detected; skipping redundant --all-features and --no-default-features Clippy passes"
  fi
}

run_rust_quality() {
  echo "==> Checking formatting (cargo fmt)"
  cargo fmt --all -- --check

  echo "==> Checking rustdoc without warnings"
  RUSTDOCFLAGS="-D warnings" cargo doc ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --workspace --no-deps

  resolve_feature_matrix_mode

  echo "==> Running Clippy Tier 1 (--workspace --all-targets)"
  cargo clippy ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --workspace --all-targets --profile fast-test -- "${TIER1_FLAGS[@]}"
  if [[ "${RUN_FEATURE_MATRIX}" -eq 1 ]]; then
    cargo clippy ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --workspace --all-features --all-targets --profile fast-test -- "${TIER1_FLAGS[@]}"
    cargo clippy ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --workspace --no-default-features --all-targets --profile fast-test -- "${TIER1_FLAGS[@]}"
  fi

  echo "==> Running Clippy Tier 2 (--workspace --lib --bins)"
  cargo clippy ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --workspace --lib --bins --profile fast-test -- "${TIER2_FLAGS[@]}"
  if [[ "${RUN_FEATURE_MATRIX}" -eq 1 ]]; then
    cargo clippy ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --workspace --all-features --lib --bins --profile fast-test -- "${TIER2_FLAGS[@]}"
    cargo clippy ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --workspace --no-default-features --lib --bins --profile fast-test -- "${TIER2_FLAGS[@]}"
  fi
}

run_cross_os_clippy() {
  resolve_feature_matrix_mode

  echo "==> Running Cross-OS Clippy Tier 1 (--workspace --all-targets)"
  cargo clippy ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --workspace --all-targets --profile fast-test -- "${TIER1_FLAGS[@]}"

  echo "==> Running Cross-OS Clippy Tier 2 (--workspace --lib --bins)"
  cargo clippy ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --workspace --lib --bins --profile fast-test -- "${TIER2_FLAGS[@]}"
  if [[ "${RUN_FEATURE_MATRIX}" -eq 1 ]]; then
    cargo clippy ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --workspace --all-features --lib --bins --profile fast-test -- "${TIER2_FLAGS[@]}"
    cargo clippy ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --workspace --no-default-features --lib --bins --profile fast-test -- "${TIER2_FLAGS[@]}"
  fi
}

run_tests() {
  echo "==> Running workspace tests (fast-test)"
  RUSTFLAGS="-D warnings" cargo test ${CARGO_FLAGS[@]+"${CARGO_FLAGS[@]}"} --profile fast-test --workspace
}

run_guardrails() {
  export PYTHONDONTWRITEBYTECODE=1
  resolve_python

  echo "==> Running CI guardrails self-test"
  "${PYTHON_CMD[@]}" -B tools/check_ci_guardrails.py --self-test

  echo "==> Running privacy and architectural guardrails"
  if [[ -n "${BASE_REF}" ]]; then
    "${PYTHON_CMD[@]}" -B tools/check_ci_guardrails.py --base-ref "${BASE_REF}"
  else
    "${PYTHON_CMD[@]}" -B tools/check_ci_guardrails.py
  fi

  echo "==> Running Rust copy-paste duplication (CPD) guard"
  "${PYTHON_CMD[@]}" -B tools/check_ci_guardrails.py --cpd --cpd-threshold 0.5
}

if [[ "${RUN_RUST_QUALITY}" -eq 1 ]]; then
  run_rust_quality
fi

if [[ "${RUN_CROSS_OS_CLIPPY}" -eq 1 ]]; then
  run_cross_os_clippy
fi

if [[ "${RUN_TEST}" -eq 1 ]]; then
  run_tests
fi

if [[ "${RUN_GUARDRAILS}" -eq 1 ]]; then
  run_guardrails
fi
