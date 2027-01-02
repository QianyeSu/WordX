# wordx Repository Agent Rules

## 1. Zero-SSD-TBW Build Rule (Mandatory on macOS)
- **NEVER** run bare `cargo build`, `cargo check`, or `cargo test` inside this repository (doing so writes hundreds of MB to `./target` on the physical SSD).
- **ALWAYS** invoke Cargo through `./tools/with_ramdisk.sh`, which routes `CARGO_TARGET_DIR=/Volumes/CargoRAM/wordx-target` and `TMPDIR=/Volumes/CargoRAM/tmp` into an APFS RAM disk:
  ```bash
  ./tools/with_ramdisk.sh cargo test --release --workspace
  ./tools/with_ramdisk.sh cargo build --release -p wordx-cli
  ```
- Prefer `--release` for builds and tests to minimize DWARF debug symbol bloat in RAM.
- Never force-eject `/Volumes/CargoRAM` when other sibling project caches exist on it.

## 2. Surgical Byte-Span OOXML Invariants
- **NEVER** full-DOM re-serialize `word/document.xml` (which strips `xmlns:*` declarations referenced by `mc:Ignorable` and triggers Word recovery mode that destroys field codes).
- All mutations MUST go through `wordx_span::PatchSet` (descending byte-span splicing) and pass:
  1. XML well-formedness check (`quick-xml`)
  2. Byte-for-byte `<w:document ...>` root opening tag identity check
  3. Citation integrity validation (`wordx_cite::validate_citations`)
- Media entries in `.docx` packages MUST use ZIP raw-copy (`raw_copy_file`) when unmodified.
- Keep user config (`~/.config/wordx/config.toml`) and personal author names out of tracked source code.

## 3. Open-Source PR & AI-Assisted Contribution Guardrails
- Keep every PR narrowly scoped to a single reproducible issue or cohesive feature; never submit bulk, speculative, or unverified AI-generated PRs or issue reports (see `CONTRIBUTING.md`).
- Enable the zero-dependency tracked pre-commit hook once per clone to catch formatting, staged diff hygiene (forbidden suppressions, milestone test names, privacy paths), naming, staged script permissions/syntax (`.githooks/pre-commit`, `tools/*.sh`, JS, Python; also runs `shellcheck` on staged shell scripts when available), npm manifest, SVG XML, and guardrail self-test issues locally before push (never runs `cargo build`, `cargo check`, `cargo clippy`, or `cargo test`):
  ```bash
  git config core.hooksPath .githooks
  ```
  Run it manually against staged changes with `./.githooks/pre-commit` (set `WORDX_PRECOMMIT_CPD=1 ./.githooks/pre-commit` to opt into local Rust copy-paste duplication checks).
- A human contributor must inspect, understand, and locally verify all changes before opening a PR using the shared CI check script:
  - macOS: `./tools/with_ramdisk.sh ./tools/run_ci_checks.sh --locked`
  - Linux: `./tools/run_ci_checks.sh --locked`
  - This runs formatting (`cargo fmt --all -- --check`), warning-free rustdoc (`RUSTDOCFLAGS="-D warnings" cargo doc --locked --workspace --no-deps`), tier-grouped Tier 1 (`--all-targets`) and Tier 2 (`--lib --bins`) Clippy (`--locked`), `fast-test` workspace tests (`RUSTFLAGS="-D warnings" cargo test --locked --profile fast-test --workspace`), and `--guardrails` (all CI `docs-check` static checks except `actionlint` and `shellcheck`: JS syntax via `node --check` — skipped with a warning locally if `node` is absent, enforced in CI — hook and repository shell script permissions/syntax, Python `py_compile`, Cargo version / npm manifest / docs asset checks, SVG XML well-formedness, and `tools/check_ci_guardrails.py` self-test, privacy/hygiene/workflow/PR-diff checks, and `--cpd`).
  - Workspace Cargo features are detected automatically via `cargo metadata --no-deps`: when zero workspace features exist, redundant `--all-features` and `--no-default-features` Clippy passes are skipped; when any workspace crate defines a Cargo feature (or when `--full-feature-matrix` is passed), all Tier 1 passes run consecutively followed by all Tier 2 passes.
  - When modifying `.githooks/pre-commit` or `tools/*.sh`, also run ShellCheck locally to match CI:
    ```bash
    shellcheck .githooks/pre-commit tools/run_ci_checks.sh tools/with_ramdisk.sh
    ```
  - When adding or updating dependencies in `Cargo.toml`, refresh and commit `Cargo.lock` (for example via `cargo update --workspace` or `./tools/with_ramdisk.sh cargo check --workspace`) before running `--locked` checks.
- Update regression tests and documentation (`README.md`, `skills/wordx/SKILL.md`, `docs/index.html`) whenever CLI options or MCP tool contracts change.
- Enforce domain-descriptive naming: filenames, Rust symbols, test names, temp fixture prefixes, and comments must describe domain behavior cleanly — never `issue_<N>`, `Issue #<N>`, `wave<N>`, `v0<NN>_`, or `PR #<N>`.
- Enforce strict privacy hygiene: never commit confidential `.docx` fixtures, local filesystem paths (such as user home-directory or local volume paths beyond existing synthetic test fixtures), or personal email addresses.
