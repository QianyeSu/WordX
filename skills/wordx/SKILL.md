---
name: wordx
description: Surgical OOXML (.docx) workflow for inspecting, reading, editing with Track Changes, formatting typography/layout, managing Zotero/EndNote/Mendeley/NoteExpress citations, compiling OMML math, and embedding DrawingML figures without corrupting mc:Ignorable namespaces or existing dynamic fields.
---

# wordx Agent Skill

Use `wordx` (CLI or `wordx mcp` stdio server) for reading, editing, formatting, reviewing, validating, or preparing Microsoft Word (`.docx`) documents and academic manuscripts.

## Core Invariants

1. **Always inspect before mutating**: Run `wordx inspect <file> --json` or `wordx_inspect` first to check `sha256`, `mc:Ignorable`, citation managers, math, and revisions.
2. **Preserve untouched XML & media**: Never re-serialize `word/document.xml` through a DOM parser; rely on `wordx` byte-span patching, ZIP raw-copy passthrough, and pre-write gates.
3. **Never write to `zotero.sqlite`**: Query Zotero read-only (`wordx cite search` / `wordx_cite_search`) or use `.bib` / `.ris` files.
4. **Keep `<m:oMath>` outside `<w:ins>`/`<w:del>`**: `wordx edit` and `wordx batch` automatically split Track Changes wrappers around compiled math.

## Standard Workflow

### 1. Reconnaissance
- Inspect structure and `sha256`: `wordx inspect paper.docx --json` (`wordx_inspect`, `action: "inspect" | "list_documents"`) and `wordx outline paper.docx` (`wordx_outline`).
- Read targeted slices: `wordx read paper.docx --para p10,p14` or `--range p0..p40` or `--section "Methods"` (`wordx_read`; use `part: "all"` for headers, footers, notes, and comments).
- Search and count: `wordx search paper.docx "term"` (`wordx_search`) and `wordx stats paper.docx --json` (`wordx_stats`).
- Pass global `--json` on any CLI subcommand (including `read` and `table read`) for machine-readable output and structured JSON errors on stderr.
- Configure MCP via `wordx setup` or sandbox flags: `--allow-dir`, `--allow-read-dir`, `--allow-write-dir`, `--read-only`, `--no-overwrite`, `--author`, `--toolset`, `--untrusted-fence`.

### 2. Routine Edits, Formatting & Batching
- Target paragraphs stably by index (`p18`), `w14:paraId` (`id:1A2B3C4D`), bookmark (`bm:SecMethods`), `--anchor`, comma lists, or inclusive ranges (`p1..p3`).
- Edit text with inline `**bold**`, `*italic*`, `^sup^`, `$latex$`, and Track Changes (`--track` / `track: true`) via `wordx edit` or the `wordx_edit_*` MCP tools.
- Combine multi-step edits into one atomic transaction with `wordx batch paper.docx --script ops.json` or `wordx_batch`.
- Create or append rich Markdown (YAML frontmatter, tables, callouts, footnotes, code blocks) via `wordx new [--from-dotx] [--from-md] [--clear-body]` / `wordx_new` or `wordx edit append-md`.
- Keep quiet-open field sync as default (`wordx sync-fields` / `wordx_xref_sync`); pass `--update-fields-on-open` only when Word should prompt on open.

### 3. Concurrency Guards & Rollback
- Pass `--if-match <SHA256>` (CLI) or `if_match` (MCP) on any mutation to prevent overwriting concurrent external edits.
- Every live save updates a single rolling `*.backup_session.docx` (bypass with global CLI `--no-backup`).
- **CLI rollback**: `wordx undo paper.docx [--dry-run] [--if-match <SHA256>] [--word-sync] [--json]` (alias `restore-backup`).
- **MCP rollback (preview)**: Call `wordx_meta` (`action: "restore_backup"`, `dry_run: true`) to inspect `backup_sha256` and target digests (allowed under `--read-only`).
- **MCP rollback (execute)**: Call `wordx_meta` (`action: "restore_backup"`, `if_match`, `word_sync`) to restore atomically and invalidate cached document state.

### 4. Mandatory Verification
- Run `wordx validate <file> --json` or `wordx_validate` after every mutation to verify XML well-formedness, `mc:Ignorable`, structural invariants, media headers, and citation payloads.
- Run `wordx lint <file> --profile academic --json` or `wordx_lint` (also supports `nature`) to check typography, OMML math, fonts, outlines, and citation hazards.

## MCP Tool Index (50 Tools by `--toolset`)

