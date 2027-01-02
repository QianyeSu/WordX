# WordX CLI Subcommands & Formatting Reference

Detailed CLI flags, locators, and formatting options moved out of `SKILL.md` for on-demand lookup.

## Reconnaissance & Reading

- `wordx inspect paper.docx --json`: Records package `sha256` for `--if-match` concurrency checks.
- `wordx read paper.docx [--para p10,p14|p20-p22|p20..p22|id:HEX|bm:NAME | --range p0..p40 | --section "Methods"] [--inline-tables] [--include-notes] [--include-comments] --view final`
  - Use `--part all|header1|footer1|footnotes|endnotes|comments` for unified multi-story or non-body reading.
  - `--para` is mutually exclusive with `--range`/`--section`.
- `wordx search paper.docx "keyword" [--section "Methods"] [--part all|header1|footer1|footnotes|endnotes|comments]`
- `wordx stats paper.docx [--section "Methods"] [--body-only] [--exclude-refs] [--exclude-captions] [--exclude-sections "Appendix,Acknowledgements"] --json`
- `wordx comments list paper.docx --json`
- `wordx review list paper.docx [--part <part>] --json`
- `wordx footnote list paper.docx --json`
- `wordx link list paper.docx --json`
- `wordx xref list paper.docx --json`
- `wordx format sections|styles|fonts paper.docx --json`
- `wordx list list|ls paper.docx --json`
- `wordx sanitize paper.docx --inspect-only --json`

## Editing, Comments, Reviews & Batching

- **Creation & Markdown Round-Trip**:
  - `wordx new paper.docx [--from-dotx template.dotx] [--from-md draft.md] [--clear-body]` (`wordx_new` with `from_dotx`, `from_md`/`md`, or both together) creates `.docx` files from templates and/or Markdown with YAML frontmatter -> `docProps/core.xml` (explicit `title`/`author` override frontmatter), native footnotes, callouts, GFM task lists, pipe-table alignments, Headings 1–6, and fenced code blocks (zero trailing blank paragraph when using `--from-md` or `--from-dotx --from-md --clear-body`).
  - `wordx edit append-md` supports the same rich Markdown features.
- **Safety, `--word-sync` & Rollback**:
  - Pass `--if-match <SHA256>` on any mutating CLI command (or `if_match` in MCP) to guard against external edits since inspection.
  - Pass global `--no-backup` on any CLI subcommand to disable creating/updating `*.backup_session.docx`.
  - `--word-sync` skips `Save()` when an open Word doc is unmodified and warns on legacy `compatibilityMode<=11`.
  - Roll back via `wordx undo paper.docx [--dry-run] [--if-match <SHA256>] [--word-sync] [--json]` (alias `restore-backup`), or over MCP via `wordx_meta` (`action: "restore_backup"`, `dry_run`, `if_match`, `word_sync`).
- **Paragraph Locators**:
  - Index (`--para p18`), `w14:paraId` (`--para id:1A2B3C4D`), bookmark (`--para bm:SecMethods`), `--anchor "unique text"`, comma lists (`--para p10,p13`), or inclusive ranges (`--range p1..p3` or `p1-p3`, open-ended `p10..` / `..p10`).
- **Text Edits**:
  - `wordx edit replace-text | insert-after [--preserve-heading-props] | insert-before [--preserve-heading-props] | delete-para | append-md`
  - Supports inline `**bold**`, `*italic*`, `^sup^`, `$latex$`, `--track`, and `--part ...`.
  - `insert-after` and `insert-before` default to body style even after Heading-styled paragraphs by stripping cloned heading `<w:pStyle>`, `<w:keepNext/>`, and `<w:outlineLvl>`; opt in with `--preserve-heading-props` (`preserve_heading_props: true`).
- **Reviewer Comments & Resolution**:
  - `wordx comments add paper.docx --para p18 --target-text "phrase" --text "note" [--reply-to 1]`
  - `wordx comments resolve paper.docx --id 1 [--reopen]`
  - Multi-part `wordx comments strip`
- **Selective Review & Redline Diff**:
  - `wordx review list | summary | accept | reject [--id ... | --author ...] [--part ...]`
  - `wordx review accept-all | reject-all [--part ...]` spans body, notes, headers, and footers and merges deleted paragraph breaks on accept.
  - `wordx diff old.docx new.docx -o redline.docx`
- **Footnotes, Endnotes & Hyperlinks**:
  - `wordx footnote add | list | delete [--endnote]`
  - `wordx link list | add | update | check`
- **Multi-Step Atomic Transaction**:
  - `wordx batch paper.docx --script ops.json` (prefer over shell `for` loops to save SSD writes; supports `format_text`, `format_para` with mutually exclusive `first_line`/`hanging`, `insert_after`/`insert_before` with `preserve_heading_props`, `table_props`, `append_md`, `meta_set`, `header_footer_set`).

## Tables, Lists, Typography & Layout

- **Tables & Lists**:
  - `wordx table set-cell | append-row | insert-row | delete-row [--track] | convert-to-text | merge | split | widths | props [--rows 1-6] [--cols 0,2-4] [--fit-text false] [--track --author ...] | style --preset three-line [--track --author ...] | sync | reorder | link | checkbox`
  - Supports tracked `<w:trPr>` row revisions and `<w:tblPrChange>`/`<w:trPrChange>`/`<w:tcPrChange>`/`<w:pPrChange>` table property revisions, reading-order unwrap, logical `grid_col` coordinates `[rXcY..cZ span=S]` + `[vMerge=...]` in `table read` matching `table set-cell --col`, and `<w14:checkbox>` SDTs.
  - `wordx list list|ls | add`; global `--json` is accepted on all subcommands including `read` and `table read` (and emits structured JSON errors on stderr).
