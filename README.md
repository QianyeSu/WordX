<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/wordx-wordmark-dark.svg" />
    <img src="docs/assets/wordx-wordmark.svg" alt="WORDX" height="26" />
  </picture>
</p>

<p align="center">
  <img src="docs/assets/wordx-logo.svg" alt="WordX cobalt emblem" width="128" height="128" />
</p>

<h1 align="center">WordX</h1>

<p align="center">
  <strong>Pure-Rust, zero-dependency, surgical OOXML (<code>.docx</code>) engine built for AI agents and academic manuscripts.</strong><br />
  <sub>In-place UTF-8 byte-span XML patching — preserving <code>mc:Ignorable</code> namespaces, native OMML math, Track Changes, and offline Zotero fields intact.</sub>
</p>

<p align="center">
  <a href="https://github.com/QianyeSu/WordX/actions/workflows/ci.yml"><img src="https://github.com/QianyeSu/WordX/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/QianyeSu/WordX/releases/latest"><img src="https://img.shields.io/github/v/release/QianyeSu/WordX?style=flat-square&color=1E4E8C" alt="GitHub Release" /></a>
  <a href="https://wordx.readthedocs.io/en/latest/"><img src="https://img.shields.io/badge/docs-Read_the_Docs-1E4E8C?style=flat-square" alt="docs: Read the Docs" /></a>
  <a href="https://www.npmjs.com/package/wordx"><img src="https://img.shields.io/npm/v/wordx?style=flat-square&color=2B579A" alt="npm: wordx" /></a>
  <img src="https://img.shields.io/badge/macOS_%C2%B7_Linux_%C2%B7_Windows-111113?style=flat-square" alt="macOS · Linux · Windows" />
  <img src="https://img.shields.io/badge/MCP_server-50_tools-3B82F6?style=flat-square" alt="MCP server: 50 tools" />
  <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT_OR_Apache--2.0-55555a?style=flat-square" alt="MIT OR Apache-2.0" /></a>
</p>

<p align="center">
  <a href="https://wordx.readthedocs.io/en/latest/">Documentation</a> ·
  <a href="#a-look-around">A look around</a> ·
  <a href="#why-wordx">Why WordX</a> ·
  <a href="#built-for-agents">Built for agents</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#capabilities">Capabilities</a> ·
  <a href="#contributing">Contributing</a> ·
  <a href="#license">License</a>
</p>

---

<a id="a-look-around"></a>
<p align="center">
  <img src="docs/assets/wordx-demo.gif" alt="WordX surgical workflow animated demo" width="100%" />
</p>
<p align="center">
  <sub><code>wordx edit --track</code>, bilingual word-level redline, <code>−54.0%</code> output token benchmark, and zero-dialog macOS Word open · <a href="docs/assets/wordx-promo.mp4">Watch 1080p promo video (.mp4)</a> · <a href="docs/assets/wordx-readme-hero.svg">Static overview (.svg)</a></sub>
</p>

---

<a id="why-wordx"></a>
## Why WordX

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/why-wordx-dark.svg" />
    <img src="docs/assets/why-wordx.svg" alt="Why WordX: Surgical by design, Streaming & lean, Academic-grade fidelity, Agent-ready MCP" width="100%" />
  </picture>
</p>

### Benchmark: Legacy OpenXML Skill vs WordX CLI

Controlled 4-task bilingual `.docx` benchmark (`d87f81f`, `gemini-4-hydrogen-high`, identical fixtures and 61 deterministic + macOS Word assertions):

| Metric | Legacy Python / OpenXML Skill | `WordX` CLI (`0.1.0`) | Delta |
| :--- | ---: | ---: | ---: |
| **Output tokens** | `71,975` | **`33,086`** | **`−54.0%` (`2.18×` fewer)** |
| **Fresh (uncached) input tokens** | `306,117` | **`272,686`** | **`−10.9%`** |
| **Total wall-clock time** | `441.0 s` | **`408.0 s`** | **`−7.5%`** |
| **Checks & macOS Word open** | `61 / 61` · `5 / 5` clean | **`61 / 61` · `5 / 5` clean** | `100%` (`0` dialogs) |

<sub>Effective cache-weighted input (`fresh + 0.1×cache`): `472.7k` vs `467.6k` (`−1.1%`). Full methodology, caveats, and per-task telemetry in [`benchmarks/README.md`](benchmarks/README.md).</sub>

