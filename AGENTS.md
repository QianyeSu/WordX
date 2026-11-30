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
