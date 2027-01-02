# Contributing to WordX

Thank you for contributing to **WordX** — a pure-Rust, zero-dependency, surgical OOXML (`.docx`) engine.

## Philosophy & Scope

WordX is built around byte-span XML surgery, low write amplification, and strict OOXML fidelity for real-world academic and technical documents. Good contributions solve a concrete, reproducible problem without breaking untouched document parts, `mc:Ignorable` namespaces, citations, math equations, or cross-platform atomic file safety.

## AI & Coding Agent Policy

We take a pragmatic, human-accountable approach to AI-assisted development (aligned with modern open-source standards such as Matplotlib's AI policy):

1. **Supportive Tool, Not Autonomous Autopilot**: Generative AI tools and coding agents (Claude Code, Antigravity, Cursor, Codex, etc.) are welcome to assist you with research, drafting code, writing regression tests, or improving documentation under active human direction.
2. **No Unreviewed or Autonomous Drive-By PRs / Issues**: Fully autonomous, unreviewed pull requests ("AI slop"), speculative large-scale refactors without prior discussion, bulk automated issue filings, or generic "good first issue" agent sweeps are **not accepted** and may be closed immediately to protect maintainer review bandwidth.
3. **Human Accountability**: You are personally responsible for every line of code, documentation, or test in your pull request. Before opening a PR, read the entire diff, understand why each change is needed, verify it locally, and be ready to answer technical review questions in your own words.
4. **Transparent Disclosure**: If AI or an agent meaningfully assisted your PR, briefly note the scope and how you manually verified the behavior in the PR description.

## Non-Negotiable Engineering Invariants

Any code or skill contribution must respect WordX's core architectural invariants (see also [`AGENTS.md`](AGENTS.md) and [`ARCHITECTURE.md`](ARCHITECTURE.md)):

- **Surgical Byte-Span Mutations**: Never full-DOM re-serialize `word/document.xml` through a generic DOM parser that strips or reorders namespace declarations referenced by `mc:Ignorable`. Route mutations through `wordx_span::PatchSet` and ensure modified parts pass:
  1. XML well-formedness (`quick-xml`)
  2. Byte-for-byte `<w:document ...>` root opening-tag preservation
  3. Citation integrity validation (`wordx_cite::validate_citations`)
- **Zero-Recompression Media & Atomic Saves**: Leave unmodified ZIP entries and media untouched via raw-copy passthrough (`raw_copy_file`), and perform atomic same-filesystem writes without leaving temporary backup clutter.
- **CLI & MCP Contract Parity**: WordX exposes an exact surface of **50 MCP tools** and structured `--json` CLI subcommands. Any change to flags, schemas, or tool behavior must update unit tests and documentation (`README.md`, [`skills/wordx/SKILL.md`](skills/wordx/SKILL.md), and [`docs/index.html`](docs/index.html)) in the same PR.
- **Privacy & Repository Hygiene**: Never commit confidential or real `.docx` manuscripts, local filesystem paths (such as user home-directory paths or local mount paths, aside from synthetic mock paths already scoped in unit tests), personal email addresses, or Rust `target/` artifacts.

## Workflow & Local Verification Checklist

1. **Discuss large changes first**: Open a focused issue before starting architectural rewrites or adding external crate dependencies (remember our MSRV in `Cargo.toml` and dependency policies in `deny.toml`).
2. **Keep PRs focused**: Target one bug fix or cohesive feature per PR with minimal synthetic regression tests covering edge cases.
3. **Enable the tracked pre-commit hook (recommended, zero extra dependencies)**:
   ```bash
   git config core.hooksPath .githooks
   ```
   The hook inspects staged files and runs only matching fast checks (`cargo fmt --all -- --check`, `node --check`, zero-disk-write `python3 -B` AST syntax check, executable and shell syntax checks for `.githooks/pre-commit` and `tools/*.sh` plus `shellcheck` when available, `npm/wordx/package.json` manifest structure validation, `docs/assets/*.svg` XML well-formedness, `tools/check_ci_guardrails.py --self-test` when `tools/check_ci_guardrails.py` is staged, and `PYTHONDONTWRITEBYTECODE=1 python3 -B tools/check_ci_guardrails.py --staged`) without triggering heavy Cargo builds. You can also run it manually on staged changes via `./.githooks/pre-commit` (or `WORDX_PRECOMMIT_CPD=1 ./.githooks/pre-commit` to include local Rust copy-paste duplication checks).
4. **Run the full check suite locally before opening a PR**:
   - macOS (runs Cargo builds in RAM to avoid SSD write amplification):
     ```bash
     ./tools/with_ramdisk.sh ./tools/run_ci_checks.sh --locked
     ```
   - Linux:
     ```bash
     ./tools/run_ci_checks.sh --locked
     ```
   - Pass `--base-ref origin/main` (e.g. `./tools/run_ci_checks.sh --locked --base-ref origin/main`) to also run PR-diff hygiene checks against `origin/main`, or run `./tools/run_ci_checks.sh --guardrails --base-ref origin/main` to run only the static `docs-check` and guardrail checks.
   - The script mirrors CI by running formatting (`cargo fmt --all -- --check`), warning-free rustdoc (`RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps`), tier-grouped Tier 1 (`--all-targets`) and Tier 2 (`--lib --bins`) Clippy (`--locked`), `fast-test` workspace tests (`RUSTFLAGS="-D warnings" cargo test --locked --profile fast-test --workspace`), and `--guardrails` (all CI `docs-check` static checks except `actionlint` and `shellcheck`: JS syntax via `node --check` — skipped with a warning locally if `node` is absent, enforced in CI — hook and repository shell script executable/syntax checks, Python `py_compile`, Cargo version / npm manifest / docs asset validation, SVG XML well-formedness, and `tools/check_ci_guardrails.py` self-test, privacy/hygiene/workflow/PR-diff checks, and `--cpd`).
   - Workspace Cargo features are detected automatically via `cargo metadata --no-deps`: when zero workspace features exist, redundant `--all-features` and `--no-default-features` Clippy passes are skipped; when any workspace crate defines a Cargo feature (or when `--full-feature-matrix` is passed), all Tier 1 passes run consecutively followed by all Tier 2 passes.
   - When adding or updating dependencies in `Cargo.toml`, refresh and commit `Cargo.lock` (for example via `cargo update --workspace` or `./tools/with_ramdisk.sh cargo check --workspace`) before running `--locked` checks.

## Security Vulnerabilities

Please **do not** report security vulnerabilities in public issues or pull requests. Follow [`SECURITY.md`](SECURITY.md) to submit a private report via GitHub Security Advisories.
