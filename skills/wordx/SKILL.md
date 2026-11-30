---
name: wordx
description: Surgical OOXML (.docx) workflow for inspecting, reading, editing with Track Changes, formatting typography/layout, managing Zotero/EndNote/Mendeley/NoteExpress citations, compiling OMML math, and embedding DrawingML figures without corrupting mc:Ignorable namespaces or existing dynamic fields.
---

# wordx Agent Skill

Use `wordx` (CLI or `wordx mcp` stdio server) whenever reading, editing, formatting, reviewing, validating, or preparing Microsoft Word (`.docx`) documents or academic manuscripts.

## Core Invariants

1. **Always inspect before mutating**: Run `wordx inspect <file> --json` (or `wordx_inspect`) first to check paragraph count, `mc:Ignorable` status, citation managers in use (`zotero`, `endnote`, `mendeley`, `noteexpress`), math count, and Track Changes stats.
2. **Preserve untouched XML & media**: Never unzip and re-serialize `word/document.xml` through a generic DOM parser; rely on `wordx` byte-span patching and pre-write gates.
3. **Never write to `zotero.sqlite`**: Search Zotero read-only (`wordx cite search`) or use `.bib` / `.ris` files (`--bib refs.bib`).
4. **Keep `<m:oMath>` outside `<w:ins>`/`<w:del>`**: `wordx edit` and `wordx batch` automatically split Track Changes wrappers around compiled math.

## Standard Workflow

1. **Reconnaissance**:
   - CLI: `wordx inspect paper.docx --json`, `wordx read paper.docx --range p0..p40 --view final` (use `--part header1|footer1|footnotes|endnotes` for non-body parts), `wordx search paper.docx "keyword"`, `wordx comments list paper.docx --json`, `wordx review list paper.docx --json`, `wordx footnote list paper.docx --json`, `wordx link list paper.docx --json`, `wordx xref list paper.docx --json`, `wordx sanitize paper.docx --inspect-only --json`
   - MCP: `wordx_inspect`, `wordx_read`, `wordx_search`, `wordx_comments_list`, `wordx_review_list`, `wordx_table_read`, `wordx_figure_list`, `wordx_format_inspect`, `wordx_xref_sync`, `wordx_footnote` (`action: "list"`), `wordx_link` (`action: "list" | "check"`), `wordx_sanitize` (`inspect_only: true`)
2. **Surgical Edits, Comments, Notes, Tables & Formatting**:
   - Stable locators: target paragraphs by index (`--para p18`), `w14:paraId` (`--para id:1A2B3C4D`), bookmark (`--para bm:SecMethods`), or `--anchor "unique text"`
   - Text edits (supports inline `**bold**`, `*italic*`, `^sup^`, `$latex$`, `--track`, `--part ...`): `wordx edit replace-text | insert-after | insert-before | delete-para`
   - Reviewer comments & resolution: `wordx comments add paper.docx --para p18 --target-text "phrase" --text "note" [--reply-to 1]` and `wordx comments resolve paper.docx --id 1 [--reopen]` (or `wordx_comments_add` / `wordx_comments_resolve`)
   - Selective review & redline diff: `wordx review accept | reject [--id ... | --author ...]`, `wordx review accept-all`, and `wordx diff old.docx new.docx -o redline.docx` (`wordx_review_accept`, `wordx_review_reject`, `wordx_diff`)
   - Footnotes & Endnotes: `wordx footnote add | list | delete [--endnote]` (`wordx_footnote`)
   - Hyperlinks: `wordx link add | list | check` (`wordx_link`)
   - Multi-step atomic transaction: `wordx batch paper.docx --script ops.json` (or `wordx_batch`)
   - Tables & checkboxes: `wordx table set-cell | append-row | insert-row | delete-row | style --preset three-line | sync | reorder | link | checkbox` (supports `gridSpan`, `<w14:checkbox>` SDTs, and Unicode checkboxes)
   - Typography & page layout: `wordx format text | para | page | preset` (supports Chinese sizes like `小四`/`五号`)
   - Figures, Equations & Auto Cross-Refs: `wordx figure replace | insert | renumber | sync | reorder | link`, `wordx table sync | reorder | link`, and `wordx eq sync | link` (`wordx_figure_edit`, `wordx_table_edit`, `wordx_eq_xref`, `wordx_xref_sync`); supports English (`Fig. 1`, `fig1`, `Fig. S1`, `Fig. 1.2`), Chinese (`图1`, `图1-2`, `附图1`, `表1-2`, `式(1-2)`), bilingual paired captions, `--delete 1-2` chapter-scoped renumbering (`--numbering auto|flat|chapter --chapter 1`), and custom `--label Scheme`
   - Privacy & Visual Export: `wordx sanitize paper.docx -o submit.docx [--anonymize-authors "Author"] [--strip-rsids]`, `wordx export pdf paper.docx -o paper.pdf`, and `wordx export pages paper.docx --out-dir ./pages --dpi 150`
3. **Citations**:
   - Zotero SQLite (read-only): `wordx cite db-info`, `wordx cite search "Author Year"`, `wordx cite inject ... --keys KEY1`
   - EndNote / `.bib` / `.ris`: `wordx cite search "Author" --bib refs.ris`, `wordx cite inject ... --bib refs.ris --keys 42 --mode endnote`
   - Journal submission: `wordx cite unlink clean.docx -o submit.docx`
4. **Mandatory Verification**:
   - Run `wordx validate <file> --json` (or `wordx_validate`) after every mutation to confirm well-formed XML, intact `mc:Ignorable` namespaces, valid hyperlinks, and valid citation payloads.
   - Run `wordx lint <file> --profile academic --json` (or `nature`) for dash, spacing, OMML, and *p*-value checks.
