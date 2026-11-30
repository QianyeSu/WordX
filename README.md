# wordx

**Pure-Rust, zero-dependency, surgical OOXML (`.docx`) CLI built for AI agents and academic manuscripts.**

`wordx` edits `.docx` files via byte-preserving in-place XML span patching rather than full-DOM re-serialization, keeping all `mc:Ignorable` namespaces, Zotero/EndNote/Mendeley/NoteExpress citations, Word native `<m:oMath>` equations, Track Changes (`<w:ins>`/`<w:del>`), and 600 DPI media streams intact.

## Key Capabilities

- **Surgical Byte-Span Engine (`wordx-span`)**: Indexes paragraphs, tables, bookmarks, complex fields (`fldChar` stacks), math equations, and revisions by exact UTF-8 byte offsets across `document.xml`, `header*`, `footer*`, `footnotes`, `endnotes`, and `comments.xml`; skips `<mc:Fallback>` duplicates inside `<mc:AlternateContent>` text boxes; supports stable `id:<HEX>` (`w14:paraId`) and `bm:<NAME>` locators; applies non-overlapping descending patches while asserting byte-identical root declarations.
- **Zero-Recompression Package Container (`wordx-pkg`)**: Streams untouched ZIP parts (images, fonts, themes) via `raw_copy_file`, maintains a single rolling `*.backup_session.docx`, performs same-filesystem atomic writes, and clears macOS `com.apple.quarantine` attributes.
- **In-Place Editing, Tables & Batching (`wordx-review` / `wordx batch`)**:
  - `wordx edit replace-text | insert-after | insert-before | delete-para` (and `wordx read|search|edit replace-text --part header1|footer1|footnotes|endnotes`) with automatic style inheritance, inline `$latex$`/`*p*` markup, and safe `<w:ins>`/`<w:del>` Track Changes.
  - `wordx table list | read | set-cell | append-row | checkbox` preserving `<w:tcPr>` borders/widths and toggling both Unicode boxes and modern `<w14:checkbox>` SDTs.
  - `wordx comments list | add | strip` extracts paragraph anchors, inserts range-anchored comments and threaded replies across `comments.xml`, `commentsExtended.xml`, and `commentsIds.xml`.
  - `wordx batch --script ops.json` executes multi-step edits as a single validated atomic transaction.
  - `wordx review accept-all [--dry-run] [--strip-comments]` cleans revisions/comments while catching orphan `<m:oMath>` hazards.
- **Pluggable Citation Guard & Engine (`wordx-cite`)**: Read-only local Zotero SQLite and `.bib` / `.ris` library search & injection (`wordx cite db-info | search | inject`, supporting live Zotero CSL fields, yellow placeholders, and EndNote CWYW temporary citations `{Author, Year #Rec}`, with 6-level custom-DB discovery across `--db`, `WORDX_ZOTERO_DB`, `ZOTERO_DATA_DIR`, `config.toml`, Zotero `profiles.ini` + `prefs.js`, and `~/Zotero`); protects Zotero (`ADDIN ZOTERO_ITEM CSL_CITATION`), EndNote (`ADDIN EN.CITE`), Mendeley (`CSL_CITATION` / `<w:sdt>`), and NoteExpress (`ADDIN NE.Ref`) fields; runs pre-write JSON/XML validation gates across parts; performs lossless `unlink` for journal submission.
- **DrawingML Figure Suite & Auto Cross-Ref Engine (`wordx figure` / `wordx xref`)**:
  - `wordx figure list | replace | insert | renumber` parses PNG/JPEG dimensions natively, allocates `<wp:docPr>` IDs collision-free across `document.xml` and headers/footers, wires `[Content_Types].xml`, `word/_rels/document.xml.rels`, `word/media/`, and in-place namespaced `<w:drawing>` blocks.
  - `wordx figure sync | reorder | link` and `wordx xref list | sync` provide Zotero-style automatic figure numbering: physically delete/reorder figure+caption blocks (`--delete 4 --order 1,7,2,3,...`), rewrite single refs, compound ranges (`Figs. 2–5`), lists (`Figs. 2, 4, and 7`), and Extended Data / Supplementary scopes (`--scope extended_data|supplementary`), flag dangling references, upgrade prose/captions to Word native bookmarks + `SEQ`/`REF \h` fields, and enable `<w:updateFields w:val="true"/>`.
- **LaTeX-subset ↔ OMML Math (`wordx-omml`)**: Compiles inline/display math into native Word `<m:oMath>` / `<m:oMathPara>` (`<m:f>` stacked fractions, `<m:d>` adaptive delimiters, Nature `<m:eqArr>` right-aligned `#(n)` equations) and rejects slash-degraded fractions.
- **Academic & Review Linter (`wordx-review`)**: Inspects comments, Track Changes, `xml:space="preserve"` run boundaries, dash conventions (`-` / `–` / `−`, no prose `—`), lowercase italic *p*-values, and orphan math nodes.
- **Cross-Platform Word Bridge (`wordx-bridge`)**: Coordinates with live Microsoft Word on macOS (AppleScript) and Windows (PowerShell COM) for safe save/close/reload (`--word-sync`) and real rendered page/line lookups (`wordx locate --query ...` or `wordx locate --para p18`), with clean offline fallback on Linux.
- **Sandboxed Stdio MCP Server & Reusable Skill (`wordx mcp` / `skills/wordx/SKILL.md`)**: Zero-dependency JSON-RPC 2.0 MCP server over stdio exposing 25 read/write tools confined to explicit `--allow-dir` roots (plus `--read-only` mode).

