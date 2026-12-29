pub mod audit;
pub mod backend;
pub mod bbt;
pub mod bib_file;
pub mod bib_sync;
pub mod csl_engine;
pub mod csl_styles;
pub mod custom_props;
pub mod detect;
pub mod endnote;
pub mod export;
pub mod itemdata_sync;
pub mod repair;
pub mod unlink;
pub mod upgrade;
pub mod validate;
pub mod word_sources;
pub mod zotero_db;
pub mod zotero_import;

#[cfg(test)]
pub(crate) struct TempDirGuard(std::path::PathBuf);

#[cfg(test)]
impl TempDirGuard {
    pub(crate) fn create_unique(prefix: &str) -> Self {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("{prefix}_{}_{nanos}_{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl std::ops::Deref for TempDirGuard {
    type Target = std::path::Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(test)]
impl AsRef<std::path::Path> for TempDirGuard {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TempDirGuard {
    #[expect(
        clippy::disallowed_methods,
        reason = "test fixture directory cleanup on drop"
    )]
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
pub(crate) fn open_test_sqlite_db(path: &std::path::Path) -> rusqlite::Connection {
    // Test fixture helper opening writable temporary SQLite databases.
    rusqlite::Connection::open(path).unwrap()
}

use thiserror::Error;

pub use audit::{
    AuditFieldError, AuditFinding, AuditOrphanFldChar, AuditPrefIssue, AuditTrackHazard,
    BalancedFieldSpanIndex, CitationAuditOptions, CitationLocation, CiteAuditReport,
    DuplicateBibliographyWork, DuplicateCitationId, MissingCitedItem, NakedSuperscriptItem,
    RunPiece, ScannedSupParagraph, StaleCitedItem, SuperscriptFinding, SuperscriptIssueKind,
    SuperscriptXmlScanner, UncitedLibraryItem, audit_citations_in_parts,
    audit_citations_in_parts_with_options, collect_cited_keys_and_dois,
    evaluate_superscript_findings_from_runs, scan_superscript_findings_in_part,
};
pub use backend::{
    BibEntry, CitationBackend, CitationInsertMode, CitationItemSpec, EndnoteTempBuilder,
    ResolvedCitationItem, ZoteroLiveBuilder, ZoteroPlaceholderBackend, build_zotero_bib_field_xml,
    generate_citation_id, resolved_item_to_citation_item,
};
pub use bbt::{BbtClient, DEFAULT_BBT_ENDPOINT, DEFAULT_BBT_TIMEOUT_MS};
pub use bib_file::{
    BibFileBackend, entry_to_bibtex, export_bibtex, parse_bibtex, parse_csl_json, parse_ris,
    unescape_latex,
};
pub use bib_sync::{
    AuthorCase, CiteMergeOptions, CiteMergeReport, CiteMergedGroup, CiteRemoveOptions,
    CiteRemoveReport, CiteRemovedField, MutateCitationResult, PreviewCiteStyle, SyncPreviewItem,
    SyncPreviewOptions, SyncPreviewReport, ZoteroTrackChangeHazard, csl_html_to_ooxml_runs,
    csl_html_to_rtf, detect_zotero_track_changes_hazards, format_author_year_items,
    merge_zotero_citation_fields, merge_zotero_citation_fields_in_parts,
    mutate_zotero_citation_items, mutate_zotero_citation_items_with_opts,
    mutate_zotero_citation_items_with_specs, remove_zotero_citation_fields, strip_csl_inline_html,
    sync_zotero_citation_previews, sync_zotero_citation_previews_in_parts,
    sync_zotero_citation_previews_in_parts_with_csl,
    sync_zotero_citation_previews_in_parts_with_options,
    sync_zotero_citation_previews_in_parts_with_opts, sync_zotero_citation_previews_with_csl,
    sync_zotero_citation_previews_with_options, sync_zotero_citation_previews_with_opts,
};
pub use csl_engine::{
    CollapseMode, CompiledCslStyle, CslBibliographySection, CslCitationInput, CslCitationSection,
    CslFormatting, CslInheritableOptions, CslLayout, CslNode, CslRenderedCitation,
    CslRenderedDocument, CslStyleClass, DemoteNonDroppingParticle, PageRangeFormat, TextCase,
};
pub use csl_styles::{
    CslFetchOptions, CslRemoteSearchOptions, CslSourceOverride, CslStyleInfo, JournalAlias,
    RemoteCslStyleEntry, RemoteStyleSearchReport, ResolvedJournalStyle, StyleFetchReport,
    StyleInstallReport, StyleListReport, StyleRemoveReport, StyleSearchReport,
    builtin_catalog_by_slug, builtin_journal_catalog, fetch_csl_style, get_csl_style_info,
    install_csl_style, list_csl_styles, parse_csl_style_file, parse_csl_style_header,
    parse_csl_style_header_from_reader, redact_home_path, remove_csl_style, resolve_journal_style,
    scan_installed_csl_styles, search_csl_styles, search_remote_csl_styles,
};
pub use custom_props::{
    CustomXmlCiteMetadata, ZoteroPrefs, ZoteroPrefsPatch, chunk_zotero_pref,
    default_zotero_pref_xml, ensure_custom_props_in_content_types,
    ensure_custom_props_in_root_rels, ensure_zotero_prefs, inspect_custom_xml_zotero_metadata,
    mark_zotero_has_bibliography, parse_zotero_pref_xml, read_zotero_prefs, remove_zotero_prefs,
    write_zotero_prefs,
};
pub use detect::{
    CitationKind, DetectedCitation, classify_instr, detect_citations, detect_citations_in_part,
    extract_zotero_metadata,
};
pub use endnote::{
    EndNoteCiteEntry, EndNoteFieldData, EndNoteRecord, UnformatEndNoteItem, UnformatEndNoteReport,
    parse_endnote_en_cite_field, parse_endnote_en_cite_xml, unformat_endnote_citations,
    unformat_endnote_citations_in_parts,
};
pub use export::{
    BibExportFormat, ExportedBibReport, export_embedded_citations,
    export_embedded_citations_in_parts, parse_bib_export_format,
};
pub use itemdata_sync::{
    SyncItemDataEntryResult, SyncItemDataOptions, SyncItemDataReport, sync_zotero_itemdata_in_parts,
};
pub use repair::{
    CiteRepairReport, CiteRepairResult, ModifiedLockCitation, NormalizedDisplayRun,
    ReassignedCitationId, RepairOptions, RepairedEndNoteField, RepairedRtfEscape,
    RepairedZoteroPrefs, UnrecoverableTrackHazard, UnwrapTrackHazardsReport,
    UnwrapTrackHazardsResult, UnwrappedTrackHazard, repair_citations_in_parts,
    repair_citations_in_parts_with_options, sanitize_zotero_json_rtf_escapes,
    unwrap_zotero_track_hazards, unwrap_zotero_track_hazards_in_parts,
};
pub use unlink::{
    UnlinkFullReport, UnlinkReport, UnlinkScope, unlink_citations, unlink_citations_full,
};
pub use upgrade::{
    RelinkConfidence, RelinkMatchItem, RelinkPlainReport, UpgradeTempReport, UpgradedTempCitation,
    relink_plain_citations, relink_plain_citations_in_parts, upgrade_temp_citations,
    upgrade_temp_citations_in_parts,
};
pub use validate::{CitationErrorItem, CitationValidationReport, validate_citations};
pub use word_sources::{WordSourceEntry, parse_word_sources_xml, scan_word_sources_in_parts};
pub use zotero_db::{
    ZoteroDbDiscovery, ZoteroDbInfo, ZoteroExtraMetadata, ZoteroLibraryInfo, ZoteroSearchFilter,
    ZoteroSqliteBackend, apply_auto_language_normalization, discover_zotero_data_dir,
    discover_zotero_db, discover_zotero_db_with_roots, discover_zotero_styles_dir, expand_tilde,
    infer_entry_language, normalize_bcp47_language, open_zotero_readonly, parse_profiles_ini,
    parse_zotero_data_dir_from_prefs, parse_zotero_extra, resolve_db_candidate,
    wordx_fallback_styles_dir,
};
pub use zotero_import::{
    CiteImportOptions, DEFAULT_CONNECTOR_BATCH_SIZE, DEFAULT_ZOTERO_PORT, SkippedImportItem,
    ZoteroConnectorCollection, ZoteroImportOptions, ZoteroImportReport,
    bib_entry_to_connector_item, import_bib_entries_with_opts, import_bib_files_to_zotero,
    import_bib_files_to_zotero_with_opts, parse_cite_import_with_opts, redact_path_display,
    resolve_zotero_port,
};

#[derive(Debug, Error)]
pub enum CiteError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("span patch error: {0}")]
    Span(#[from] wordx_span::SpanError),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("bibliography parse error: {0}")]
    BibParse(String),
    #[error("Zotero database not found (searched: {0})")]
    ZoteroDbNotFound(String),
    #[error("Zotero item key not found: {0}")]
    ItemKeyNotFound(String),
    #[error("unbalanced Word field at index {0}")]
    UnbalancedField(usize),
    #[error("cannot build citation field with zero entries")]
    EmptyEntries,
    #[error("Zotero Connector error: {0}")]
    Connector(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wordx_span::DocumentIndex;

    fn wrap_body(body: &str) -> String {
        format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{body}</w:document>"#
        )
    }

    #[test]
    fn validates_good_zotero_live_builder_and_catches_corrupted_escape() {
        let entry = BibEntry {
            key: "ABCD1234".to_string(),
            uri: "http://zotero.org/users/12345678/items/ABCD1234".to_string(),
            title: "Test paper".to_string(),
            first_author: "Frierson".to_string(),
            year: "2013".to_string(),
            csl_json: json!({"id": 109, "type": "article-journal", "title": "Test paper"}),
        };

        let field_xml =
            ZoteroLiveBuilder::build_field_xml("vFAQagDP", &[entry], "1", true).unwrap();
        let doc = wrap_body(&format!("<w:body><w:p>{field_xml}</w:p></w:body>"));
        let idx = DocumentIndex::parse(&doc).unwrap();
        let rep = validate_citations(&doc, &idx);
        assert!(rep.is_ok());
        assert_eq!(rep.zotero_items, 1);

        // Corrupt \\super into \super (invalid JSON escape)
        let corrupted = doc.replace(r"\\super", r"\super");
        let idx_bad = DocumentIndex::parse(&corrupted).unwrap();
        let rep_bad = validate_citations(&corrupted, &idx_bad);
        assert!(!rep_bad.is_ok());
        assert_eq!(rep_bad.errors.len(), 1);
    }

    #[test]
    fn unlinks_zotero_and_endnote_preserving_display_runs() {
        let entry = BibEntry {
            key: "ABCD1234".to_string(),
            uri: "http://zotero.org/users/12345678/items/ABCD1234".to_string(),
            title: "Test".to_string(),
            first_author: "Frierson".to_string(),
            year: "2013".to_string(),
            csl_json: json!({"id": 109, "type": "article-journal"}),
        };
        let z_xml = ZoteroLiveBuilder::build_field_xml("cid1", &[entry], "1", true).unwrap();
        let en_xml = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Smith&lt;/Author&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>(Smith, 2020)</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#
        );
        let doc = wrap_body(&format!(
            "<w:body><w:p><w:r><w:t>Text</w:t></w:r>{z_xml}<w:r><w:t xml:space=\"preserve\"> and </w:t></w:r>{en_xml}<w:r><w:t>.</w:t></w:r></w:p></w:body>"
        ));
        let idx = DocumentIndex::parse(&doc).unwrap();
        assert_eq!(validate_citations(&doc, &idx).endnote_cites, 1);

        let (unlinked, rep) = unlink_citations(&doc, &idx, UnlinkScope::All).unwrap();
        assert_eq!(rep.fields_unlinked, 2);
        let idx2 = DocumentIndex::parse(&unlinked).unwrap();
        assert_eq!(idx2.fields.len(), 0);
        assert_eq!(idx2.paragraphs[0].plain_text, "Text1 and (Smith, 2020).");
    }

