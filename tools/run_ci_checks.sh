#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

ORIG_ARGS=("$@")

usage() {
  cat <<'EOF'
Usage: ./tools/run_ci_checks.sh [MODE...] [--base-ref <ref>] [--cpd-summary <path>] [--locked] [--offline] [--full-feature-matrix]

Modes (default: --all):
  --all                  Run --rust-quality, --test, and --guardrails
  --rust-quality         Run rustfmt, warning-free rustdoc, and tier-grouped Tier 1 & Tier 2 Clippy
  --cross-os-clippy      Run cross-OS tier-grouped Tier 1 & Tier 2 Clippy checks
  --test                 Run workspace tests with --profile fast-test and -D warnings
  --guardrails           Run JS/shell/Python syntax, manifest/asset/SVG checks, guardrails self-test, static/PR-diff checks, and Rust CPD

Options:
  --base-ref <ref>       Optional git base ref (e.g. origin/main) for PR-diff guardrail checks
  --cpd-summary <path>   Optional Markdown summary output file for Rust CPD (defaults to GITHUB_STEP_SUMMARY if set)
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
CPD_SUMMARY=""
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
    --cpd-summary)
      if [[ $# -lt 2 || -z "$2" ]]; then
        echo "Error: --cpd-summary requires a non-empty file path argument." >&2
        exit 1
      fi
      CPD_SUMMARY="$2"
      shift 2
      ;;
    --cpd-summary=*)
      CPD_SUMMARY="${1#--cpd-summary=}"
      if [[ -z "${CPD_SUMMARY}" ]]; then
        echo "Error: --cpd-summary requires a non-empty file path argument." >&2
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
  -D clippy::chunks_exact_to_as_chunks -D clippy::manual_is_multiple_of
  -D clippy::manual_div_ceil -D clippy::manual_clamp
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
    echo "Error: Python 3 interpreter not found on PATH (tried 'python3', 'py -3', 'python'). Install Python 3 or add it to PATH." >&2
    exit 1
  fi
}

resolve_node() {
  if command -v node >/dev/null 2>&1; then
    HAS_NODE=1
  elif [[ -n "${CI:-}" ]]; then
    echo "Error: Node.js ('node') not found on PATH (required for JavaScript syntax checks in CI). Install Node.js or add 'node' to PATH." >&2
    exit 1
  else
    HAS_NODE=0
    echo "Warning: Node.js ('node') not found on PATH; skipping JavaScript syntax checks locally (enforced in CI)." >&2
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
  HAS_NODE=0
  resolve_node
  resolve_python

  if [[ "${HAS_NODE}" -eq 1 ]]; then
    echo "==> Checking JavaScript syntax"
    node --check docs/app.js
    node --check npm/wordx/bin/wordx.js
    node --check npm/wordx/test/wordx.test.js

    echo "==> Running npm launcher unit tests"
    node --test npm/wordx/test/wordx.test.js
  fi

  echo "==> Checking Git hook and repository shell script permissions and syntax"
  test -x .githooks/pre-commit
  sh -n .githooks/pre-commit
  test -x tools/run_ci_checks.sh
  bash -n tools/run_ci_checks.sh
  test -x tools/with_ramdisk.sh
  bash -n tools/with_ramdisk.sh

  echo "==> Compile-checking Python release and guardrail scripts"
  (
    pycache_dir="$(mktemp -d "${TMPDIR:-/tmp}/wordx-pycache.XXXXXX")"
    trap 'rm -rf "${pycache_dir}"' EXIT
    PYTHONPYCACHEPREFIX="${pycache_dir}" "${PYTHON_CMD[@]}" -B -m py_compile \
      tools/release/stage_npm.py \
      tools/release/render_formula.py \
      tools/check_ci_guardrails.py \
      tools/check_doc_cli_sync.py
  )

  echo "==> Validating Cargo version, npm manifest structure, and docs assets"
  "${PYTHON_CMD[@]}" -B - <<'PY'
import json
import pathlib
import tomllib

cargo = tomllib.loads(pathlib.Path("Cargo.toml").read_text(encoding="utf-8"))
ver = cargo["workspace"]["package"]["version"]
assert ver, "Cargo.toml workspace version must be non-empty"

npm_meta = json.loads(pathlib.Path("npm/wordx/package.json").read_text(encoding="utf-8"))
assert npm_meta["bin"]["wordx"] == "bin/wordx.js", npm_meta
assert npm_meta["repository"]["url"] == "git+https://github.com/QianyeSu/WordX.git", npm_meta
expected_platforms = {
    "wordx-darwin-arm64",
    "wordx-darwin-x64",
    "wordx-linux-x64",
    "wordx-linux-arm64",
    "wordx-win32-x64",
}
assert set(npm_meta.get("optionalDependencies", {}).keys()) == expected_platforms, npm_meta

assert pathlib.Path(".readthedocs.yaml").is_file(), "missing .readthedocs.yaml"
assert pathlib.Path("docs/index.html").is_file(), "missing docs/index.html"
assert pathlib.Path("docs/assets/wordx-promo.mp4").is_file(), "missing docs/assets/wordx-promo.mp4"
print(f"RELEASE_MANIFEST_OK cargo_version={ver}")
PY

  echo "==> Validating SVG XML well-formedness"
  "${PYTHON_CMD[@]}" -B - <<'PY'
import pathlib
import xml.etree.ElementTree as ET

svgs = sorted(pathlib.Path("docs/assets").glob("*.svg"))
assert svgs, "no SVGs found in docs/assets"
for svg in svgs:
    ET.parse(svg)
print(f"SVG_XML_OK count={len(svgs)}")
PY

  echo "==> Running CI guardrails self-test"
  "${PYTHON_CMD[@]}" -B tools/check_ci_guardrails.py --self-test

  echo "==> Running privacy and architectural guardrails"
  if [[ -n "${BASE_REF}" ]]; then
    "${PYTHON_CMD[@]}" -B tools/check_ci_guardrails.py --base-ref "${BASE_REF}"
  else
    "${PYTHON_CMD[@]}" -B tools/check_ci_guardrails.py
  fi

  echo "==> Running Rust copy-paste duplication (CPD) guard"
  local effective_cpd_summary="${CPD_SUMMARY:-${GITHUB_STEP_SUMMARY:-}}"
  local cpd_args=(--cpd --cpd-threshold 0.5)
  if [[ -n "${effective_cpd_summary}" ]]; then
    cpd_args+=(--cpd-summary "${effective_cpd_summary}")
  fi
  "${PYTHON_CMD[@]}" -B tools/check_ci_guardrails.py "${cpd_args[@]}"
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
