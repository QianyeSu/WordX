# wordx Architecture

## Workspace Layout

`wordx` is structured as a 7-crate Rust workspace separating container I/O, byte-span XML patching, OMML math, citation backends, review/linting, OS Word bridging, and the CLI:

1. **`wordx-pkg`**: ZIP raw-copy container (`DocxPackage`), forward-slash entry normalization, single rolling `*.backup_session.docx` management, atomic replacement, and macOS quarantine cleanup.
2. **`wordx-span`**: `quick-xml` zero-copy UTF-8 byte-span indexer (`DocumentIndex` supporting `document`, `hdr`, `ftr`, `footnotes`, `endnotes`, `comments`, `<mc:Fallback>` deduplication, `w14:paraId`, and bookmarks), descending patch applicator (`PatchSet`) with root-tag & well-formedness invariants, `word/settings.xml` updaters (`trackRevisions`, `updateFields`), and safe `RunBuilder` (`xml:space="preserve"`, XML escaping, superscript minus font isolation).
3. **`wordx-omml`**: Bidirectional LaTeX-subset ↔ ECMA-376 OMML (`<m:oMath>`, `<m:oMathPara>`, `<m:f>`, `<m:d>`, `<m:sSup>`, `<m:sSub>`, `<m:eqArr>`) and slash-in-math linting.
4. **`wordx-cite`**: Multi-manager citation detector (`Zotero`, `EndNote`, `Mendeley`, `NoteExpress`, built-in `CITATION`), pre-write JSON/XML integrity gate, surgical `unlink`, read-only local Zotero SQLite discovery/reader (`zotero_db`), `.bib` / `.ris` library backend (`bib_file`), and `CitationBackend` trait (`ZoteroLiveBuilder`, `ZoteroPlaceholderBackend`, `EndnoteTempBuilder`).
5. **`wordx-review`**: Anchored `word/comments.xml` + `commentsExtended.xml`/`commentsIds.xml` authoring & reader, `<w:ins>`/`<w:del>` builders (preventing illegal `<m:oMath>` nesting), `General` / `Academic` / `Nature` lint profiles, surgical paragraph (`pN`/`id:HEX`/`bm:NAME`)/table/`w14:checkbox`/formatting engines, `accept-all` hazard analyzer, cross-part `<wp:docPr>` ID allocation, DrawingML figure wiring, and Zotero-style figure cross-ref reordering/syncing/linking (`xref`).
6. **`wordx-bridge`**: Cross-platform `WordBridge` trait:
   - `#[cfg(target_os = "macos")]` AppleScript (`get name of every document`, save/close, `~$` lock polling, `open POSIX file`, page/line query)
   - `#[cfg(target_os = "windows")]` PowerShell COM (`Word.Application`)
   - Offline fallback for Linux / headless environments
7. **`wordx-cli`**: Unified `wordx` binary, `~/.config/wordx/config.toml` loader, multi-part CLI (`--part header1|footer1|footnotes|endnotes`), agent-compact Markdown/JSON output views, transactional `batch` runner, and a zero-dependency sandboxed JSON-RPC 2.0 `wordx mcp` stdio server (`--allow-dir`, `--read-only`, 25 tools).
