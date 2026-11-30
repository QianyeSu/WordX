# wordx

[![Docs](https://img.shields.io/badge/docs-qianyesu.github.io%2Fwordx-1E4E8C?style=flat-square)](https://qianyesu.github.io/wordx/) · [Documentation Site](docs/index.html)

**Pure-Rust, zero-dependency, surgical OOXML (`.docx`) CLI built for AI agents and academic manuscripts.**

`wordx` edits `.docx` files via byte-preserving in-place XML span patching rather than full-DOM re-serialization, keeping all `mc:Ignorable` namespaces, Zotero/EndNote/Mendeley/NoteExpress citations, Word native `<m:oMath>` equations, Track Changes (`<w:ins>`/`<w:del>`), and 600 DPI media streams intact.

## Key Capabilities

- **Surgical Byte-Span Engine (`wordx-span`)**: Indexes paragraphs, tables, bookmarks, complex fields (`fldChar` stacks), math equations, and revisions by exact UTF-8 byte offsets across `document.xml`, `header*`, `footer*`, `footnotes`, `endnotes`, and `comments.xml`; skips `<mc:Fallback>` duplicates inside `<mc:AlternateContent>` text boxes; supports stable `id:<HEX>` (`w14:paraId`) and `bm:<NAME>` locators; applies non-overlapping descending patches while asserting byte-identical root declarations.
- **Zero-Recompression Package Container (`wordx-pkg`)**: Streams untouched ZIP parts (images, fonts, themes) via `raw_copy_file`, exposes package `sha256` digests (`wordx inspect --json`) with optimistic `--if-match <SHA256>` / MCP `if_match` concurrency checks, maintains a single rolling `*.backup_session.docx`, performs same-filesystem atomic writes, and clears macOS `com.apple.quarantine` attributes.
- **In-Place Editing, Tables, Lists, Notes, Hyperlinks & Batching (`wordx-review` / `wordx batch`)**:
  - `wordx edit replace-text | insert-after | insert-before | delete-para` (and `wordx read|search|edit replace-text --part header1|footer1|footnotes|endnotes`) with automatic style inheritance, inline `$latex$`/`*p*` markup, and safe `<w:ins>`/`<w:del>` Track Changes.
  - `wordx table list | read | set-cell | append-row | insert-row | delete-row | merge | split | widths | style | checkbox` preserving `<w:tcPr>` borders/widths, resolving `gridSpan` logical columns, merging/splitting rectangular cell spans (`gridSpan` + `vMerge`), adjusting column widths (`--widths ... [--percent]`), applying `--preset three-line` academic borders, and toggling Unicode or `<w14:checkbox>` SDTs.
  - `wordx list ls | add` inspects numbered/bulleted paragraphs (`word/numbering.xml`) and inserts multi-level bullet or decimal lists (`--items "Item|sub:2"`).
  - `wordx format inspect | text | para | page | preset | sections | page-break | landscape | page-num | styles | style-set | clear | toc` manages typography, section breaks, landscape sub-ranges, page numbering restarts, `<w:style>` definitions (`styles.xml`), direct-formatting cleanup, and TOC/LOT/LOF fields (`updateFields`).
  - `wordx comments list | add | resolve | strip` extracts paragraph anchors, inserts range-anchored comments and threaded replies across `comments.xml`, `commentsExtended.xml`, and `commentsIds.xml` (registering all three parts automatically), and resolves/reopens threads (`--id N [--reopen]`).
  - `wordx footnote list | add | delete [--endnote]` lists, creates from scratch (with standard OOXML separators and `[Content_Types].xml`/`.rels` wiring), and deletes footnotes or endnotes.
  - `wordx link list | add | check` manages external `<w:hyperlink r:id="...">` entries (`Hyperlink` style + `document.xml.rels`), and `wordx validate` verifies hyperlink integrity alongside `mc:Ignorable` and citations.
  - `wordx sanitize <file> [--inspect-only] [--anonymize-authors "Author"] [--strip-rsids]` inspects or strips identifying `core.xml`/`app.xml` metadata, anonymizes Track Changes/comment authors, and removes `w:rsid*` attributes.
  - `wordx batch --script ops.json` executes multi-step edits as a single validated atomic transaction.
  - `wordx review stats | list | accept | reject | accept-all` lists Track Changes entries (including threaded `parentId`), selectively accepts or rejects revisions by `--id` or `--author`, and cleans revisions/comments while catching orphan `<m:oMath>` hazards.
  - `wordx diff <old> <new> -o <out> [--author ...]` produces word-level Track Changes redlines via LCS paragraph alignment while keeping `<m:oMath>`, drawings, and citations strictly outside `<w:ins>`/`<w:del>`.
- **Pluggable Citation Guard & Engine (`wordx-cite`)**: Read-only local Zotero SQLite and `.bib` / `.ris` library search, injection, bibliography initialization, multi-citation editing, and preview sync (`wordx cite db-info | search | inject | bib-init | edit | sync-preview | unlink`, supporting live Zotero CSL fields, yellow placeholders, and EndNote CWYW temporary citations `{Author, Year #Rec}`, with 6-level custom-DB discovery across `--db`, `WORDX_ZOTERO_DB`, `ZOTERO_DATA_DIR`, `config.toml`, Zotero `profiles.ini` + `prefs.js`, and `~/Zotero`); protects Zotero (`ADDIN ZOTERO_ITEM CSL_CITATION`), EndNote (`ADDIN EN.CITE`), Mendeley (`CSL_CITATION` / `<w:sdt>`), and NoteExpress (`ADDIN NE.Ref`) fields; detects Zotero fields nested inside `<w:ins>`/`<w:del>` Track Changes (`ZOTERO_TRACK_HAZARD`); runs pre-write JSON/XML validation gates across parts; performs lossless `unlink` for journal submission.
- **DrawingML Figure Suite & Auto Cross-Ref Engine (`wordx figure` / `wordx table` / `wordx eq` / `wordx xref`)**:
  - `wordx figure list | replace | insert | renumber` parses PNG/JPEG/SVG dimensions natively (wiring `asvg:svgBlip` + fallback raster for SVG), allocates `<wp:docPr>` IDs collision-free across `document.xml` and headers/footers, wires `[Content_Types].xml`, `word/_rels/document.xml.rels`, `word/media/`, and in-place namespaced `<w:drawing>` blocks.
  - `wordx figure sync | reorder | link`, `wordx table sync | reorder | link`, `wordx eq sync | link`, and `wordx xref list | sync` provide Zotero-style automatic numbering across English (`Fig. 1`, `fig1`, `Fig.1a`, `Fig. S1`, `Fig. 1.2`, `Tab. 1`), Chinese (`图1`, `图1-2`, `图2-2`, `附图1`, `图S1`, `表1-2`, `式(1-2)`, `公式（2-2）`), bilingual (`图1-2` + `Fig. 1-2`), and custom-prefix (`--label Scheme`) captions & prose mentions (with per-chapter independent numbering, `--numbering auto|flat|chapter`, `--chapter 1`), flag dangling references, upgrade prose/captions to Word native bookmarks + `SEQ`/`REF \h` fields, and enable `<w:updateFields w:val="true"/>`.
- **LaTeX-subset ↔ OMML Math (`wordx-omml`)**: Compiles inline/display math into native Word `<m:oMath>` / `<m:oMathPara>` (`<m:f>` stacked fractions, `<m:d>` adaptive delimiters, Nature `<m:eqArr>` right-aligned `#(n)` equations) and rejects slash-degraded fractions.
- **Academic & Review Linter (`wordx-review`)**: Inspects comments, Track Changes, `xml:space="preserve"` run boundaries, dash conventions (`-` / `–` / `−`, no prose `—`), lowercase italic *p*-values, orphan math nodes, `styles.xml` + `document.xml` platform font drift (`FONT_PLATFORM_DRIFT`), and Zotero Track Changes hazards (`ZOTERO_TRACK_HAZARD`).
- **Cross-Platform Word Bridge & Export (`wordx-bridge` / `wordx export`)**: Coordinates with live Microsoft Word on macOS (AppleScript) and Windows (PowerShell COM) for safe save/close/reload (`--word-sync`), real rendered page/line lookups (`wordx locate --query ...` or `wordx locate --para p18`), PDF export (`wordx export pdf`), and PNG page rasterization (`wordx export pages --dpi 150`), with headless LibreOffice / `pdftoppm` fallback and quiet `Stdio::null()` child execution.
- **Sandboxed Stdio MCP Server & Reusable Skill (`wordx mcp` / `skills/wordx/SKILL.md`)**: Zero-dependency JSON-RPC 2.0 MCP server over stdio exposing 39 read/write tools confined to explicit `--allow-dir` roots, supporting `--read-only`, `--toolset <core|cite|xref|review|layout|all>`, `--untrusted-fence` (`<untrusted_docx_content>` prompt-injection isolation), and tolerant JSON `null` argument stripping.

## Quick Examples

```bash
wordx inspect paper.docx --json
wordx search paper.docx "Hadley"
wordx edit replace-text paper.docx --anchor "Hadley circulation" --old "old" --new "eddy \$u'v'\$ (*p* < 0.01)" --track
wordx table set-cell form.docx --table 0 --row 1 --col 1 --text "Mouse"
wordx table insert-row form.docx --table 0 --before-row 1 --cells "A|B|C"
wordx table delete-row form.docx --table 0 --row 2
wordx table style paper.docx --table 0 --preset three-line
wordx table sync paper.docx --scope main --track
wordx table reorder paper.docx --delete 2 --track
wordx table link paper.docx --scope main
wordx table merge paper.docx --table 0 --r1 0 --c1 0 --r2 0 --c2 1
wordx table split paper.docx --table 0 --row 0 --col 0
wordx table widths paper.docx --table 0 --widths 2500,4500 --percent
wordx list ls paper.docx --json
wordx list add paper.docx --kind bullet --after p10 --items "Top level|Nested:2"
wordx table checkbox form.docx --label "Online Purchase" --checked true
wordx eq sync paper.docx --track
wordx eq link paper.docx
wordx batch paper.docx --script ops.json -o paper_out.docx
wordx review list paper.docx --json
wordx review accept paper.docx --id 3 --author "Reviewer"
wordx review reject paper.docx --id 4
wordx review accept-all paper.docx --dry-run
wordx review accept-all paper.docx -o paper_clean.docx --strip-comments
wordx diff v1.docx v2.docx -o redline.docx --author "Editor"
wordx footnote add paper.docx --para p5 --after "dataset" --text "See Methods."
wordx footnote list paper.docx --json
wordx footnote delete paper.docx --id 1
wordx link add paper.docx --para p10 --target-text "supplementary repository" --url "https://example.org/data"
wordx link list paper.docx --json
wordx link check paper.docx
wordx sanitize paper.docx -o submit.docx --anonymize-authors "Author" --strip-rsids
wordx export pdf paper.docx -o paper.pdf
wordx export pages paper.docx --out-dir ./pages --dpi 150
wordx cite bib-init paper.docx --after "References"
wordx cite edit paper.docx --field f0 --append-keys NEWKEY1 --remove-keys OLDKEY
wordx cite sync-preview paper.docx --style-mode nature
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
wordx comments resolve paper.docx --id 1
wordx figure renumber paper.docx --from 2 --delta 1 --track
wordx figure reorder paper.docx --delete 4 --order 1,7,2,3,5,6,8,9,10 --track
wordx figure reorder thesis.docx --delete 1-2 --track
wordx figure sync supp.docx --scope supplementary --label Scheme --track
wordx figure sync paper.docx --scope extended_data --track
wordx figure link paper.docx --scope main
wordx xref list paper.docx --json
wordx xref sync paper.docx
wordx format inspect paper.docx --json
wordx format text paper.docx --all --font "Times New Roman" --east-asia "宋体" --size "小四" --color black
wordx format para paper.docx --range p20..p60 --line-spacing 2.0 --first-line 2ch --align justify
wordx format page paper.docx --paper a4 --margin 0.6in --line-numbers continuous
wordx format preset cover_letter.docx nature-cover-letter
wordx format sections paper.docx --json
wordx format page-break paper.docx --after p15
wordx format landscape paper.docx --range p20..p24
wordx format page-num paper.docx --section 1 --format decimal --restart 1 --title-pg true
wordx format styles paper.docx --json
wordx format style-set paper.docx --style-id Normal --font "Times New Roman" --size 12pt
wordx format clear paper.docx --range p10..p14
wordx format toc paper.docx --kind toc --after p1 --title "Contents"
wordx mcp --allow-dir ./manuscripts --toolset core,cite --untrusted-fence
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
