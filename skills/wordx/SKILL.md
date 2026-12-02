---
name: wordx
description: Surgical OOXML (.docx) workflow for inspecting, reading, editing with Track Changes, formatting typography/layout, managing Zotero/EndNote/Mendeley/NoteExpress citations, compiling OMML math, and embedding DrawingML figures without corrupting mc:Ignorable namespaces or existing dynamic fields.
---

# wordx Agent Skill

Use `wordx` (CLI or `wordx mcp` stdio server) whenever reading, editing, formatting, reviewing, validating, or preparing Microsoft Word (`.docx`) documents or academic manuscripts.

## Core Invariants

1. **Always inspect before mutating**: Run `wordx inspect <file> --json` (or `wordx_inspect`) first to check paragraph count, `mc:Ignorable` status, citation managers in use (`zotero`, `endnote`, `mendeley`, `noteexpress`), math count, and Track Changes stats.
2. **Preserve untouched XML & media**: Never unzip and re-serialize `word/document.xml` through a generic DOM parser; rely on `wordx` byte-span patching (guards `<w:sym>`/hyphen/hyperlink/`moveFrom` barriers), normalized ZIP deduplication on save, and pre-write gates.
3. **Never write to `zotero.sqlite`**: Search Zotero read-only (`wordx cite search`) or use `.bib` / `.ris` files (`--bib refs.bib`).
4. **Keep `<m:oMath>` outside `<w:ins>`/`<w:del>`**: `wordx edit` and `wordx batch` automatically split Track Changes wrappers around compiled math (`\substack`, `\boxed`, `\middle`, `\prescript`, `\mathsf`, `\limits`/`\nolimits`, `\displaystyle`, `\operatorname*`, `split`/`gather`/`smallmatrix`, nested `\mathrm`/`\mathbf`/`\boldsymbol`/`\mathit`, single-`<m:eqArr>` `#(n)`).

## Standard Workflow

1. **Reconnaissance**:
   - CLI: `wordx inspect paper.docx --json` (records package `sha256` for `--if-match` concurrency checks), `wordx read paper.docx --range p0..p40 --view final` (use `--part header1|footer1|footnotes|endnotes` for non-body parts), `wordx search paper.docx "keyword" [--part all|header1|footer1|footnotes|endnotes|comments]`, `wordx comments list paper.docx --json`, `wordx review list paper.docx [--part <part>] --json`, `wordx footnote list paper.docx --json`, `wordx link list paper.docx --json`, `wordx xref list paper.docx --json`, `wordx format sections|styles paper.docx --json`, `wordx list ls paper.docx --json`, `wordx sanitize paper.docx --inspect-only --json`
   - MCP: `wordx_inspect`, `wordx_read`, `wordx_search` (supports `part: "all"`), `wordx_comments_list`, `wordx_review_list`, `wordx_table_read`, `wordx_figure_list`, `wordx_format_inspect` (`action: "inspect" | "sections" | "styles"`), `wordx_list` (`action: "ls"`), `wordx_xref_sync`, `wordx_footnote` (`action: "list"`), `wordx_link` (`action: "list" | "check"`), `wordx_sanitize` (`inspect_only: true`); `--read-only` permits `wordx_sanitize { inspect_only: true }` and `wordx_xref_sync { action: "list" }` while blocking mutating calls; add `--toolset <core|cite|xref|review|layout|all>` and `--untrusted-fence` for external `.docx` inputs