---

## Architecture & Citation Flow

<p align="center">
  <img src="docs/assets/architecture-pipeline.svg" alt="4-stage surgical OOXML byte-span pipeline" width="100%" /><br />
  <sub><strong>Byte-span pipeline:</strong> 7-crate workspace isolating ZIP passthrough, XML span surgery, OMML, citations, and atomic commit. (<a href="ARCHITECTURE.md">ARCHITECTURE.md</a>)</sub>
</p>

<p align="center">
  <img src="docs/assets/zotero-offline-flow.svg" alt="4-stage offline Zotero SQLite to Word field flow" width="100%" /><br />
  <sub><strong>Offline Zotero flow:</strong> 6-level read-only SQLite discovery (<code>mode=ro</code>) to <code>ADDIN ZOTERO_ITEM</code> / <code>BIBL</code> and lossless submission <code>unlink</code>.</sub>
</p>

---

<a id="quick-start"></a>
## Quick Start

```bash
# Install via npm (macOS arm64/x64, Linux x64/arm64, Windows x64) or Homebrew
npm install -g wordx
brew install QianyeSu/tap/wordx
# Or build from source:
cargo install --git https://github.com/QianyeSu/WordX wordx-cli

# Inspect structure, outline, and paginated paragraphs
wordx outline paper.docx --json
wordx read paper.docx --limit 40 --offset 0

# Surgical Track Changes edit with native OMML math & italic p-value
wordx edit replace-text paper.docx --para id:1A2B3C4D \
  --old "weak trend" --new "rate \$\\alpha_k\$ (*p* < 0.01)" --track

# Offline Zotero citation injection, OOXML validation & Nature rule linting
wordx cite inject paper.docx --anchor "adaptive solver" --keys ABCD1234 --style nature --track
wordx validate paper.docx --json
wordx lint paper.docx --profile nature --json
```

<a id="built-for-agents"></a>
### Sandboxed MCP Server & Agent Skill

Register `wordx` as a zero-dependency stdio MCP server and install the bundled companion skill (`SKILL.md`) in one command for Claude Code, Cursor, Antigravity, or Claude Desktop:

```bash
# One-command onboarding (merges mcpServers.wordx and installs SKILL.md)
wordx setup --client claude-code --allow-dir /path/to/manuscripts
wordx setup --client cursor --allow-read-dir /path/to/references --allow-write-dir /path/to/manuscripts \
  --author "Reviewer Name" --toolset core,cite,xref,review,layout --untrusted-fence
wordx setup --client antigravity --dry-run --json
wordx setup --client claude-desktop --skip-skill
```

Supported sandbox and session flags (`--allow-dir` or split `--allow-read-dir` / `--allow-write-dir` roots, `--read-only` to disable mutating tools, `--author` for the session Track Changes/comment author, `--toolset` to scope capabilities, `--no-overwrite` to forbid in-place overwrites, and `--untrusted-fence` to isolate document text) are forwarded directly into `mcpServers.wordx.args`. Existing configs are patched non-destructively (preserving unrelated servers, key order, formatting, and symlinked config targets), a single rolling `*.backup_session.*` backup is written before replacing any existing file (bypassable with `--no-backup`), `--dry-run` previews a unified diff without touching disk, and replacing a different existing `mcpServers.wordx` entry or user-edited `SKILL.md` requires `--force`. Use `--config-path` or `--skill-dir` to override default OS paths.

<details>
<summary><strong>Manual MCP JSON configuration (fallback reference)</strong></summary>

```json
{
  "mcpServers": {
    "wordx": {
      "command": "wordx",
      "args": [
        "mcp",
        "--allow-read-dir", "/path/to/references",
        "--allow-write-dir", "/path/to/manuscripts",
        "--author", "Reviewer Name",
        "--toolset", "core,cite,xref,review,layout",
        "--untrusted-fence"
      ]
    }
  }
}
```

</details>