- **Typography, Styles & Page Layout**:
  - `wordx format text [--caps true|false|clear] [--clear-char-spacing] [--sync-numbering] [--replace-font "FROM=TO"] [--track --author ...]`
  - `wordx format para [--first-line ... | --hanging ...] [--space-before 0pt] [--space-after 6pt] [--outline-level 0..9|body|clear] [--track --author ...]` (`--first-line` conflicts with `--hanging`; `--include-tables` applies to `--all`, while `--para`/`--range` already target table paragraphs)
  - `wordx format page [--track --author ...] | preset [--track --author ...] | sections | page-break | landscape | page-num | styles | style-set [--sync-numbering] | clear | clean-outline` (`--track`/`--author` or MCP `track`/`author` on `wordx_format_apply` emits opt-in `<w:rPrChange>`/`<w:pPrChange>`/`<w:sectPrChange>` property revisions and enables `<w:trackRevisions/>`)
  - `wordx format fonts [--clean-unused] [-o <OUT>] [--dry-run]` (prunes unreferenced `<w:font>` declarations and orphaned embeds)
  - `wordx format toc [--levels 1-3] [--label "Extended Data Fig."] [--populate|--no-populate] [--wrap-sdt] [--harden-styles] [--update-fields-on-open]` (pure-Rust cached TOC/TOF/LOT population, in-place refresh of existing `<w:sdt>` when `--after` is omitted (`refreshed_existing`), `<w:sdt>` wrapping, dot-leader tab stops)
  - `wordx format toc-styles [--latin-font ...] [--cjk-font ...] [--levels 1-3]` (scopes `TOC 1`–`TOC 9` hardening, e.g. `"1-3"` or `"2-4"`)
  - `wordx format bib-style [--latin-font ...] [--cjk-font ...] [--hanging-indent ...] [--size 7.5pt|六号] [--keep-next-bilingual]` (`Bibliography`/`Zotero Bibliography` hanging-indent + font-size + `<w:keepNext/>` bilingual pair hardening)
  - Supports Chinese sizes (`小四`/`五号`/`六号`), `word/numbering.xml` font sync, landscape sub-ranges, and stray `<w:outlineLvl>` cleanup.
  - `wordx_format_apply` supports `replace_font`, `clean_unused_fonts`, `toc`, `toc_styles`, `harden_bib_style`, and `clean_outline`.

## Figures, Cross-Refs, Sanitization & Export

- **Figures & Auto Cross-Refs**:
  - `wordx figure replace | insert | props [--index|--rid|--caption] [--descr] [--title] [--width-cm|--width-pt|--width-in|--height-cm|--scale] [--allow-overflow] [--wrap] [--align] | audit [--fix-overflow] | renumber | sync | reorder | link`
  - PNG/JPEG/SVG with `asvg:svgBlip` + fallback raster; `audit` checks `FIGURE_MISSING_ALT_TEXT` & `FIGURE_MARGIN_OVERFLOW` with optional `--fix-overflow` (`wordx_figure_edit` actions `props` & `fix_overflow`).
  - `wordx table sync | reorder | link`, `wordx eq sync | link`, `wordx xref sync [--update-fields-on-open]`, and `wordx sync-fields [--update-fields-on-open]`.
  - Quiet-open cached-field sync is default (no forced open-time update prompt unless `--update-fields-on-open` / `update_fields_on_open: true`).
  - Supports English (`Fig. 1`, `fig1`, `Fig. S1`, `Fig. 1.2`), Chinese (`图1`, `图1-2`, `附图1`, `表1-2`, `式(1-2)`), bilingual paired captions, `--delete 1-2` chapter-scoped renumbering (`--numbering auto|flat|chapter --chapter 1`), and custom `--label Scheme`.
- **Privacy & Visual Export**:
  - `wordx sanitize paper.docx -o submit.docx [--anonymize-authors "Author"] [--strip-rsids] [--clear-update-fields]` (`wordx_sanitize { clear_update_fields: true }` strips `<w:updateFields>` in `word/settings.xml` and `w:dirty` across body, headers, footers, footnotes, and endnotes).
  - `wordx export pdf paper.docx -o paper.pdf`
  - `wordx export pages paper.docx --out-dir ./pages --dpi 150`
  - `wordx export md paper.docx [--section "Methods"] [--include-comments] [--extract-media ./media] -o paper.md` (`wordx_export` streams media to disk).
- **Document Protection**:
  - `wordx protect get|set|clear paper.docx [--mode read-only|comments|tracked-changes|forms] [--password ...] [--current-password ...] [--formatting] [--force] [-o <OUT>] [--dry-run] [--if-match <SHA256>] [--word-sync] [--json]` (`wordx_meta` actions `protect_get`, `protect_set`, `protect_clear`).
- **MCP `--read-only` Rules**:
  - Permits `wordx_sanitize { inspect_only: true }`, `wordx_xref_sync { action: "list" }`, `wordx_meta { action: "get" | "protect_get" }`, and `wordx_meta { action: "restore_backup", dry_run: true }` while blocking mutating calls.
