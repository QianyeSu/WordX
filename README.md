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
  <img src="https://img.shields.io/badge/status-v0.1.0_pre--release-1E4E8C?style=flat-square" alt="status: v0.1.0 pre-release" />
  <img src="https://img.shields.io/badge/pure-Rust-2B579A?style=flat-square" alt="pure-Rust" />
  <img src="https://img.shields.io/badge/macOS_%C2%B7_Linux_%C2%B7_Windows-111113?style=flat-square" alt="macOS · Linux · Windows" />
  <img src="https://img.shields.io/badge/MCP_server-50_tools-3B82F6?style=flat-square" alt="MCP server: 50 tools" />
  <a href="LICENSE-MIT"><img src="https://img.shields.io/badge/license-MIT_OR_Apache--2.0-55555a?style=flat-square" alt="MIT OR Apache-2.0" /></a>
</p>

<p align="center">
  <a href="https://qianyesu.github.io/WordX/">Documentation</a> ·
  <a href="#a-look-around">A look around</a> ·
  <a href="#why-wordx">Why WordX</a> ·
  <a href="#built-for-agents">Built for agents</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#capabilities">Capabilities</a> ·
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

| Surgical by design | Streaming & lean | Academic-grade fidelity | Agent-ready MCP |
| :--- | :--- | :--- | :--- |
| Patches UTF-8 byte spans in descending order without full-DOM re-serialization. Keeps `<w:document>` roots, `<mc:AlternateContent>` textboxes, and `mc:Ignorable` namespaces byte-identical. | Streams untouched ZIP parts (images, fonts, themes) via `raw_copy_file`. Single rolling `*.backup_session.docx`, same-FS atomic write, and `9.9 MiB` RSS on a `50 MiB` `.docx`. | Native `<m:oMath>` / `<m:eqArr>` math, read-only Zotero SQLite + `.bib`/`.ris` citations, LCS word-level Track Changes diff, and bilingual Nature / Chinese thesis `SEQ`/`REF` xrefs. | Sandboxed stdio JSON-RPC 2.0 server exposing **50 tools** with `--allow-dir` root confinement, `--toolset` filtering, `--untrusted-fence`, and `--if-match` SHA-256 locks. |

### Benchmark: Legacy OpenXML Skill vs WordX CLI

Controlled 4-task bilingual `.docx` benchmark (`d87f81f`, `gemini-4-hydrogen-high`, identical fixtures and 61 deterministic + macOS Word assertions):

| Metric | Legacy Python / OpenXML Skill | `WordX` CLI (`0.1.0`) | Delta |
| :--- | ---: | ---: | ---: |
| **Output tokens** | `71,975` | **`33,086`** | **`−54.0%` (`2.18×` fewer)** |
| **Fresh (uncached) input tokens** | `306,117` | **`272,686`** | **`−10.9%`** |
| **Total wall-clock time** | `441.0 s` | **`408.0 s`** | **`−7.5%`** |
| **Checks & macOS Word open** | `61 / 61` · `5 / 5` clean | **`61 / 61` · `5 / 5` clean** | `100%` (`0` dialogs) |

<sub>Effective cache-weighted input (`fresh + 0.1×cache`): `472.7k` vs `467.6k` (`−1.1%`). Full methodology, caveats, and per-task telemetry in [`benchmarks/2026-12-01/README.md`](benchmarks/2026-12-01/README.md).</sub>

---

## Architecture & Citation Flow

<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/assets/architecture-pipeline.svg" alt="4-stage surgical OOXML byte-span pipeline" width="100%" /><br />
      <sub><strong>Byte-span pipeline:</strong> 7-crate workspace isolating ZIP passthrough, XML span surgery, OMML, citations, and atomic commit. (<a href="ARCHITECTURE.md">ARCHITECTURE.md</a>)</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/assets/zotero-offline-flow.svg" alt="4-stage offline Zotero SQLite to Word field flow" width="100%" /><br />
      <sub><strong>Offline Zotero flow:</strong> 6-level read-only SQLite discovery (<code>mode=ro</code>) to <code>ADDIN ZOTERO_ITEM</code> / <code>BIBL</code> and lossless submission <code>unlink</code>.</sub>
    </td>
  </tr>
</table>

---

<a id="quick-start"></a>
## Quick Start

```bash
# Inspect structure, outline, and paginated paragraphs
wordx outline paper.docx --json
wordx read paper.docx --limit 40 --offset 0

# Surgical Track Changes edit with native OMML math & italic p-value
wordx edit replace-text paper.docx --para id:1A2B3C4D \
  --old "weak trend" --new "rate \$\\alpha_k\$ (*p* < 0.01)" --track

# Offline Zotero citation injection & Nature pre-write validation
wordx cite inject paper.docx --anchor "adaptive solver" --keys ABCD1234 --style nature --track
wordx validate paper.docx --profile nature --json
```

<a id="built-for-agents"></a>
### Sandboxed MCP Server & Agent Skill