    #[test]
    fn builds_note_index_and_syncs_previews_across_body_footnotes_and_endnotes() {
        let e1 = BibEntry {
            key: "K1".to_string(),
            uri: "http://zotero.org/users/1/items/K1".to_string(),
            title: "Body Study".to_string(),
            first_author: "Smith".to_string(),
            year: "2020".to_string(),
            csl_json: json!({
                "id": 1,
                "type": "article-journal",
                "title": "Body Study",
                "author": [{ "family": "Smith" }],
                "issued": { "date-parts": [[2020]] }
            }),
        };
        let e2 = BibEntry {
            key: "K2".to_string(),
            uri: "http://zotero.org/users/1/items/K2".to_string(),
            title: "Note Study".to_string(),
            first_author: "Frierson".to_string(),
            year: "2013".to_string(),
            csl_json: json!({
                "id": 2,
                "type": "article-journal",
                "title": "Note Study",
                "author": [{ "family": "Frierson" }],
                "issued": { "date-parts": [[2013]] }
            }),
        };

        let item1 = vec![ResolvedCitationItem {
            entry: e1,
            spec: CitationItemSpec {
                key: "K1".to_string(),
                ..Default::default()
            },
        }];
        let item2 = vec![ResolvedCitationItem {
            entry: e2,
            spec: CitationItemSpec {
                key: "K2".to_string(),
                ..Default::default()
            },
        }];

        let f_body = ZoteroLiveBuilder::build_field_xml_with_specs_and_note_index(
            "cidB1",
            &item1,
            "?",
            false,
            &wordx_span::RunStyle::default(),
            0,
        )
        .unwrap();
        let f_fn = ZoteroLiveBuilder::build_field_xml_with_specs_and_note_index(
            "cidF1",
            &item2,
            "?",
            false,
            &wordx_span::RunStyle::default(),
            2,
        )
        .unwrap();
        assert!(f_fn.contains(r#""noteIndex":2"#));

        let doc_xml = wrap_body(&format!("<w:body><w:p>{f_body}</w:p></w:body>"));
        let fn_xml = format!(
            r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="2"><w:p>{f_fn}</w:p></w:footnote></w:footnotes>"#
        );

        let (updated_parts, rep) = sync_zotero_citation_previews_in_parts(
            &[
                ("word/document.xml", &doc_xml),
                ("word/footnotes.xml", &fn_xml),
            ],
            PreviewCiteStyle::NatureNumeric,
        )
        .unwrap();
        assert_eq!(rep.fields_scanned, 2);
        assert_eq!(rep.fields_updated, 2);
        assert_eq!(rep.unique_references, 2);
        assert_eq!(updated_parts.len(), 2);
        assert_eq!(rep.changes[0].part.as_deref(), Some("word/document.xml"));
        assert_eq!(rep.changes[0].after, "1");
        assert_eq!(rep.changes[1].part.as_deref(), Some("word/footnotes.xml"));
        assert_eq!(rep.changes[1].after, "2");
        assert!(updated_parts[1].1.contains(r#""noteIndex":2"#));
    }
}