## Quick Examples

```bash
wordx inspect paper.docx --json
wordx search paper.docx "Hadley"
wordx edit replace-text paper.docx --anchor "Hadley circulation" --old "old" --new "eddy \$u'v'\$ (*p* < 0.01)" --track
wordx table set-cell form.docx --table 0 --row 1 --col 1 --text "Mouse"
wordx table checkbox form.docx --label "Online Purchase" --checked true
wordx batch paper.docx --script ops.json -o paper_out.docx
wordx review accept-all paper.docx --dry-run
wordx review accept-all paper.docx -o paper_clean.docx --strip-comments
wordx cite unlink paper_clean.docx -o paper_submit.docx
wordx cite db-info --json
wordx cite search "Frierson" --db /custom/Zotero --limit 5
wordx cite search "Frierson" --bib refs.ris --json
wordx cite inject paper.docx --anchor "Hadley circulation" --keys ABCD1234 --style nature --track
wordx cite inject paper.docx --para p18 --bib refs.ris --keys 42 --mode endnote --track
wordx locate paper.docx --para p18 --json
wordx figure list paper.docx --json
wordx figure replace paper.docx --figure 0 --image fig1_v2.png
wordx figure insert paper.docx --image fig_new.png --para p45 --width-cm 14 --caption "Figure 2 | ..."
wordx read paper.docx --part header1
wordx edit replace-text paper.docx --part header1 --para p0 --old "Draft" --new "Revised"
wordx edit replace-text paper.docx --para id:1A2B3C4D --old "old" --new "new" --track
wordx comments add paper.docx --para p12 --target-text "Hadley circulation" --text "Clarify seasonal average."
wordx figure renumber paper.docx --from 2 --delta 1 --track
wordx figure reorder paper.docx --delete 4 --order 1,7,2,3,5,6,8,9,10 --track
wordx figure sync paper.docx --scope extended_data --track
wordx figure link paper.docx --scope main
wordx xref list paper.docx --json
wordx xref sync paper.docx
wordx format inspect paper.docx --json
wordx format text paper.docx --all --font "Times New Roman" --east-asia "宋体" --size "小四" --color black
wordx format para paper.docx --range p20..p60 --line-spacing 2.0 --first-line 2ch --align justify
wordx format page paper.docx --paper a4 --margin 0.6in --line-numbers continuous
wordx format preset cover_letter.docx nature-cover-letter
wordx mcp --allow-dir ./manuscripts
```

## MCP Server & Agent Skill

Run `wordx` as a sandboxed stdio MCP server for Antigravity, Claude Code, or Cursor (use `--read-only` to disable mutating tools, and pass one or more `--allow-dir` roots):

```json
{
  "mcpServers": {
    "wordx": {
      "command": "/path/to/wordx",
      "args": ["mcp", "--allow-dir", "/path/to/manuscripts"]
    }
  }
}
```

A reusable agent workflow skill is included at [`skills/wordx/SKILL.md`](skills/wordx/SKILL.md).

## Custom Zotero Database Discovery Order

`wordx cite db-info|search|inject` opens `zotero.sqlite` **strictly read-only** (`mode=ro`, falling back to `immutable=1` when Zotero desktop holds a WAL lock) in this priority order:

1. `--db <path>` CLI flag (accepts either a `zotero.sqlite` file or its parent directory)
2. `WORDX_ZOTERO_DB` environment variable
3. `ZOTERO_DATA_DIR` environment variable
4. `zotero_db_path` in `~/.config/wordx/config.toml` (or `%APPDATA%\wordx\config.toml`)
5. Zotero desktop `profiles.ini` + `prefs.js` (`extensions.zotero.dataDir`, handling external SSDs, Windows backslashes, and UTF-8/`\uXXXX` escapes)
6. Default `~/Zotero/zotero.sqlite`

## Building (Zero-SSD-TBW RAM Disk on macOS)

```bash
./tools/with_ramdisk.sh cargo test --release --workspace
./tools/with_ramdisk.sh cargo build --release -p wordx-cli
```

The compiled binary is written to `/Volumes/CargoRAM/wordx-target/release/wordx`.

## Configuration

Optional user config at `~/.config/wordx/config.toml`:

```toml
author = "Your Name"
default_profile = "academic"
citation_mode = "live"
zotero_db_path = "/Volumes/ExternalSSD/Zotero"
session_backup = true
```

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
