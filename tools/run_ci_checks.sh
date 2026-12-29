#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

ORIG_ARGS=("$@")

usage() {
  cat <<'EOF'
Usage: ./tools/run_ci_checks.sh [MODE...] [--base-ref <ref>]

Modes (default: --all):
  --all              Run --rust-quality, --test, and --guardrails
  --rust-quality     Run rustfmt, warning-free rustdoc, and Tier 1 & Tier 2 Clippy (full matrix)
  --cross-os-clippy  Run cross-OS Tier 1 & Tier 2 Clippy checks
  --test             Run workspace tests with --profile fast-test and -D warnings
  --guardrails       Run check_ci_guardrails.py self-test, static/PR-diff checks, and Rust CPD

Options:
  --base-ref <ref>   Optional git base ref (e.g. origin/main) for PR-diff guardrail checks
  -h, --help         Show this help message
EOF
}

RUN_ALL=0
RUN_RUST_QUALITY=0
RUN_CROSS_OS_CLIPPY=0
RUN_TEST=0
RUN_GUARDRAILS=0
MODE_SELECTED=0
BASE_REF=""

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
  -D clippy::todo -D clippy::unimplemented -D clippy::disallowed_methods
  -D warnings
)

run_rust_quality() {
  echo "==> Checking formatting (cargo fmt)"
  cargo fmt --all -- --check

  echo "==> Checking rustdoc without warnings"
  RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps

  echo "==> Running Clippy Tier 1 & Tier 2 (workspace & feature matrix)"
  cargo clippy --workspace --all-targets --profile fast-test -- "${TIER1_FLAGS[@]}"
  cargo clippy --workspace --lib --bins --profile fast-test -- "${TIER2_FLAGS[@]}"
  cargo clippy --workspace --all-features --all-targets --profile fast-test -- "${TIER1_FLAGS[@]}"
  cargo clippy --workspace --all-features --lib --bins --profile fast-test -- "${TIER2_FLAGS[@]}"
  cargo clippy --workspace --no-default-features --all-targets --profile fast-test -- "${TIER1_FLAGS[@]}"
  cargo clippy --workspace --no-default-features --lib --bins --profile fast-test -- "${TIER2_FLAGS[@]}"
}

run_cross_os_clippy() {
  echo "==> Running Cross-OS Clippy Tier 1 & Tier 2"
  cargo clippy --workspace --all-targets --profile fast-test -- "${TIER1_FLAGS[@]}"
  cargo clippy --workspace --lib --bins --profile fast-test -- "${TIER2_FLAGS[@]}"
  cargo clippy --workspace --all-features --lib --bins --profile fast-test -- "${TIER2_FLAGS[@]}"
  cargo clippy --workspace --no-default-features --lib --bins --profile fast-test -- "${TIER2_FLAGS[@]}"
}

run_tests() {
  echo "==> Running workspace tests (fast-test)"
  RUSTFLAGS="-D warnings" cargo test --profile fast-test --workspace
}

run_guardrails() {
  echo "==> Running CI guardrails self-test"
  python3 -B tools/check_ci_guardrails.py --self-test

  echo "==> Running privacy and architectural guardrails"
  if [[ -n "${BASE_REF}" ]]; then
    python3 -B tools/check_ci_guardrails.py --base-ref "${BASE_REF}"
  else
    python3 -B tools/check_ci_guardrails.py
  fi

  echo "==> Running Rust copy-paste duplication (CPD) guard"
  python3 -B tools/check_ci_guardrails.py --cpd --cpd-threshold 0.5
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