A reusable agent workflow skill is included at [`skills/wordx/SKILL.md`](skills/wordx/SKILL.md) (and embedded in the `wordx` binary for `wordx setup`), and the interactive documentation site is hosted on Read the Docs at [wordx.readthedocs.io](https://wordx.readthedocs.io/en/latest/) from [`docs/index.html`](docs/index.html).

---

<a id="capabilities"></a>
## Capabilities

<details>
<summary><strong>Full CLI & Crate Reference</strong> — Click to expand all subcommands, citation discovery, and build options</summary>

### 7-Crate Workspace

- **Surgical Byte-Span Engine (`wordx-span`)**: Indexes paragraphs, tables, bookmarks, complex fields (`fldChar` stacks), math equations, and revisions by exact UTF-8 byte offsets across `document.xml`, `header*`, `footer*`, `footnotes`, `endnotes`, and `comments.xml`; skips `<mc:Fallback>` duplicates inside `<mc:AlternateContent>` text boxes; isolates `<w:noBreakHyphen/>`, `<w:softHyphen/>`, `<w:sym/>`, `<w:hyperlink>`, and `<w:moveFrom>` cluster barriers; supports `id:<HEX>` (`w14:paraId`) and `bm:<NAME>` locators.
- **Zero-Recompression Container (`wordx-pkg`)**: `wordx new [--from-dotx <TEMPLATE>] [--from-md <FILE>] [--clear-body]`, `wordx split`, `wordx merge`, `wordx stats [--section <HEADING>] [--body-only] [--exclude-refs] [--exclude-captions] [--exclude-sections <CSV>]`, `wordx meta`, `wordx undo` (alias `restore-backup`, `--dry-run`, `--if-match`, `--word-sync`; MCP: `wordx_meta` with `action: "restore_backup"`, `dry_run`, `if_match`, `word_sync`), `wordx check-dir`, `wordx validate` (UTF-8/UTF-16LE/BE BOM decoding and malformed UTF-16 rejection, structural invariants `[STRUCT-TC-NO-P]` / `[STRUCT-DELTEXT]` / `[FLD-UNBALANCED]`, `[PKG-CASE-COLLISION]` case-colliding ZIP entries, `[MEDIA-MAGIC]` media header signature checks, and OLE2 `EncryptedPackage` password-protected package detection); pre-write gate validates all modified `.xml`/`.rels` parts (`mc:Ignorable` namespaces, footnote/endnote citations, relationship targets, and `<w:hyperlink>` relationship types) before touching disk; streams untouched media/themes via `raw_copy_file`, deduplicates normalized ZIP entries on save, exposes `sha256` digests (`wordx inspect --json`) with `--if-match <SHA256>` optimistic concurrency, maintains a single rolling `*.backup_session.docx` (bypassable on any subcommand with global `--no-backup`), and performs atomic same-filesystem replacement.
- **In-Place Editing, Tables, Lists, Charts & Templates (`wordx-review`)**:
  - `wordx outline`, `wordx read [--para p10,p14|p20-p22|p20..p22|id:HEX|bm:NAME] [--range p0..p40] [--section <HEADING>] [--part body|all|header1|footer1|footnotes|endnotes|comments] [--inline-tables] [--include-notes] [--include-comments] [--limit] [--offset] [--max-chars]` (`--part all` unifies multi-story reading across `document.xml`, headers, footers, footnotes, endnotes, and comments with per-item `part` labels), `wordx search [--section <HEADING>] [--part all] [--limit]` (body, `header*`, `footer*`, `footnotes`, `endnotes`, `comments.xml`), `wordx edit replace-text | insert-after [--preserve-heading-props] | insert-before [--preserve-heading-props] | delete-para | append-md` (`insert-after`/`insert-before` strip cloned `<w:keepNext/>` and `<w:outlineLvl>` by default so body paragraphs inserted after headings do not pollute the TOC/Navigation Pane, unless `--preserve-heading-props` is passed; `--part header1|footer1|footnotes|endnotes`; `new --from-md` & `append-md` support YAML frontmatter -> `docProps/core.xml`, footnotes, GFM task lists, callouts, pipe-table alignments, Headings 1–6, and fenced code blocks).
  - `wordx table list | read | set-cell | append-row | insert-row | delete-row [--track] | convert-to-text | merge | split | widths | style | checkbox | export` (tracked `<w:trPr>` row revisions, reading-order table unwrap, logical `grid_col` coordinates `[rXcY..cZ span=S]` + `[vMerge=...]`, `--preset three-line`, `<w14:checkbox>`, CSV/TSV/Markdown/JSON export).
  - `wordx list list|ls | add` (`word/numbering.xml`, `--items "Item|sub:2"`), `wordx textbox`, `wordx chart`, and `wordx template`; global `--json` works across all subcommands (including `read`, `table read`, and structured JSON errors on stderr).
  - `wordx format inspect | text [--caps true|false|clear] [--clear-char-spacing] [--sync-numbering] [--replace-font "FROM=TO"] | para [--first-line ... | --hanging ...] [--outline-level 0..9|body|clear] | page | preset | sections | page-break | landscape | page-num | styles | fonts [--clean-unused] [-o <OUT>] [--dry-run] | style-set [--sync-numbering] | clear | toc [--levels 1-3] [--label "Extended Data Fig."] [--populate|--no-populate] [--wrap-sdt] [--harden-styles] [--update-fields-on-open] | toc-styles [--latin-font ...] [--cjk-font ...] [--levels 1-3] | bib-style [--latin-font ...] [--cjk-font ...] [--hanging-indent ...] [--size 7.5pt|六号] [--keep-next-bilingual] | clean-outline` (`--first-line` and `--hanging` are mutually exclusive; `--replace-font` renames exact font values across body, styles, headers/footers, notes, and `word/fontTable.xml`; `format fonts --clean-unused` prunes unreferenced `<w:font>` declarations and orphaned font embeds; `toc-styles --levels` scopes `TOC 1`–`TOC 9` hardening to the given inclusive range such as `1-3` or `2-4`; `bib-style --size` and `--keep-next-bilingual` synchronize bibliography style/run sizes and keep bilingual CJK+English pairs together with zero-touch idempotency).
  - `wordx comments list | add | resolve | strip | export` (`comments.xml`, `commentsExtended.xml`, `commentsIds.xml`; multi-part mixed-run comment stripping), `wordx footnote list | add | delete [--endnote]`, `wordx link list | add | update | check`.
  - `wordx diff <old> <new> -o <out>`, `wordx review stats | summary | list | accept | reject | accept-all | reject-all [--part <part>]` (multi-part across body, notes, headers, footers, plus deleted paragraph-break merge on accept), `wordx protect get | set [--mode read-only|comments|tracked-changes|forms] [--password <SECRET>] [--current-password <SECRET>] [--formatting] [--force] | clear [--password <SECRET>] [--force]` (`<w:documentProtection>` in `CT_SETTINGS_ORDER` with OOXML SHA-512 agile password hashing and auto `<w:trackRevisions/>` for `tracked-changes`; MCP `wordx_meta` actions `protect_get` / `protect_set` / `protect_clear` allow `protect_get` under `--read-only`), `wordx sanitize [--clear-update-fields]` (clears `<w:updateFields>` and `w:dirty` flags across story parts; `--read-only` MCP allows `wordx_sanitize { inspect_only: true }` & `wordx_xref_sync { action: "list" }`), `wordx doctor`, `wordx setup`, `wordx completions`, and transactional `wordx batch --script ops.json` (including `append_md`, `meta_set`, `header_footer_set`, `preserve_heading_props`, and `hanging`); human-readable CLI output escapes ASCII C0/C1/DEL control sequences, line/paragraph separators, Unicode Bidi controls (`U+061C`, `U+200E`–`U+200F`, `U+2028`–`U+202E`, `U+2066`–`U+2069`), and Unicode tag characters (`U+E0000`–`U+E007F`).
- **Pluggable Citation Guard & Engine (`wordx-cite`)**: `wordx cite db-info [--list-libraries] | search [--library|--group <NAME|ID>] [--list-libraries] | inject [--library|--group ...] | bib-init | edit [--library|--group ...] | merge | sync-preview [--style-mode gbt7714-numeric --with-bib --bilingual --author-case upper|title] | sync-itemdata --from-json items.json [--detach-stale-uris] [--detach-uris <IDS>] | relink [--db|--bib] [--library|--group ...] [--style ...] [--dry-run] | unlink | import [--split-cjk-names] [--auto-language] [--library|--group ...] | styles | switch-style | audit [--library|--group ...] [--check-db-uri-drift] | repair [--unwrap-track-hazards] [--harden-bib-style] | export-bib | upgrade-temp` supporting live Zotero CSL fields (personal & group library URIs `http://zotero.org/groups/<groupID>/items/<KEY>`, multi-para `ZOTERO_BIBL` `<w:pPr>` + `snapToGrid`, 3+-author APA disambiguation, same-author cluster collapsing, numeric `prefix`/`label`/`locator`/`suffix` preservation, BOM-aware CSL-JSON `itemData` surgical sync and stale live DB URI detaching), full Zotero `unlink` parity (stripping `ZOTERO_BREF_*` bookmarks and `ZOTERO_PREF_*` custom properties across body/footnotes/endnotes/custom props), plain-text citation relinking (`(Author, Year)` & `[1]` via in-document References), BibLaTeX/LaTeX accent unescaping & `.bib` export, BCP-47 `--auto-language` normalization, placeholders, `.bib`/`.ris` files, EndNote `{Author, Year #Rec}` + Base64 `<w:fldData>` (`UTF-8`/`UTF-16`) decode & `EN.CITE` repair, CJK unsplit-creator / placeholder-PDF / `ZOTERO_LANGUAGE_*` / `ZOTERO_MODIFIED_LOCK` / `ZOTERO_DB_URI_DRIFT` / `ZOTERO_BIBL_*` & `REFERENCES_*` cross-check audit (merging bilingual bibliography continuation lines, stopping at post-reference back matter, and excluding author affiliation bylines from naked-superscript false positives), and `ZOTERO_TRACK_HAZARD` detection + safe `<w:ins>` unwrapping.
- **Figures & Auto Cross-Refs (`wordx figure` / `table` / `eq` / `xref` / `sync-fields`)**: `wordx figure replace | insert | props [--index|--rid|--caption] [--descr] [--title] [--width-cm|--width-pt|--width-in|--height-cm|--scale] [--allow-overflow] [--wrap] [--align] | audit [--fix-overflow] | renumber | sync | reorder | link` (`asvg:svgBlip` + PNG fallback, collision-free `<wp:docPr>`, `FIGURE_MISSING_ALT_TEXT` & `FIGURE_MARGIN_OVERFLOW` checks + auto-clamp), English (`Fig. 1a`, `Fig. S1`, `Extended Data Table 1`, `Eq. (2)`), Chinese (`图1-2`, `表1-2`, `式(1-2)`), custom `--label Scheme` `SEQ`/`REF \h` linking, quiet-open cached-field sync by default (`wordx sync-fields` and `wordx xref sync` refresh TOC/TOF/LOT + SEQ/REF/PAGEREF without forcing Word's open-time update prompt; pass `--update-fields-on-open` to opt in), and live Zotero/Word refresh.
- **LaTeX-Subset ↔ OMML & Linter (`wordx-omml` / `wordx-review`)**: `wordx math render | insert-numbered` and `<m:oMath>`, `<m:f>`, `<m:d>` (`\middle` `<m:sepChr>`), `<m:sPre>` (`\prescript`), `<m:func>`, `<m:borderBox>` (`\boxed`), `<m:scr>` (`\mathsf`/`\mathfrak`/`\mathtt`), `\limits`/`\nolimits`, `\displaystyle`, `\operatorname*`, `split`/`gather`/`smallmatrix`, lexical nested `\mathrm`/`\mathbf`/`\boldsymbol`/`\mathit` styles, `\substack`, and single-`<m:eqArr>` Nature `#(n)` round-trip; lints dash rules (`-` / `–` / `−`, no prose `—`), italic *p*-values, `xml:space="preserve"`, `OMML002` (allowing native Word `Cambria Math` + `w:cs="Times New Roman"`), `FONT_MOJIBAKE` (GBK-garbled CJK font detection across body, styles, and `fontTable.xml`), `FIELD_UPDATE_ON_OPEN`, `FONT_PLATFORM_DRIFT`, `FMT_STRAY_OUTLINE_LVL`, `FMT_HIDDEN_ALL_CAPS`, `NUM_FONT_DESYNC`, `NUM_DUPLICATE_HEADING`, `CJK_LAYOUT_DRIFT`, `LAY_LINENUM_SUPPRESSED`, and `PAG_RESTART_CONTINUITY`/`PAG_SECTION_LINK`.
- **Word Bridge & Export (`wordx-bridge`)**: macOS AppleScript & Windows PowerShell COM `--word-sync` (checks `Saved` state and skips `Save()` on unmodified open documents to prevent silent Word re-serialization; emits a non-blocking warning when legacy `compatibilityMode<=11` is detected on dirty saves), real page/line `wordx locate`, and `wordx export pdf | pages | md [--include-comments] [--section <HEADING>]` (streaming extracted media to disk).

### CLI `--json` Output Schema Conventions

- **Top-level JSON objects (`{...}`)**: Structured inspection, validation, linting, audit, font-table, stats, outline, and all mutating commands (`inspect`, `outline`, `validate`, `lint --json` returning `{ profile, summary, findings }`, `stats`, `cite audit`, `format fonts`, `format inspect`, `review summary`, `doctor`, `edit *`, `format *`, `cite sync-*`, etc.) emit a single JSON object.
- **Top-level JSON arrays (`[...]`)**: Unpaginated CLI list/query commands (`comments list --json`, `table list --json`, `figure list --json`, `review list --json`, `format styles --json`, `format sections --json`, and unpaginated `read --format json` / `search --json`) emit a bare JSON array. Passing pagination flags (`--limit`, `--offset`, or `--max-chars`) to `read --format json` or `search --json` wraps results in a paginated object (`{ total, returned, offset, limit, has_more, next_offset, items, ... }`).
- **MCP JSON objects & `structuredContent`**: Every MCP tool returns a top-level JSON object in both `content[0].text` and `structuredContent` (list/read tools use `{ total, items }` or paginated envelopes). When `--untrusted-fence` is enabled, `content[0].text` remains wrapped in `<untrusted_docx_content>` while `structuredContent` stays a parseable JSON object marked with `"untrusted": true`. MCP errors populate both `content[0].text` and `structuredContent` with `{ code, message, retryable, hint, details? }`.

### Custom Zotero Database Discovery Order

`wordx cite db-info|search|inject` opens `zotero.sqlite` **strictly read-only** (`mode=ro`, falling back to `immutable=1` when Zotero Desktop holds a WAL lock):

1. `--db <path>` CLI flag (accepts `zotero.sqlite` or its parent directory)
2. `WORDX_ZOTERO_DB` environment variable
3. `ZOTERO_DATA_DIR` environment variable
4. `zotero_db_path` in `~/.config/wordx/config.toml` (or `%APPDATA%\wordx\config.toml`)
5. Zotero Desktop `profiles.ini` + `prefs.js` (`extensions.zotero.dataDir`)
6. Default `~/Zotero/zotero.sqlite`

### Building & Configuration

```bash
# Standard Cargo build
cargo test --release --workspace
cargo build --release -p wordx-cli

# macOS Zero-SSD-TBW RAM disk build (fast incremental & release)
./tools/with_ramdisk.sh cargo test --profile fast-test --workspace
./tools/with_ramdisk.sh cargo test --release --workspace
./tools/with_ramdisk.sh cargo build --release -p wordx-cli
```

Optional user config at `~/.config/wordx/config.toml` (malformed config files fail fast with the file path and TOML parse location; pass `--ignore-config` to run with built-in defaults, or run `wordx doctor` to diagnose config and Zotero health):

```toml
author = "Author Name"
default_profile = "academic"
citation_mode = "live"
zotero_db_path = "/path/to/Zotero"
session_backup = true
```

Semantic CLI exit codes: `0` success, `1` runtime/I/O/`config.toml` error, `2` validation/lint threshold/`--check-only` parity failure, `3` `--if-match` SHA-256 conflict, `4` CLI usage/argument parse error.

</details>

---

<a id="contributing"></a>
## Contributing & AI-Assisted Development

Contributions are welcome — including workflows assisted by AI or coding agents — provided every change remains human-reviewed and high-signal:

- **Human-led, not autonomous autopilot**: AI/agent-assisted PRs are fine when you have personally read, understood, and verified every line; unreviewed drive-by or bulk automated PRs/issues may be closed without review.
- **Respect OOXML invariants**: Never full-DOM re-serialize `document.xml`; mutate via byte spans (`wordx-span`), keep media raw-copied, and preserve CLI / 50-tool MCP parity with tests and docs.
- **Verify locally & keep privacy clean**: Run `cargo fmt --all -- --check`, `cargo clippy`, and `cargo test --workspace` before opening a PR, and never commit confidential documents, local filesystem paths, or `target/` artifacts.

See [`CONTRIBUTING.md`](CONTRIBUTING.md), [`AGENTS.md`](AGENTS.md), and [`SECURITY.md`](SECURITY.md) for full contributor rules, MSRV/dependency checks, and private vulnerability reporting.

---

<a id="license"></a>
## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
