# WordX Citations, OMML Math & Validation Reference

Detailed citation workflows, OMML math coverage, validation diagnostics, and linter rules moved out of `SKILL.md` for on-demand lookup.

## Citations

### Zotero SQLite (Read-Only)
Opens `zotero.sqlite` read-only with a live WAL snapshot (falling back to `immutable=1` with a warning if `-wal` cannot be snapshotted):

- `wordx cite db-info [--list-libraries]` (reports `WAL Snapshot`)
- `wordx cite search "Author Year" [--library|--group <NAME|ID>] [--list-libraries]`
- `wordx cite inject ... --keys KEY1 [--library|--group <NAME|ID>]`
- `wordx cite edit ... --field f0 --append-keys KEY2 [--library|--group <NAME|ID>]` (`wordx_cite_edit`; preserves `http://zotero.org/groups/<groupID>/items/<KEY>` URIs)
- `wordx cite bib-init` (`wordx_cite_bib_init`)
- `wordx cite sync-preview [--style-mode gbt7714-numeric --with-bib --bilingual --author-case upper|title]` (`wordx_cite_sync_preview`; preserves multi-para `ZOTERO_BIBL` `<w:pPr>` + `snapToGrid`, 3+-author APA disambiguation, same-author cluster collapsing, and numeric `prefix`/`label`/`locator`/`suffix`)
- `wordx cite sync-itemdata paper.docx --from-json items.json [--detach-stale-uris] [--detach-uris KEY1,KEY2]` (`wordx_cite_sync_preview` `action: "sync_itemdata"` with `from_json` or inline `items_json`; BOM-aware surgical `<w:instrText>` `itemData` sync and stale live DB URI detaching)
- `wordx cite import ... [--split-cjk-names] [--auto-language] [--library|--group <NAME|ID>]` (`wordx_cite_sync_preview` `action: "import"`)
- `wordx cite audit [--library|--group <NAME|ID>] [--check-db-uri-drift]` (flags unsplit CJK creators, placeholder PDF titles, `ZOTERO_LANGUAGE_*` BCP-47 tags, `ZOTERO_MODIFIED_LOCK`, `ZOTERO_DB_URI_DRIFT`, and `ZOTERO_BIBL_*`/`REFERENCES_*` cross-check mismatches)

### EndNote, `.bib` / `.ris` & Relinking
- `wordx cite search "Author" --bib refs.ris`
- `wordx cite inject ... --bib refs.ris --keys 42 --mode endnote`
- `wordx cite relink ... [--db ... | --bib ...] [--library|--group ...] [--style nature] [--dry-run]` (`wordx_cite_edit` / `wordx_cite_sync_preview` `action: "relink"` conservatively converts `(Author, Year)` and `[1]` markers to live Zotero fields)
- `wordx cite validate | export-bib | repair [--unwrap-track-hazards] [--harden-bib-style]`
  - BibLaTeX/LaTeX unescape & `.bib` export with `duplicates_collapsed` and dedup `warnings` across `--json`/stdout/stderr.
  - Base64 `<w:fldData>` decode, unbalanced `EN.CITE` repair, safe `<w:ins>` Track Changes unwrapping, and modified-lock reporting.

### Journal Submission Unlink
- `wordx cite unlink clean.docx -o submit.docx [--json]` (`wordx_cite_unlink`)
- Strips citation fields, SDTs, `ZOTERO_BREF_*` bookmarks across body/footnotes/endnotes, and `ZOTERO_PREF_*` custom properties.
- `--json` reports `fields_unlinked`, `sdt_unlinked`, `bookmarks_unlinked`, `prefs_removed`, `dry_run`, `destination`, and `kinds`.

## OMML Math Subset & Byte-Span Barriers

- Byte-span patching guards `<w:sym>`, `<w:noBreakHyphen/>`, `<w:softHyphen/>`, `<w:hyperlink>`, and `<w:moveFrom>` barriers.
- Supported LaTeX-to-OMML constructs include `\substack`, `\boxed`, `\middle`, `\prescript`, `\mathsf`, `\limits`/`\nolimits`, `\displaystyle`, `\operatorname*`, `split`/`gather`/`smallmatrix`, nested `\mathrm`/`\mathbf`/`\boldsymbol`/`\mathit`, and single-`<m:eqArr>` `#(n)`.
- `<m:oMath>` is always kept outside `<w:ins>`/`<w:del>` wrappers during Track Changes edits.

## Validation & Linting Diagnostics

### `wordx validate` (`wordx_validate`)
- Well-formed XML (including UTF-8 and UTF-16 BOM parts) and intact `mc:Ignorable` namespaces.
- Structural invariants: `[STRUCT-TC-NO-P]` (`<w:tc>` trailing `<w:p>`), `[STRUCT-DELTEXT]` (`<w:t>`/`<w:delText>`), `[FLD-UNBALANCED]` (`<w:fldChar>` balance).
- Container & security checks: `[PKG-CASE-COLLISION]` ZIP entry collisions, `[MEDIA-MAGIC]` media signature verification, non-encrypted OLE2 (`EncryptedPackage` rejection), valid hyperlinks, valid citation payloads, and no Zotero Track Changes hazards.
- Benign `word/embeddings/oleObject*.bin` parts (`ole_embeddings`) pass (`exit 0`, `ok: true`) with an advisory warning; VBA/ActiveX (`word/vbaProject.bin`), dangerous relationship URIs, external templates, and tracking pixels fail (`exit 2`).

### `wordx lint` (`wordx_lint`)
- Profiles: `academic`, `nature`.
- Checks: dash rules (`-` / `–` / `−`, no prose `—`), spacing, OMML (`OMML002`), italic *p*-values, `FONT_MOJIBAKE`, `FIELD_UPDATE_ON_OPEN`, `FONT_PLATFORM_DRIFT`, `FMT_STRAY_OUTLINE_LVL`, `FMT_HIDDEN_ALL_CAPS`, `NUM_FONT_DESYNC`, `NUM_DUPLICATE_HEADING`, `CJK_LAYOUT_DRIFT`, `LAY_LINENUM_SUPPRESSED`, and Zotero Track Changes hazards.