Run `wordx` as a zero-dependency stdio MCP server for Antigravity, Claude Code, or Cursor (use `--read-only` to disable mutating tools, `--toolset` to scope capabilities, and `--untrusted-fence` to isolate document text):

```json
{
  "mcpServers": {
    "wordx": {
      "command": "/path/to/wordx",
      "args": [
        "mcp",
        "--allow-dir", "/path/to/manuscripts",
        "--toolset", "core,cite,xref,review,layout",
        "--untrusted-fence"
      ]
    }
  }
}
```

A reusable agent workflow skill is included at [`skills/wordx/SKILL.md`](skills/wordx/SKILL.md), and the interactive static documentation site is hosted at [qianyesu.github.io/WordX](https://qianyesu.github.io/WordX/) ([`docs/index.html`](docs/index.html)).

---

<a id="capabilities"></a>
## Capabilities

<details>
<summary><strong>Full CLI & Crate Reference</strong> — Click to expand all subcommands, citation discovery, and build options</summary>

### 7-Crate Workspace

- **Surgical Byte-Span Engine (`wordx-span`)**: Indexes paragraphs, tables, bookmarks, complex fields (`fldChar` stacks), math equations, and revisions by exact UTF-8 byte offsets across `document.xml`, `header*`, `footer*`, `footnotes`, `endnotes`, and `comments.xml`; skips `<mc:Fallback>` duplicates inside `<mc:AlternateContent>` text boxes; supports `id:<HEX>` (`w14:paraId`) and `bm:<NAME>` locators.
- **Zero-Recompression Container (`wordx-pkg`)**: `wordx new`, `wordx split`, `wordx merge`, `wordx stats`, `wordx meta`, `wordx check-dir`; streams untouched media/themes via `raw_copy_file`, exposes `sha256` digests (`wordx inspect --json`) with `--if-match <SHA256>` optimistic concurrency, maintains a single rolling `*.backup_session.docx`, and performs atomic same-filesystem replacement.
- **In-Place Editing, Tables, Lists, Charts & Templates (`wordx-review`)**:
  - `wordx outline`, `wordx read --limit --offset --max-chars`, `wordx search --limit`, `wordx edit replace-text | insert-after | insert-before | delete-para` (`--part header1|footer1|footnotes|endnotes`).
  - `wordx table list | read | set-cell | append-row | insert-row | delete-row | merge | split | widths | style | checkbox | export` (`gridSpan` + `vMerge`, `--preset three-line`, `<w14:checkbox>`, CSV/TSV/Markdown/JSON export).
  - `wordx list ls | add` (`word/numbering.xml`, `--items "Item|sub:2"`), `wordx textbox`, `wordx chart`, and `wordx template`.
  - `wordx format inspect | text | para | page | preset | sections | page-break | landscape | page-num | styles | style-set | clear | toc`.
  - `wordx comments list | add | resolve | strip | export` (`comments.xml`, `commentsExtended.xml`, `commentsIds.xml`), `wordx footnote list | add | delete [--endnote]`, `wordx link list | add | check`.
  - `wordx diff <old> <new> -o <out>`, `wordx review stats | summary | list | accept | reject | accept-all`, `wordx sanitize`, `wordx doctor`, `wordx completions`, and transactional `wordx batch --script ops.json`.
- **Pluggable Citation Guard & Engine (`wordx-cite`)**: `wordx cite db-info | search | inject | bib-init | edit | merge | sync-preview | unlink | import | styles | switch-style | audit | repair | export-bib | upgrade-temp` supporting live Zotero CSL fields, placeholders, `.bib`/`.ris` files, EndNote `{Author, Year #Rec}`, and `ZOTERO_TRACK_HAZARD` detection.
- **Figures & Auto Cross-Refs (`wordx figure` / `table` / `eq` / `xref` / `sync-fields`)**: `asvg:svgBlip` + PNG fallback, collision-free `<wp:docPr>`, English (`Fig. 1a`, `Fig. S1`, `Extended Data Table 1`, `Eq. (2)`), Chinese (`图1-2`, `表1-2`, `式(1-2)`), custom `--label Scheme` `SEQ`/`REF \h` linking, and `wordx sync-fields` full field/Zotero refresh.
- **LaTeX-Subset ↔ OMML & Linter (`wordx-omml` / `wordx-review`)**: `wordx math insert-numbered` and `<m:oMath>`, `<m:f>`, `<m:d>`, and Nature `<m:eqArr>` `#(n)` compilation; lints dash rules (`-` / `–` / `−`, no prose `—`), italic *p*-values, `xml:space="preserve"`, and `FONT_PLATFORM_DRIFT`.
- **Word Bridge & Export (`wordx-bridge`)**: macOS AppleScript & Windows PowerShell COM `--word-sync`, real page/line `wordx locate`, and `wordx export pdf | pages | md`.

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

Optional user config at `~/.config/wordx/config.toml`:

```toml
author = "Author Name"
default_profile = "academic"
citation_mode = "live"
zotero_db_path = "/path/to/Zotero"
session_backup = true
```

</details>

---

<a id="license"></a>
## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