2. **Surgical Edits, Comments, Notes, Tables & Formatting**:
   - Optimistic concurrency & rollback: pass `--if-match <SHA256>` on any mutating CLI command (or `if_match` in MCP) to guard against external edits since inspection, and use `wordx undo paper.docx [--dry-run] [--if-match <SHA256>] [--word-sync] [--json]` (alias `restore-backup`) to restore from `*.backup_session.docx`
   - Stable locators: target paragraphs by index (`--para p18`), `w14:paraId` (`--para id:1A2B3C4D`), bookmark (`--para bm:SecMethods`), or `--anchor "unique text"`
   - Text edits (supports inline `**bold**`, `*italic*`, `^sup^`, `$latex$`, `--track`, `--part ...`): `wordx edit replace-text | insert-after | insert-before | delete-para`
   - Reviewer comments & resolution: `wordx comments add paper.docx --para p18 --target-text "phrase" --text "note" [--reply-to 1]`, `wordx comments resolve paper.docx --id 1 [--reopen]`, and multi-part `wordx comments strip` (`wordx_comments_add` / `wordx_comments_resolve`)
   - Selective review & redline diff: `wordx review list | summary | accept | reject [--id ... | --author ...] [--part ...]`, `wordx review accept-all | reject-all [--part ...]` (spans body, notes, headers, footers and merges deleted paragraph breaks on accept), and `wordx diff old.docx new.docx -o redline.docx` (`wordx_review_accept`, `wordx_review_reject`, `wordx_diff`)
   - Footnotes & Endnotes: `wordx footnote add | list | delete [--endnote]` (`wordx_footnote`)
   - Hyperlinks: `wordx link list | add | update | check` (`wordx_link`)
   - Multi-step atomic transaction: `wordx batch paper.docx --script ops.json` (or `wordx_batch`; includes `append_md`, `meta_set`, `header_footer_set`)
   - Tables, lists & checkboxes: `wordx table set-cell | append-row | insert-row | delete-row [--track] | convert-to-text | merge | split | widths | style --preset three-line | sync | reorder | link | checkbox` (tracked `<w:trPr>` row revisions, reading-order unwrap, `gridSpan`, `vMerge`, `<w14:checkbox>` SDTs) and `wordx list ls | add` (`wordx_list`)
   - Typography, styles & page layout: `wordx format text [--caps true|false|clear] [--sync-numbering] | para [--outline-level 0..9|body|clear] | page | preset | sections | page-break | landscape | page-num | styles | style-set [--sync-numbering] | clear | toc` (`wordx_format_apply`; Chinese sizes `小四`/`五号`, `word/numbering.xml` font sync, landscape sub-ranges, TOC fields)
   - Figures, Equations & Auto Cross-Refs: `wordx figure replace | insert | renumber | sync | reorder | link` (PNG/JPEG/SVG with `asvg:svgBlip` + fallback raster), `wordx table sync | reorder | link`, and `wordx eq sync | link` (`wordx_figure_edit`, `wordx_table_edit`, `wordx_eq_xref`, `wordx_xref_sync`); supports English (`Fig. 1`, `fig1`, `Fig. S1`, `Fig. 1.2`), Chinese (`图1`, `图1-2`, `附图1`, `表1-2`, `式(1-2)`), bilingual paired captions, `--delete 1-2` chapter-scoped renumbering (`--numbering auto|flat|chapter --chapter 1`), and custom `--label Scheme`
   - Privacy & Visual Export: `wordx sanitize paper.docx -o submit.docx [--anonymize-authors "Author"] [--strip-rsids]`, `wordx export pdf paper.docx -o paper.pdf`, and `wordx export pages paper.docx --out-dir ./pages --dpi 150`
3. **Citations**:
   - Zotero SQLite (read-only): `wordx cite db-info`, `wordx cite search "Author Year"`, `wordx cite inject ... --keys KEY1`, `wordx cite edit ... --field f0 --append-keys KEY2` (`wordx_cite_edit`), `wordx cite bib-init` (`wordx_cite_bib_init`), `wordx cite sync-preview [--style-mode gbt7714 --bilingual]` (`wordx_cite_sync_preview`; preserves multi-para `ZOTERO_BIBL` `<w:pPr>` + `snapToGrid`, 3+-author APA disambiguation, same-author cluster collapsing, and numeric `prefix`/`label`/`locator`/`suffix`), `wordx cite import ... --split-cjk-names`, `wordx cite audit` (flags unsplit CJK creators & placeholder PDF titles)
   - EndNote / `.bib` / `.ris`: `wordx cite search "Author" --bib refs.ris`, `wordx cite inject ... --bib refs.ris --keys 42 --mode endnote`, `wordx cite validate | export-bib | repair` (Base64 `<w:fldData>` decode & unbalanced `EN.CITE` repair)
   - Journal submission: `wordx cite unlink clean.docx -o submit.docx`
4. **Mandatory Verification**:
   - Run `wordx validate <file> --json` (or `wordx_validate`) after every mutation to confirm well-formed XML (incl. UTF-8/UTF-16 BOM parts), intact `mc:Ignorable` namespaces, valid hyperlinks, valid citation payloads, and no Zotero Track Changes hazards.
   - Run `wordx lint <file> --profile academic --json` (or `nature`) for dash, spacing, OMML, *p*-value, `FONT_PLATFORM_DRIFT`, `FMT_STRAY_OUTLINE_LVL`, `FMT_HIDDEN_ALL_CAPS`, `NUM_FONT_DESYNC`, `NUM_DUPLICATE_HEADING`, `CJK_LAYOUT_DRIFT`, `LAY_LINENUM_SUPPRESSED`, and Zotero Track Changes checks.
