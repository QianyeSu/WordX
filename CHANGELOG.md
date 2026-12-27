# Changelog

All notable changes to WordX are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.0] - 2026-12-27

### Added
- Support `--part all` across `wordx read` and MCP `wordx_read` for unified multi-story reading across `document.xml`, headers, footers, footnotes, endnotes, and comments with per-item `part` tags ([#413](https://github.com/QianyeSu/WordX/issues/413), [#419](https://github.com/QianyeSu/WordX/pull/419)).
- Add split MCP sandbox directory flags (`--allow-read-dir`, `--allow-write-dir`) and session default `--author` to `wordx mcp` ([#414](https://github.com/QianyeSu/WordX/issues/414), [#416](https://github.com/QianyeSu/WordX/pull/416)).
- Add structural invariants (`[STRUCT-TC-NO-P]` trailing table-cell `<w:p>`, `[STRUCT-DELTEXT]` `<w:t>`/`<w:delText>` placement, `[FLD-UNBALANCED]` `<w:fldChar>` depth), `[PKG-CASE-COLLISION]` case-colliding ZIP entry checks, `[MEDIA-MAGIC]` media signature verification, and OLE2 `EncryptedPackage` detection to `wordx validate` and `wordx-pkg` ([#412](https://github.com/QianyeSu/WordX/issues/412), [#417](https://github.com/QianyeSu/WordX/pull/417)).

### Security
- Block remote CSL SSRF redirects/private targets, enforce `--no-overwrite` policy in MCP tools, and sandbox dependent-parent style resolution ([#390](https://github.com/QianyeSu/WordX/issues/390), [#403](https://github.com/QianyeSu/WordX/pull/403)).
- Escape ASCII C0/C1/DEL control characters, line/paragraph separators, Unicode Bidi controls, and Unicode tag characters in human-readable CLI output ([#415](https://github.com/QianyeSu/WordX/issues/415), [#418](https://github.com/QianyeSu/WordX/pull/418)).
- Harden `sanitize`, `%23` hyperlink target resolution, `outlineLvl=9`, and Markdown security/XML handling ([#430](https://github.com/QianyeSu/WordX/issues/430), [#450](https://github.com/QianyeSu/WordX/pull/450)).

### Changed
- Promote `--no-backup` to a global `Cli` flag accepted across all subcommands ([#399](https://github.com/QianyeSu/WordX/issues/399), [#408](https://github.com/QianyeSu/WordX/pull/408)).
- Enforce workspace safety lints (`unsafe_op_in_unsafe_fn`, `undocumented_unsafe_blocks`), Clippy Tier 1/2 across OS targets, and CI guardrails ([#388](https://github.com/QianyeSu/WordX/issues/388), [#389](https://github.com/QianyeSu/WordX/pull/389)).

### Fixed
- Resolve `validate`, `read --part all`, terminal escaping, `--dry-run --diff`, `--if-match`, style import no-op, cross-part figure replace, and CLI wrapper edge cases ([#438](https://github.com/QianyeSu/WordX/issues/438), [#457](https://github.com/QianyeSu/WordX/pull/457)).
- Fix schema element ordering, revision guards, `toc-styles` level bounds, and metadata/`--dry-run` handling in `wordx-review` ([#435](https://github.com/QianyeSu/WordX/issues/435), [#456](https://github.com/QianyeSu/WordX/pull/456)).
- Resolve MCP sandbox lexical path checks, untrusted fence escaping, tool schema mismatches, `read --part all` cache reuse, and tool dispatch bugs ([#437](https://github.com/QianyeSu/WordX/issues/437), [#455](https://github.com/QianyeSu/WordX/pull/455)).
- Fix `xref`, `split`, and `merge` edge cases including textbox drawing/field re-anchoring, multi-section links, and numbering `rStyle` handling ([#434](https://github.com/QianyeSu/WordX/issues/434), [#454](https://github.com/QianyeSu/WordX/pull/454)).
- Fix `layout` (`landscape` `sectPr` reuse), `edit`, `edit_split`, `track`, `rich`, `textbox`, and `diff` edge cases ([#432](https://github.com/QianyeSu/WordX/issues/432), [#453](https://github.com/QianyeSu/WordX/pull/453)).
- Fix XML integrity and edge-case bugs across `table_edit`, `sdt` (checkbox targeting and structural SDT guards), `template`, `chart` (sheet unquoting), and `figure` ([#452](https://github.com/QianyeSu/WordX/pull/452)).
- Harden Track Changes accept/reject span coalescing, property change handling, attribute unescaping, comments, `merge_feedback`, notes, and bookmarks ([#431](https://github.com/QianyeSu/WordX/issues/431), [#451](https://github.com/QianyeSu/WordX/pull/451)).
- Harden `wordx-bridge` XML stripping, child-tree timeouts, lock-file rules, and Word document locate/cleanup behavior ([#449](https://github.com/QianyeSu/WordX/pull/449)).
- Harden BibTeX/RIS parsers, `docProps/custom.xml` (`xmlns:vt`), Word bibliography sources, CSL engine/styles, and Zotero DB/import ([#429](https://github.com/QianyeSu/WordX/issues/429), [#448](https://github.com/QianyeSu/WordX/pull/448)).
- Harden citation `unlink`, `repair` (`moveFrom`/`moveTo` guards), `upgrade`, `itemdata_sync`, and EndNote revision guards ([#427](https://github.com/QianyeSu/WordX/issues/427), [#447](https://github.com/QianyeSu/WordX/pull/447)).
- Harden Mendeley SDT parsing, revision/textbox XML scoping, `ADDIN` keyword boundaries, and finding attribution ([#428](https://github.com/QianyeSu/WordX/issues/428), [#446](https://github.com/QianyeSu/WordX/pull/446)).
- Isolate revision/fallback scopes in `bib_sync`, fix textbox cleanup, preserve markers, guard explicit merges, and use Unicode uppercase ([#426](https://github.com/QianyeSu/WordX/issues/426), [#445](https://github.com/QianyeSu/WordX/pull/445)).
- Isolate nested runs/fields/textboxes, decode XML entities/CDATA/UTF-16, scope `fldData`, and align streaming index parity in `wordx-span` ([#444](https://github.com/QianyeSu/WordX/pull/444)).
- Resolve table, style, settings, patch, ignorable `xmlns:dirty`/empty `xmlns`, and run bugs in `wordx-span` ([#424](https://github.com/QianyeSu/WordX/issues/424), [#443](https://github.com/QianyeSu/WordX/pull/443)).
- Isolate container `ins_wrapper`, add SDT/field/inline barriers, and fix single-run `fldChar`, CDATA, entity, and UTF-8 boundary handling in `wordx-span` ([#442](https://github.com/QianyeSu/WordX/pull/442)).
- Harden ZIP directory/SFX/ZIP64/`0x7075`/OLE2 CFB parsing and atomic backup ordering in `wordx-pkg` ([#420](https://github.com/QianyeSu/WordX/issues/420), [#439](https://github.com/QianyeSu/WordX/pull/439)).
- Harden scaffold XML, numeric character reference decoding, and template element ordering in `wordx-pkg` ([#440](https://github.com/QianyeSu/WordX/pull/440)).
- Fix OMML n-ary bracket depth, prime/scripted bases, `ST_OnOff` flags, and empty `matrix`/`eqArr` handling ([#425](https://github.com/QianyeSu/WordX/issues/425), [#441](https://github.com/QianyeSu/WordX/pull/441)).
- Subtract `w:gutter`, report `eastAsia`/`cs` fonts, guard `*PrChange`, and preserve math/figure elements in `--diff` ([#398](https://github.com/QianyeSu/WordX/issues/398), [#411](https://github.com/QianyeSu/WordX/pull/411)).
- Use depth-aware body-end `sectPr` lookup across `wordx-span`, `wordx-pkg`, `wordx-review`, and CLI ([#394](https://github.com/QianyeSu/WordX/issues/394), [#410](https://github.com/QianyeSu/WordX/pull/410)).
- Fix `CT_PPr`/`CT_RPr` child ordering and depth-aware `rPr`/anchor preservation ([#397](https://github.com/QianyeSu/WordX/issues/397), [#409](https://github.com/QianyeSu/WordX/pull/409)).
- Guard `delete-para` and strip cloned `sectPr`/`pPrChange` from copied `pPr` elements ([#392](https://github.com/QianyeSu/WordX/issues/392), [#407](https://github.com/QianyeSu/WordX/pull/407)).
- Fix paired markers, `pPr` tab parity, and XML-aware `snapToGrid`/`rPr` patching ([#400](https://github.com/QianyeSu/WordX/issues/400), [#406](https://github.com/QianyeSu/WordX/pull/406)).
- Merge `pPr`/`rPr` in place, fix `CT_Style` child rank, and track paired `w:pStyle` ([#405](https://github.com/QianyeSu/WordX/pull/405)).
- Collapse Word Find range/selection to start and scope `locate` queries on desktop bridges ([#396](https://github.com/QianyeSu/WordX/issues/396), [#404](https://github.com/QianyeSu/WordX/pull/404)).
- Handle nested `<w:ins>` stacks and `*PrChange`/`mc:Fallback` guards in `wordx-span` and `wordx-review` ([#395](https://github.com/QianyeSu/WordX/issues/395), [#402](https://github.com/QianyeSu/WordX/pull/402)).
- Merge note relationships, prescan bookmarks, reassemble split fields, and scan note/header-footer usage in `merge` ([#391](https://github.com/QianyeSu/WordX/issues/391), [#401](https://github.com/QianyeSu/WordX/pull/401)).

## [0.1.9] - 2026-12-17

### Added
- Support inspecting and toggling `<w:evenAndOddHeaders/>`, configuring section `<w:gutter>`, and toggling `<w:mirrorMargins/>` across `wordx-span`, `wordx-review`, CLI (`format page`, `format page-num`, `header-footer set`, `format sections`, `format inspect`), and MCP tools while preserving 50 MCP tools ([#353](https://github.com/QianyeSu/WordX/issues/353), [#386](https://github.com/QianyeSu/WordX/pull/386)).
- Warn on and preserve inline `<w:vertAlign>` superscript/subscript spans during `replace-text` across CLI and MCP batch workflows ([#346](https://github.com/QianyeSu/WordX/issues/346), [#382](https://github.com/QianyeSu/WordX/pull/382)).
- Add lightweight architectural CI guardrails (`tools/check_ci_guardrails.py`), crate deduplication, and dead-code cleanup across the workspace ([#344](https://github.com/QianyeSu/WordX/issues/344), [#356](https://github.com/QianyeSu/WordX/pull/356)).

### Changed
- Update `rusqlite` dependency requirement from `0.43` to `0.44` ([#345](https://github.com/QianyeSu/WordX/pull/345)).

### Fixed
- Preserve italic multi-letter products and variable subscripts in `format math` (`--fix-minus`) and add `--only-minus` ([#347](https://github.com/QianyeSu/WordX/issues/347), [#367](https://github.com/QianyeSu/WordX/pull/367)).
- Support `\prime`, `\dots`, `\bmod`, and `\circ` in LaTeX-to-OMML rendering and stop merging adjacent digit/operator tokens into `\mathrm` ([#348](https://github.com/QianyeSu/WordX/issues/348), [#368](https://github.com/QianyeSu/WordX/pull/368)).
- Recognize `\middle` as an n-ary body stop command in OMML delimiter bodies ([#366](https://github.com/QianyeSu/WordX/issues/366), [#372](https://github.com/QianyeSu/WordX/pull/372)).
- Preserve math and tracked-change barriers across `replace --track` and `replace-text`, and suppress `[H001]` false-positive orphan hazards in numbered equation tables ([#349](https://github.com/QianyeSu/WordX/issues/349), [#371](https://github.com/QianyeSu/WordX/pull/371)).
- Support Unicode CJK locate queries on macOS Word via UTF-16 `utxt` encoding and validate Find selection advancement so multi-page documents no longer return `Page 1, Line 1` ([#350](https://github.com/QianyeSu/WordX/issues/350), [#370](https://github.com/QianyeSu/WordX/pull/370)).
- Poll macOS Word document lookup across transient handle misses and classify PDF export/TCC errors accurately ([#354](https://github.com/QianyeSu/WordX/issues/354), [#373](https://github.com/QianyeSu/WordX/pull/373)).
- Ignore `<w:tab/>` outside `<w:pPr>` during `read` and strip numbered-equation `<w:tabs>` in `insert-after` ([#351](https://github.com/QianyeSu/WordX/issues/351), [#383](https://github.com/QianyeSu/WordX/pull/383)).
- Accept twips in `format para --space-before`, unify `--no-backup` CLI flags, and fix remote CSL index search ([#352](https://github.com/QianyeSu/WordX/issues/352), [#384](https://github.com/QianyeSu/WordX/pull/384)).
- Subtract section `w:gutter` from usable body width in `math insert-numbered` and full-width table layouts ([#355](https://github.com/QianyeSu/WordX/issues/355), [#385](https://github.com/QianyeSu/WordX/pull/385)).
- Handle nested `<w:ins>` safely in `collapse_empty_ins_wrappers` and preserve interleaved comment/bookmark anchors during citation field rewrites ([#357](https://github.com/QianyeSu/WordX/issues/357), [#369](https://github.com/QianyeSu/WordX/pull/369)).
- Sanitize RTF escapes without leaving XML control characters, gate nested `<w:ins>` unwrapping, handle single-quoted bibliography attributes, and widen Zotero SQL `extra` `tex.citekey` prefiltering ([#358](https://github.com/QianyeSu/WordX/issues/358), [#375](https://github.com/QianyeSu/WordX/pull/375)).
- Honor CSL 1.0.2 `<sort>` `names-min`, `<name et-al-min>` disambiguation, and trailing undated item sorting ([#359](https://github.com/QianyeSu/WordX/issues/359), [#374](https://github.com/QianyeSu/WordX/pull/374)).
- Enforce MCP `dry_run` output sandbox validation, `BatchOp::Split` `--if-match` ordering atomicity, and case-insensitive `if-match` checks ([#360](https://github.com/QianyeSu/WordX/issues/360), [#380](https://github.com/QianyeSu/WordX/pull/380)).
- Balance tracked `<w:ins>` wrappers on multi-placeholder templates and allocate unique `w:id` values on tracked splits ([#361](https://github.com/QianyeSu/WordX/issues/361), [#376](https://github.com/QianyeSu/WordX/pull/376)).
- Reconcile single `<w:rPr>` and schema-valid `<w:sectPr>` order when merging paragraph properties in `accept`/`reject` ([#362](https://github.com/QianyeSu/WordX/issues/362), [#378](https://github.com/QianyeSu/WordX/pull/378)).
- Capture full `Start..End` spans (and `Start`/`Empty` span symmetry) across `table_edit`, footnotes, non-self-closing `<w:tblW>`, and `sanitize` ([#363](https://github.com/QianyeSu/WordX/issues/363), [#377](https://github.com/QianyeSu/WordX/pull/377)).
- Handle paired `<w:compatSetting>` upgrades, nested `<w:rPrChange>`, multi-paragraph fields, and streaming index parity in `wordx-span` ([#364](https://github.com/QianyeSu/WordX/issues/364), [#379](https://github.com/QianyeSu/WordX/pull/379)).
- Preserve per-run formatting across multi-run clusters in tracked changes, cross-references, bookmarks, comments, and hyperlinks ([#365](https://github.com/QianyeSu/WordX/issues/365), [#381](https://github.com/QianyeSu/WordX/pull/381)).

## [0.1.8] - 2026-12-05

### Added
- Opt-in Zotero Style Repository / Chinese CSL fetch, safe style removal, directory `--bib` loading, and catalog alias fixes ([#331](https://github.com/QianyeSu/WordX/issues/331), [#337](https://github.com/QianyeSu/WordX/pull/337)).
- Full pure-Rust CSL 1.0.2 XML rendering in `cite sync-preview` and `cite switch-style` ([#332](https://github.com/QianyeSu/WordX/issues/332), [#338](https://github.com/QianyeSu/WordX/pull/338)).
- Token/anchor-aware `replace-text` across protected `<m:oMath>` and citation field barriers ([#333](https://github.com/QianyeSu/WordX/issues/333), [#339](https://github.com/QianyeSu/WordX/pull/339)).
- Roman identifier math token normalization (`<m:sty m:val="p"/>`), merged run splitting, `--upright-tokens`, and `--fix-minus` hints ([#334](https://github.com/QianyeSu/WordX/issues/334), [#340](https://github.com/QianyeSu/WordX/pull/340)).
- Clear stale paragraph `w:firstLine` indents and normalize `<w:pPr><w:rPr>` on bibliography entries in `format bib-style` ([#335](https://github.com/QianyeSu/WordX/issues/335), [#341](https://github.com/QianyeSu/WordX/pull/341)).
- Complete `///` CLI option descriptions for all arguments and positional fields in `wordx-cli` ([#336](https://github.com/QianyeSu/WordX/issues/336), [#342](https://github.com/QianyeSu/WordX/pull/342)).

## [0.1.7] - 2026-12-05

### Added & Changed
- Structural front-matter and affiliation detection replacing hardcoded wordlists ([#328](https://github.com/QianyeSu/WordX/issues/328), [#329](https://github.com/QianyeSu/WordX/pull/329)).
- Batch of fixes and enhancements across `sanitize`, Word desktop bridges, OMML, EndNote/Zotero citation repair, `review`, SIMD SHA-256, and CLI/MCP (`#306`–`#326`, [#327](https://github.com/QianyeSu/WordX/pull/327)).
- Updated documentation emblem layout ([#305](https://github.com/QianyeSu/WordX/pull/305)).

For releases prior to `v0.1.7` (`v0.1.0`–`v0.1.6`), see [GitHub Releases](https://github.com/QianyeSu/WordX/releases).

[0.2.0]: https://github.com/QianyeSu/WordX/compare/v0.1.9...v0.2.0
[0.1.9]: https://github.com/QianyeSu/WordX/compare/v0.1.8...v0.1.9
[0.1.8]: https://github.com/QianyeSu/WordX/compare/v0.1.7...v0.1.8
[0.1.7]: https://github.com/QianyeSu/WordX/compare/v0.1.6...v0.1.7