### `core` (22 tools)
- `wordx_new`: Create a clean `.docx` from blank/preset, `.dotx` template, Markdown (`from_md` / `md`), or `.dotx` + Markdown (`clear_body`).
- `wordx_inspect`: Inspect document metadata, `sha256`, `mc:Ignorable`, citations, math, revisions (`inspect`), or list sandboxed `.docx` files (`list_documents`).
- `wordx_outline`: Extract heading hierarchy and section structure.
- `wordx_stats`: Compute word, character, and paragraph counts with section/reference/caption filters.
- `wordx_read`: Read paragraphs by `para`, `range`, `section`, or `part` (`all`, headers, footers, notes, comments) in `final`, `original`, or `markup` view.
- `wordx_search`: Search text across body, headers, footers, footnotes, endnotes, and comments.
- `wordx_validate`: Validate OOXML well-formedness, `mc:Ignorable`, structural invariants, ZIP hygiene, media magic, and citations.
- `wordx_lint`: Lint academic/journal typography, dashes, *p*-values, OMML math, fonts, numbering, and layout.
- `wordx_table_read`: List or read tables with logical `grid_col` coordinates and merge metadata.
- `wordx_math_render`: List, render, replace, delete, or insert numbered OMML equations from LaTeX.
- `wordx_edit_replace_text`: Surgically replace text (or inspect/fill templates) with optional Track Changes.
- `wordx_edit_insert_paragraph`: Insert paragraphs before/after a locator, split paragraphs, or append Markdown.
- `wordx_edit_delete_paragraph`: Delete paragraphs cleanly or with Track Changes.
- `wordx_table_edit`: Mutate table cells, rows, merges, splits, widths, styles, checkboxes, cross-refs, or convert to text.
- `wordx_batch`: Execute multi-step mutations atomically in a single save.
- `wordx_merge`: Merge multiple `.docx` files or split a document by heading/range.
- `wordx_export`: Export to PDF, rendered page images (`pages`), or Markdown (`md`, with optional media extraction).
- `wordx_list`: Inspect (`ls`), add, or restart numbered and bulleted lists (`word/numbering.xml`).
- `wordx_sdt`: List, inspect (`get`), or update Structured Document Tags (`<w:sdt>`).
- `wordx_bookmark`: List, add, or delete `<w:bookmarkStart>`/`<w:bookmarkEnd>` anchors.
- `wordx_meta`: Manage `docProps` (`get`/`set`), `style_import`, editing protection (`protect_get`/`protect_set`/`protect_clear`), or backup rollback (`restore_backup`).
- `wordx_chart`: List, inspect, or update DrawingML chart data and embedded `.xlsx` sheets.

### `cite` (9 tools)
- `wordx_cite_list`: List embedded citations (Zotero, EndNote, Mendeley, NoteExpress) or export `.bib`.
- `wordx_cite_db_info`: Inspect read-only Zotero SQLite connection, WAL snapshot status, and available libraries.
- `wordx_cite_search`: Search Zotero SQLite, Better BibTeX, `.bib`, or `.ris` libraries.
- `wordx_cite_audit`: Audit citation health, CJK creators, BCP-47 languages, DB URI drift, and bibliography mismatches.
- `wordx_cite_inject`: Insert live Zotero/EndNote citations into paragraphs.
- `wordx_cite_unlink`: Unlink citations, SDTs, `ZOTERO_BREF_*` bookmarks, and `ZOTERO_PREF_*` properties for journal submission.
- `wordx_cite_bib_init`: Initialize a live `ZOTERO_BIBL` bibliography block.
- `wordx_cite_edit`: Edit, append, merge, remove, relink, repair, unformat, or upgrade citations.
- `wordx_cite_sync_preview`: Sync previews, `itemData`, CSL styles, preferences, imports, relinking, and repairs.

### `xref` (5 tools)
- `wordx_figure_list`: List figures and optionally audit missing alt text or margin overflow (`audit: true`).
- `wordx_figure_edit`: Insert, replace, resize/update props, fix overflow, renumber, sync, reorder, or link figures.
- `wordx_xref_sync`: List or sync cross-references (`SEQ`/`REF`/`PAGEREF`) and cached fields across documents.
- `wordx_eq_xref`: Sync/link equation cross-references, sync frontmatter, or run full cached-field sync (`sync_fields`).
- `wordx_link`: List, check, add, or update hyperlinks across document parts.

### `review` (11 tools)
- `wordx_comments_list`: List reviewer comments and thread replies.
- `wordx_comments_add`: Add anchored reviewer comments or thread replies.
- `wordx_comments_resolve`: Resolve or reopen comment threads.
- `wordx_comments_delete`: Delete individual comments or strip comments across parts.
- `wordx_review_list`: List Track Changes revisions or produce a revision summary.
- `wordx_review_accept`: Accept selected revisions (or export a clean copy).
- `wordx_review_reject`: Reject selected revisions.
- `wordx_review_accept_all`: Accept or reject all revisions across body, notes, headers, and footers.
- `wordx_diff`: Generate a redline `.docx` diff between two document versions.
- `wordx_footnote`: List, add, delete, convert, or configure footnotes and endnotes.
- `wordx_sanitize`: Inspect (`inspect_only: true`) or strip metadata, authors, RSIDs, and `updateFields`/`w:dirty` flags.

### `layout` (3 tools)
- `wordx_format_inspect`: Inspect formatting, sections, styles, or fonts.
- `wordx_format_apply`: Apply text/paragraph/page/preset/style/TOC/bibliography/font/outline/compat formatting.
- `wordx_header_footer`: List, set, or unlink headers and footers (including odd/even and page numbers).

## Detailed References

Open these only when you need full CLI flag matrices, citation options, or OOXML/lint rule details:

- [CLI Subcommands & Formatting Reference](references/cli-reference.md)
- [Citations, OMML Math & Validation Reference](references/citations-and-ooxml.md)
