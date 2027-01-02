use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wordx_span::{ByteSpan, DocumentIndex};

use crate::CiteError;
use crate::backend::BibEntry;
use crate::bib_sync::contains_revision_tag;
use crate::custom_props::read_zotero_prefs;
use crate::detect::{
    CitationKind, classify_instr, extract_plain_w_t, extract_zotero_json_slice,
    innermost_enclosing_para_idx,
};
use crate::itemdata_sync::{is_live_zotero_uri, rewrite_live_zotero_uri_to_local};
use crate::validate::validate_citations;
use crate::zotero_db::{is_unsplit_cjk_personal_name, normalize_doi_value, parse_zotero_extra};

/// Location of a citation or field inside an OOXML package part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitationLocation {
    pub part: String,
    pub para_idx: Option<usize>,
    pub field_index: Option<usize>,
    pub citation_id: Option<String>,
}

/// Orphan or duplicate `<w:fldChar>` encountered inside a scanned XML part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditOrphanFldChar {
    pub part: String,
    pub kind: String,
    pub fld_char_type: String,
    pub para_idx: Option<usize>,
    pub byte_offset: usize,
}

/// Field or payload syntax/balance error inside a scanned XML part.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditFieldError {
    pub part: String,
    pub field_index: usize,
    pub kind: CitationKind,
    pub para_idx: Option<usize>,
    pub message: String,
    pub snippet: String,
}

/// Duplicate Zotero `citationID` occurring multiple times across document parts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DuplicateCitationId {
    pub citation_id: String,
    pub count: usize,
    pub locations: Vec<CitationLocation>,
}

/// Citation or bibliography field/SDT overlapping `<w:ins>`/`<w:del>` Track Changes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditTrackHazard {
    pub part: String,
    pub kind: CitationKind,
    pub manager: String,
    pub field_index: Option<usize>,
    pub para_idx: Option<usize>,
    pub citation_id: Option<String>,
    pub reason: String,
    pub snippet: String,
}

/// Issue with `ZOTERO_PREF_*` in `docProps/custom.xml` or preference/body consistency.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPrefIssue {
    pub kind: String,
    pub message: String,
}

/// Cited Zotero/BibTeX/RIS item missing from the reference library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingCitedItem {
    pub key: String,
    pub uri: String,
    pub title: Option<String>,
    pub locations: Vec<CitationLocation>,
}

/// Cited item whose embedded `itemData` title or year differs from the reference library.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleCitedItem {
    pub key: String,
    pub uri: String,
    pub embedded_title: Option<String>,
    pub library_title: String,
    pub embedded_year: Option<String>,
    pub library_year: String,
    pub reasons: Vec<String>,
    pub locations: Vec<CitationLocation>,
}

/// Reference library or collection entry not cited anywhere in the scanned parts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UncitedLibraryItem {
    pub key: String,
    pub uri: String,
    pub title: String,
    pub first_author: String,
    pub year: String,
}

/// Hardcoded/naked superscript citation or missing-citation placeholder found outside dynamic fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NakedSuperscriptItem {
    pub part: String,
    pub para_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub para_id: Option<String>,
    pub text: String,
    pub snippet: String,
    pub reason: String,
}

/// Kind of non-field superscript anomaly flagged by `scan_superscript_findings_in_part`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SuperscriptIssueKind {
    NakedCitation,
    SuperscriptLeak,
}

/// Combined superscript finding returned by `scan_superscript_findings_in_part` for `cite audit` and `lint`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuperscriptFinding {
    pub kind: SuperscriptIssueKind,
    pub part: String,
    pub para_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub para_id: Option<String>,
    pub text: String,
    pub snippet: String,
    pub reason: String,
}

/// Distinct Zotero item keys/IDs cited across the document that resolve to the
/// same scholarly work (same normalized DOI or same normalized `(title, year)`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DuplicateBibliographyWork {
    pub canonical_reason: String,
    pub normalized_match: String,
    pub item_keys: Vec<String>,
    pub field_ids: Vec<String>,
    pub titles: Vec<String>,
}

/// Unsplit 2–4 character CJK personal name stored as `{"family": "..."}` without
/// `"given"` or `"literal"` in embedded `itemData` or library CSL-JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CjkUnsplitCreatorWarning {
    pub item_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub uri: String,
    pub role: String,
    pub family: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub source: String,
    #[serde(default)]
    pub locations: Vec<CitationLocation>,
    pub reason: String,
}

/// Bibliographic item whose title appears to be an unresolved `.pdf` filename
/// placeholder (e.g. `draft_2025.pdf`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaceholderPdfTitleWarning {
    pub item_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub uri: String,
    pub title: String,
    pub source: String,
    #[serde(default)]
    pub locations: Vec<CitationLocation>,
    pub reason: String,
}

/// Structured diagnostic finding emitted by `audit_citations_in_parts_with_options` for
/// language tag checks, modified-citation lock state detection,
/// and in-text ↔ bibliography cross-checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditFinding {
    pub code: String,
    pub severity: String,
    pub part: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub para_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field_index: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_value: Option<String>,
    pub message: String,
}

/// Complete cross-part citation integrity audit report.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CiteAuditReport {
    pub parts_scanned: Vec<String>,
    pub total_citations: usize,
    pub total_bibliographies: usize,
    pub unique_cited_items: usize,
    pub library_checked: bool,
    pub library_entry_count: usize,
    pub uncited_checked: bool,
    pub uncited_scope_count: usize,
    pub prefs_present: bool,
    pub style_id: Option<String>,
    pub orphan_fld_chars: Vec<AuditOrphanFldChar>,
    pub field_errors: Vec<AuditFieldError>,
    pub duplicate_citation_ids: Vec<DuplicateCitationId>,
    #[serde(default)]
    pub duplicate_bibliography_works: Vec<DuplicateBibliographyWork>,
    pub track_changes_hazards: Vec<AuditTrackHazard>,
    pub preference_issues: Vec<AuditPrefIssue>,
    pub missing_items: Vec<MissingCitedItem>,
    pub stale_items: Vec<StaleCitedItem>,
    pub uncited_items: Vec<UncitedLibraryItem>,
    #[serde(default)]
    pub naked_superscripts: Vec<NakedSuperscriptItem>,
    #[serde(default)]
    pub cjk_unsplit_creators: Vec<CjkUnsplitCreatorWarning>,
    #[serde(default)]
    pub placeholder_pdf_titles: Vec<PlaceholderPdfTitleWarning>,
    #[serde(default)]
    pub modified_lock_count: usize,
    #[serde(default)]
    pub findings: Vec<AuditFinding>,
    pub issue_count: usize,
    pub is_clean: bool,
}

/// Scans `parts` for live Zotero citation fields and returns deduplicated cited item keys
/// (from `uris`, `id`, and `itemData.citation-key`) alongside normalized DOIs before
/// opening/querying SQLite.
pub fn collect_cited_keys_and_dois(
    parts: &[(&str, &str)],
) -> Result<(Vec<String>, Vec<String>), CiteError> {
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut keys: Vec<String> = Vec::new();
    let mut seen_dois: HashSet<String> = HashSet::new();
    let mut dois: Vec<String> = Vec::new();

    for &(_, xml) in parts {
        let index = DocumentIndex::parse(xml)?;
        for field in &index.fields {
            if classify_instr(&field.instr_text) != CitationKind::ZoteroItem {
                continue;
            }
            let Some(json_slice) = extract_zotero_json_slice(&field.instr_text) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<Value>(json_slice) else {
                continue;
            };
            let Some(items) = val.get("citationItems").and_then(|v| v.as_array()) else {
                continue;
            };

            for item in items {
                if let Some(uris) = item.get("uris").and_then(|v| v.as_array()) {
                    for u in uris.iter().filter_map(|v| v.as_str()) {
                        if let Some(k) = extract_item_key_from_uri(u)
                            && seen_keys.insert(k.to_string())
                        {
                            keys.push(k.to_string());
                        }
                    }
                }
                if let Some(id_str) = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && seen_keys.insert(id_str.to_string())
                {
                    keys.push(id_str.to_string());
                }
                if let Some(item_data) = item.get("itemData") {
                    if let Some(ck) = item_data
                        .get("citation-key")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && seen_keys.insert(ck.to_string())
                    {
                        keys.push(ck.to_string());
                    }
                    if let Some(raw_doi) = item_data.get("DOI").and_then(|v| v.as_str()) {
                        let norm = normalize_doi_value(raw_doi);
                        if !norm.is_empty() && seen_dois.insert(norm.clone()) {
                            dois.push(norm);
                        }
                    }
                }
            }
        }
    }

    Ok((keys, dois))
}

/// Options controlling [`audit_citations_in_parts_with_options`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CitationAuditOptions {
    /// Emit `ZOTERO_DB_URI_DRIFT` warnings when live Zotero DB URIs (`users/<uid>/items/<KEY>`
    /// or `groups/<gid>/items/<KEY>`) resolve to library entries whose metadata diverges from
    /// embedded `itemData` (`language`, `original-*` in `note`, author count, or surname casing).
    #[serde(default)]
    pub check_db_uri_drift: bool,
}

/// Audits citations across all document/note/header/footer XML parts, optional
/// `docProps/custom.xml`, optional reference `library_entries` (for missing/stale checks),
/// optional `uncited_scope_entries` (collection or `.bib`/`.ris` entries for uncited checks),
/// and explicit [`CitationAuditOptions`] (such as `check_db_uri_drift`).
pub fn audit_citations_in_parts_with_options(
    parts: &[(&str, &str)],
    custom_xml: Option<&str>,
    library_entries: Option<&[BibEntry]>,
    uncited_scope_entries: Option<&[BibEntry]>,
    options: CitationAuditOptions,
) -> Result<CiteAuditReport, CiteError> {
    let mut parts_scanned = Vec::with_capacity(parts.len());
    let mut total_citations = 0usize;
    let mut total_bibliographies = 0usize;
    let mut zotero_items_count = 0usize;
    let mut zotero_bibs_count = 0usize;

    let mut orphan_fld_chars = Vec::new();
    let mut field_errors = Vec::new();
    let mut track_changes_hazards = Vec::new();
    let mut citation_id_map: BTreeMap<String, Vec<CitationLocation>> = BTreeMap::new();

    let mut lib_by_uri: HashMap<&str, &BibEntry> = HashMap::new();
    let mut lib_by_key: HashMap<&str, &BibEntry> = HashMap::new();
    if let Some(entries) = library_entries {
        for e in entries {
            if !e.uri.is_empty() {
                lib_by_uri.entry(e.uri.as_str()).or_insert(e);
            }
            if !e.key.is_empty() {
                lib_by_key.entry(e.key.as_str()).or_insert(e);
            }
        }
    }

    let mut unique_cited_identities: HashSet<String> = HashSet::new();
    let mut cited_keys: HashSet<String> = HashSet::new();
    let mut cited_uris: HashSet<String> = HashSet::new();
    let mut missing_map: BTreeMap<String, MissingCitedItem> = BTreeMap::new();
    let mut stale_map: BTreeMap<String, StaleCitedItem> = BTreeMap::new();
    let mut naked_superscripts: Vec<NakedSuperscriptItem> = Vec::new();
    let mut dup_work_tracker = DuplicateWorkTracker::default();
    let mut hygiene_tracker = MetadataHygieneTracker::default();
    let mut lang_tracker = LanguageAuditTracker::default();
    let mut bib_crosscheck = BibCrossCheckTracker::default();
    let mut lock_findings: Vec<AuditFinding> = Vec::new();
    let mut db_uri_drift_map: BTreeMap<(String, String), AuditFinding> = BTreeMap::new();
    let mut modified_lock_count = 0usize;

    for &(part_name, xml) in parts {
        parts_scanned.push(part_name.to_string());
        let index = DocumentIndex::parse(xml)?;
        let mut zotero_bibl_spans: Vec<ByteSpan> = Vec::new();
        let mut part_field_spans: Vec<ByteSpan> = Vec::new();

        for finding in scan_superscript_findings_in_part(part_name, xml, &index) {
            if finding.kind == SuperscriptIssueKind::NakedCitation {
                bib_crosscheck.record_plain_numeric_text(
                    &finding.part,
                    finding.para_idx,
                    &finding.text,
                );
                naked_superscripts.push(NakedSuperscriptItem {
                    part: finding.part,
                    para_idx: finding.para_idx,
                    para_id: finding.para_id,
                    text: finding.text,
                    snippet: finding.snippet,
                    reason: finding.reason,
                });
            }
        }

        for orphan in &index.orphan_fld_chars {
            orphan_fld_chars.push(AuditOrphanFldChar {
                part: part_name.to_string(),
                kind: orphan.kind.clone(),
                fld_char_type: orphan.fld_char_type.clone(),
                para_idx: orphan.para_idx,
                byte_offset: orphan.run_span.start,
            });
        }

        let val_report = validate_citations(xml, &index);
        for err in val_report.errors {
            field_errors.push(AuditFieldError {
                part: part_name.to_string(),
                field_index: err.field_index,
                kind: err.kind,
                para_idx: err.para_idx,
                message: err.message,
                snippet: err.snippet,
            });
        }

        for field in &index.fields {
            let kind = classify_instr(&field.instr_text);
            if !kind.is_citation_or_bib() {
                continue;
            }
            part_field_spans.push(field.full_span);

            if is_bibliography_kind(kind) {
                total_bibliographies += 1;
            } else {
                total_citations += 1;
            }

            if kind == CitationKind::ZoteroItem {
                zotero_items_count += 1;
            } else if kind == CitationKind::ZoteroBibl {
                zotero_bibs_count += 1;
                zotero_bibl_spans.push(field.full_span);
                bib_crosscheck.record_zotero_bibl_field(part_name, xml, field);
            }

            let parsed_zotero = if kind == CitationKind::ZoteroItem {
                extract_zotero_json_slice(&field.instr_text)
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
            } else {
                None
            };
            let citation_id = parsed_zotero
                .as_ref()
                .and_then(|v| v.get("citationID"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let location = CitationLocation {
                part: part_name.to_string(),
                para_idx: field.para_idx,
                field_index: Some(field.index),
                citation_id: citation_id.clone(),
            };

            if let Some(ref cid) = citation_id {
                citation_id_map
                    .entry(cid.clone())
                    .or_default()
                    .push(location.clone());
            }

            if let Some(ref val) = parsed_zotero {
                if let Some((lock_reason, cached_val)) =
                    detect_zotero_modified_lock(field, part_name, val)
                {
                    modified_lock_count += 1;
                    lock_findings.push(AuditFinding {
                        code: "ZOTERO_MODIFIED_LOCK".to_string(),
                        severity: "warning".to_string(),
                        part: part_name.to_string(),
                        para_idx: field.para_idx,
                        field_index: Some(field.index),
                        citation_id: citation_id.clone(),
                        item_key: None,
                        title: None,
                        current_value: {
                            let d = field.display_text.trim();
                            if d.is_empty() {
                                None
                            } else {
                                Some(d.to_string())
                            }
                        },
                        suggested_value: cached_val,
                        message: lock_reason,
                    });
                }

                inspect_zotero_citation_items(
                    val,
                    &location,
                    library_entries.is_some(),
                    options.check_db_uri_drift,
                    &lib_by_uri,
                    &lib_by_key,
                    &mut unique_cited_identities,
                    &mut cited_keys,
                    &mut cited_uris,
                    &mut missing_map,
                    &mut stale_map,
                    &mut db_uri_drift_map,
                    &mut dup_work_tracker,
                    &mut hygiene_tracker,
                    &mut lang_tracker,
                    &mut bib_crosscheck,
                    &field.display_text,
                );
            } else if !is_bibliography_kind(kind) && kind != CitationKind::ZoteroItem {
                if kind == CitationKind::EndNoteCite {
                    hygiene_tracker.record_endnote_field(field, &location);
                }
                bib_crosscheck.record_non_zotero_field(kind, field, &location);
            }

            let slice = field.full_span.slice(xml);
            let touches_internal_rev = contains_revision_tag(slice);
            if field.in_revision || touches_internal_rev {
                let manager = kind.manager_name();
                let reason =
                    revision_overlap_reason(manager, field.in_revision, touches_internal_rev);
                track_changes_hazards.push(AuditTrackHazard {
                    part: part_name.to_string(),
                    kind,
                    manager: manager.to_string(),
                    field_index: Some(field.index),
                    para_idx: field.para_idx,
                    citation_id,
                    reason,
                    snippet: field.display_text.chars().take(80).collect(),
                });
            }
        }

        if !index.sdt_citation_spans.is_empty() {
            let has_revs = index.revision_stats.ins_count
                + index.revision_stats.del_count
                + index.revision_stats.move_from_count
                + index.revision_stats.move_to_count
                > 0;
            let enclosing_revs = if has_revs {
                collect_sdt_enclosing_revisions(xml, &index.sdt_citation_spans)
            } else {
                vec![false; index.sdt_citation_spans.len()]
            };

            for (sdt_span, in_enclosing_rev) in index.sdt_citation_spans.iter().zip(enclosing_revs)
            {
                total_citations += 1;
                part_field_spans.push(*sdt_span);
                let slice = sdt_span.slice(xml);
                let plain = extract_plain_w_t(slice);
                let para_idx = innermost_enclosing_para_idx(&index, *sdt_span);
                bib_crosscheck.record_sdt_citation(&plain, part_name, para_idx);
                let touches_internal_rev = contains_revision_tag(slice);
                if in_enclosing_rev || touches_internal_rev {
                    let kind = CitationKind::MendeleySdt;
                    let manager = kind.manager_name();
                    let reason =
                        revision_overlap_reason(manager, in_enclosing_rev, touches_internal_rev);
                    track_changes_hazards.push(AuditTrackHazard {
                        part: part_name.to_string(),
                        kind,
                        manager: manager.to_string(),
                        field_index: None,
                        para_idx,
                        citation_id: None,
                        reason,
                        snippet: plain.chars().take(80).collect(),
                    });
                }
            }
        }

        let part_field_spans = merge_sorted_field_spans(&part_field_spans);

        scan_part_paragraphs_for_language_and_refs(
            part_name,
            xml,
            &index,
            &zotero_bibl_spans,
            &part_field_spans,
            &mut lang_tracker,
            &mut bib_crosscheck,
        );
    }

    let duplicate_citation_ids: Vec<DuplicateCitationId> = citation_id_map
        .into_iter()
        .filter(|(_, locs)| locs.len() > 1)
        .map(|(citation_id, locations)| DuplicateCitationId {
            citation_id,
            count: locations.len(),
            locations,
        })
        .collect();

    let (prefs_present, style_id, prefs_locale, preference_issues) =
        audit_zotero_preferences_with_locale(custom_xml, zotero_items_count, zotero_bibs_count);

    let mut findings = lock_findings;
    findings.extend(db_uri_drift_map.into_values());
    findings.extend(lang_tracker.into_findings(style_id.as_deref(), prefs_locale.as_deref()));
    findings.extend(bib_crosscheck.into_findings(&cited_keys, &cited_uris));

    let mut uncited_items = Vec::new();
    let mut uncited_checked = false;
    let mut uncited_scope_count = 0usize;
    if let Some(scope_entries) = uncited_scope_entries {
        uncited_checked = true;
        uncited_scope_count = scope_entries.len();
        let mut seen_uncited_keys: HashSet<&str> = HashSet::new();
        for entry in scope_entries {
            let is_cited = (!entry.key.is_empty() && cited_keys.contains(&entry.key))
                || (!entry.uri.is_empty() && cited_uris.contains(&entry.uri));
            if !is_cited && seen_uncited_keys.insert(entry.key.as_str()) {
                uncited_items.push(UncitedLibraryItem {
                    key: entry.key.clone(),
                    uri: entry.uri.clone(),
                    title: entry.title.clone(),
                    first_author: entry.first_author.clone(),
                    year: entry.year.clone(),
                });
            }
        }
    }

    if let Some(entries) = library_entries {
        for entry in entries {
            let id = if !entry.key.is_empty() {
                entry.key.as_str()
            } else {
                entry.uri.as_str()
            };
            if !id.is_empty() {
                hygiene_tracker.record_csl_metadata(
                    id,
                    &entry.key,
                    &entry.uri,
                    &entry.csl_json,
                    Some(&entry.title),
                    "library",
                    None,
                );
            }
        }
    }
    if let Some(scope_entries) = uncited_scope_entries {
        for entry in scope_entries {
            let id = if !entry.key.is_empty() {
                entry.key.as_str()
            } else {
                entry.uri.as_str()
            };
            if !id.is_empty() {
                hygiene_tracker.record_csl_metadata(
                    id,
                    &entry.key,
                    &entry.uri,
                    &entry.csl_json,
                    Some(&entry.title),
                    "library",
                    None,
                );
            }
        }
    }

    let missing_items: Vec<MissingCitedItem> = missing_map.into_values().collect();
    let stale_items: Vec<StaleCitedItem> = stale_map.into_values().collect();
    let duplicate_bibliography_works = dup_work_tracker.into_reports();
    let (cjk_unsplit_creators, placeholder_pdf_titles) = hygiene_tracker.into_reports();

    let issue_count = orphan_fld_chars.len()
        + field_errors.len()
        + duplicate_citation_ids.len()
        + duplicate_bibliography_works.len()
        + track_changes_hazards.len()
        + preference_issues.len()
        + missing_items.len()
        + stale_items.len()
        + uncited_items.len()
        + naked_superscripts.len()
        + cjk_unsplit_creators.len()
        + placeholder_pdf_titles.len()
        + findings.len();

    Ok(CiteAuditReport {
        parts_scanned,
        total_citations,
        total_bibliographies,
        unique_cited_items: unique_cited_identities.len(),
        library_checked: library_entries.is_some(),
        library_entry_count: library_entries.map_or(0, |e| e.len()),
        uncited_checked,
        uncited_scope_count,
        prefs_present,
        style_id,
        orphan_fld_chars,
        field_errors,
        duplicate_citation_ids,
        duplicate_bibliography_works,
        track_changes_hazards,
        preference_issues,
        missing_items,
        stale_items,
        uncited_items,
        naked_superscripts,
        cjk_unsplit_creators,
        placeholder_pdf_titles,
        modified_lock_count,
        findings,
        issue_count,
        is_clean: issue_count == 0,
    })
}

const SUPERSCRIPT_UNIT_TOKENS: &[&str] = &[
    "m", "cm", "mm", "km", "dm", "um", "nm", "s", "ms", "min", "h", "hr", "d", "day", "yr", "K",
    "Pa", "hPa", "kPa", "MPa", "bar", "kg", "g", "mg", "W", "kW", "MW", "J", "kJ", "N", "mol",
    "Hz", "kHz", "MHz", "GHz", "V", "A", "L", "mL", "%", "°",
];

/// A single coalesced or raw text piece within a paragraph, tagged with superscript state.
#[derive(Debug, Clone)]
pub struct RunPiece {
    pub text: String,
    pub is_superscript: bool,
}

/// Pre-scanned superscript run pieces for a single paragraph, produced during a
/// single-pass XML scan and consumed by [`evaluate_superscript_findings_from_runs`].
#[derive(Debug, Clone)]
pub struct ScannedSupParagraph {
    pub para_idx: usize,
    pub para_id: Option<String>,
    pub runs: Vec<RunPiece>,
}

/// Sorted index of balanced field and SDT citation byte spans for O(log N) run containment checks.
#[derive(Debug, Clone, Default)]
pub struct BalancedFieldSpanIndex {
    spans: Vec<ByteSpan>,
    prefix_max_end: Vec<usize>,
}

impl BalancedFieldSpanIndex {
    /// Builds a balanced field span index from a pre-parsed [`DocumentIndex`].
    pub fn new(index: &DocumentIndex) -> Self {
        let mut spans: Vec<ByteSpan> = index
            .fields
            .iter()
            .filter(|f| f.balanced)
            .map(|f| f.full_span)
            .collect();
        spans.extend(index.sdt_citation_spans.iter().copied());
        spans.sort_by_key(|sp| (sp.start, std::cmp::Reverse(sp.end)));
        let mut prefix_max_end: Vec<usize> = Vec::with_capacity(spans.len());
        let mut running_max_end = 0usize;
        for sp in &spans {
            running_max_end = running_max_end.max(sp.end);
            prefix_max_end.push(running_max_end);
        }
        Self {
            spans,
            prefix_max_end,
        }
    }

    /// Returns `true` if the byte range `[run_start, run_end]` is contained inside a balanced
    /// field or SDT citation span (respecting textbox story boundaries when `txbx_start` is set).
    pub fn contains_run(
        &self,
        run_start: usize,
        run_end: usize,
        txbx_start: Option<usize>,
    ) -> bool {
        let upper = self.spans.partition_point(|sp| sp.start <= run_start);
        for i in (0..upper).rev() {
            if self.prefix_max_end[i] < run_end {
                break;
            }
            let sp = self.spans[i];
            if txbx_start.is_some_and(|tb| sp.start < tb) {
                break;
            }
            if sp.start <= run_start && run_end <= sp.end {
                return true;
            }
        }
        false
    }
}

fn is_corresponding_marker(c: char) -> bool {
    matches!(c, '*' | '†' | '‡' | '§' | '∗' | '✉')
}

fn has_postal_code_token(s: &str) -> bool {
    s.split(|c: char| {
        c.is_whitespace() || matches!(c, ',' | '，' | ';' | '；' | '(' | ')' | '（' | '）')
    })
    .any(|tok| matches!(tok.len(), 5 | 6) && tok.bytes().all(|b| b.is_ascii_digit()))
}

fn count_capitalized_tokens(s: &str) -> usize {
    s.split_whitespace()
        .filter(|tok| {
            let trimmed = tok.trim_start_matches(|c: char| {
                c.is_ascii_digit() || matches!(c, '(' | '（' | '.' | ')' | '）')
            });
            trimmed
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
        })
        .count()
}

fn has_address_or_institution_structure(s: &str) -> bool {
    if ends_with_prose_sentence(s) {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    lower.contains('@')
        || lower.contains("orcid.org/")
        || s.contains(',')
        || s.contains('，')
        || s.contains(';')
        || s.contains('；')
        || s.contains('/')
        || s.contains('·')
        || has_postal_code_token(s)
        || count_capitalized_tokens(s) >= 2
}

fn starts_with_affiliation_marker(s: &str) -> bool {
    let bytes = s.as_bytes();
    let digit_len = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if digit_len > 0 && digit_len <= 2 {
        let rest = &s[digit_len..];
        if rest.starts_with('.')
            || rest.starts_with('、')
            || rest.starts_with(')')
            || rest.starts_with('）')
            || rest.starts_with(' ')
            || rest.starts_with('\t')
            || rest
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase() || contains_cjk_ideograph(rest))
        {
            return true;
        }
    }
    let mut chars = s.chars();
    if let Some(first) = chars.next() {
        if matches!(first, '①'..='⑩') || is_corresponding_marker(first) {
            return true;
        }
        if first.is_ascii_alphabetic()
            && let Some(second) = chars.next()
            && matches!(second, '.' | ')' | '）' | ' ' | '\t')
        {
            return true;
        }
    }
    false
}

fn looks_like_affiliation_block(para_text: &str) -> bool {
    let trimmed = para_text.trim();
    if trimmed.is_empty() || looks_like_bib_reference_line(trimmed) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains('@') || lower.contains("orcid.org/") {
        return true;
    }
    let paren_inner = trimmed
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .or_else(|| {
            trimmed
                .strip_prefix('（')
                .and_then(|s| s.strip_suffix('）'))
        });
    if let Some(inner) = paren_inner {
        let inner_t = inner.trim();
        if !inner_t.is_empty()
            && !ends_with_prose_sentence(inner_t)
            && ((starts_with_affiliation_marker(inner_t)
                && has_address_or_institution_structure(inner_t))
                || ((inner_t.contains(';') || inner_t.contains('；'))
                    && has_address_or_institution_structure(inner_t))
                || (has_postal_code_token(inner_t)
                    && (inner_t.contains(',') || inner_t.contains('，'))))
        {
            return true;
        }
        return false;
    }
    if starts_with_affiliation_marker(trimmed)
        && !ends_with_prose_sentence(trimmed)
        && trimmed.chars().count() <= 350
        && (has_postal_code_token(trimmed)
            || trimmed.contains(',')
            || trimmed.contains('，')
            || trimmed.contains(';')
            || trimmed.contains('；')
            || count_capitalized_tokens(trimmed) >= 2)
    {
        return true;
    }
    false
}

fn extract_byline_markers(runs: &[RunPiece]) -> HashSet<String> {
    let mut markers = HashSet::new();
    for r in runs {
        if !r.is_superscript {
            continue;
        }
        let t = r.text.trim();
        if t.is_empty() {
            continue;
        }
        for c in t.chars() {
            if is_corresponding_marker(c) {
                markers.insert(c.to_string());
            }
        }
        for part in t.split(|c: char| {
            matches!(
                c,
                ',' | '，' | ';' | '；' | ' ' | '-' | '\u{2013}' | '\u{2014}' | '\u{2212}'
            ) || is_corresponding_marker(c)
        }) {
            let p = part.trim().to_ascii_lowercase();
            if !p.is_empty() {
                markers.insert(p);
            }
        }
    }
    markers
}

/// Ensures every non-unit, non-corresponding superscript in an affiliation candidate
/// sits at a clause/delimiter start (e.g. `^1NOAA`, `(...; ^2ECMWF)`), never trailing
/// after prose words (e.g. `1. Tropospheric warming accelerates^12`).
fn collect_leading_affiliation_sups(runs: &[RunPiece]) -> Option<Vec<String>> {
    let mut preceding = String::new();
    let mut markers = Vec::new();
    for piece in runs {
        if piece.is_superscript {
            let sup_trim = piece.text.trim();
            if !sup_trim.is_empty() && !is_unit_or_exponent_context(sup_trim, &preceding) {
                if !sup_trim.chars().all(is_corresponding_marker) {
                    let tail = preceding
                        .rsplit([';', '；', '(', '（', ':', '：', '\n'])
                        .next()
                        .unwrap_or(preceding.as_str());
                    if tail.chars().any(char::is_alphabetic) {
                        return None;
                    }
                    for part in sup_trim.split(|c: char| {
                        matches!(c, ',' | '，' | ';' | '；' | ' ') || is_corresponding_marker(c)
                    }) {
                        let p = part.trim().to_ascii_lowercase();
                        if !p.is_empty() {
                            markers.push(p);
                        }
                    }
                } else {
                    for c in sup_trim.chars().filter(|c| is_corresponding_marker(*c)) {
                        markers.push(c.to_string());
                    }
                }
            }
        }
        preceding.push_str(&piece.text);
    }
    Some(markers)
}

fn is_affiliation_paragraph(
    para_idx: usize,
    para_text: &str,
    runs: &[RunPiece],
    entered_body: bool,
    active_byline_markers: &HashSet<String>,
    last_byline_para: Option<usize>,
) -> bool {
    let trimmed = para_text.trim();
    if trimmed.is_empty() || ends_with_prose_sentence(trimmed) {
        return false;
    }
    let Some(leading_markers) = collect_leading_affiliation_sups(runs) else {
        return false;
    };
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains('@') || lower.contains("orcid.org/") {
        return true;
    }
    if looks_like_affiliation_block(trimmed) {
        return true;
    }
    let marker_matches_byline = !leading_markers.is_empty()
        && leading_markers
            .iter()
            .any(|m| active_byline_markers.contains(m));
    if last_byline_para.is_some_and(|b| para_idx > b && para_idx <= b.saturating_add(15))
        && marker_matches_byline
    {
        return true;
    }
    para_idx < 30
        && !entered_body
        && (marker_matches_byline || has_address_or_institution_structure(trimmed))
}

fn attr_w_val_matches(
    e: &quick_xml::events::BytesStart<'_>,
    pred: impl FnOnce(&str) -> bool,
) -> bool {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:val"
            && let Ok(val) = wordx_span::decode_attr_value(&attr)
        {
            return pred(val.as_ref());
        }
    }
    false
}

fn scan_top_level_para_xml(
    para_xml: &str,
    mut on_tag: impl FnMut(&str, &quick_xml::events::BytesStart<'_>, bool, usize) -> bool,
) -> bool {
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut p_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut ppr_change_depth = 0usize;
    let mut rpr_change_depth = 0usize;
    let mut del_depth = 0usize;
    let mut run_depth = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qname {
                    "w:p" => p_depth += 1,
                    "w:pPr" if p_depth == 1 => ppr_depth += 1,
                    "w:pPrChange" if p_depth == 1 => ppr_change_depth += 1,
                    "w:rPrChange" if p_depth == 1 => rpr_change_depth += 1,
                    "w:del" | "w:moveFrom" if p_depth == 1 => del_depth += 1,
                    "w:r" if p_depth == 1 && ppr_depth == 0 && del_depth == 0 => run_depth += 1,
                    _ if p_depth == 1
                        && ppr_change_depth == 0
                        && rpr_change_depth == 0
                        && del_depth == 0
                        && on_tag(qname, e, ppr_depth > 0, run_depth) =>
                    {
                        return true;
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 {
                    continue;
                }
                if p_depth == 1
                    && ppr_change_depth == 0
                    && rpr_change_depth == 0
                    && del_depth == 0
                    && on_tag(e.name().as_ref(), e, ppr_depth > 0, run_depth)
                {
                    return true;
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qname {
                    "w:p" => p_depth = p_depth.saturating_sub(1),
                    "w:pPr" if p_depth == 1 => ppr_depth = ppr_depth.saturating_sub(1),
                    "w:pPrChange" if p_depth == 1 => {
                        ppr_change_depth = ppr_change_depth.saturating_sub(1);
                    }
                    "w:rPrChange" if p_depth == 1 => {
                        rpr_change_depth = rpr_change_depth.saturating_sub(1);
                    }
                    "w:del" | "w:moveFrom" if p_depth == 1 => {
                        del_depth = del_depth.saturating_sub(1);
                    }
                    "w:r" if p_depth == 1 && ppr_depth == 0 && del_depth == 0 => {
                        run_depth = run_depth.saturating_sub(1);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    false
}

fn is_body_heading_para(style: Option<&str>, para_xml: Option<&str>) -> bool {
    if let Some(st) = style {
        let sl = st.to_ascii_lowercase();
        if sl.starts_with("title") || sl.starts_with("subtitle") {
            return false;
        }
        if sl.starts_with("heading") {
            return true;
        }
    }
    para_xml.is_some_and(|px| {
        scan_top_level_para_xml(px, |qname, e, in_ppr, _| {
            qname == "w:outlineLvl"
                && in_ppr
                && attr_w_val_matches(e, |v| v.trim().parse::<u8>().is_ok_and(|lvl| lvl < 9))
        })
    })
}

fn ends_with_prose_sentence(para_text: &str) -> bool {
    let t = para_text.trim_end();
    let Some(last) = t.chars().last() else {
        return false;
    };
    if matches!(last, '。' | '？' | '！' | '?' | '!') {
        return true;
    }
    if last != '.' {
        return false;
    }
    let without_dot = t.strip_suffix('.').unwrap_or(t).trim_end();
    let prev_word = without_dot
        .split(|c: char| c.is_whitespace() || c == ',')
        .next_back()
        .unwrap_or("");
    let char_len = prev_word.chars().count();
    !(char_len == 1 && prev_word.chars().all(|c| c.is_ascii_uppercase()))
}

fn is_title_or_heading_style(style: Option<&str>) -> bool {
    style.is_some_and(|st| {
        let sl = st.to_ascii_lowercase();
        sl.starts_with("title")
            || sl.starts_with("subtitle")
            || sl.starts_with("heading")
            || sl.contains("title")
    })
}

fn all_sups_look_like_affiliation_indices(runs: &[RunPiece]) -> bool {
    let mut saw_sup = false;
    for r in runs {
        if !r.is_superscript {
            continue;
        }
        let t = r.text.trim();
        if t.is_empty() {
            continue;
        }
        saw_sup = true;
        if t.contains('[') || t.contains(']') || is_missing_citation_placeholder(t) {
            return false;
        }
        if t.chars().count() > 12 {
            return false;
        }
        for part in t.split(|c: char| {
            matches!(
                c,
                ',' | '，' | ';' | '；' | ' ' | '-' | '\u{2013}' | '\u{2014}' | '\u{2212}'
            ) || is_corresponding_marker(c)
        }) {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            if let Ok(n) = p.parse::<usize>() {
                if n == 0 || n > 25 {
                    return false;
                }
            } else if p.chars().count() == 1
                && p.chars().all(|c| matches!(c, 'a'..='j' | 'A'..='J'))
            {
                // Single-letter affiliation tag (a, b, ...)
            } else {
                return false;
            }
        }
    }
    saw_sup
}

fn is_cjk_personal_name_token(s: &str) -> bool {
    let compact: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    let count = compact.chars().count();
    (2..=4).contains(&count)
        && compact.chars().all(|c| {
            matches!(
                c as u32,
                0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF
            )
        })
}

fn is_latin_personal_name_chunk(s: &str) -> bool {
    const PARTICLES: &[&str] = &[
        "de", "del", "della", "da", "di", "du", "la", "le", "van", "von", "der", "den", "ter",
        "ten", "al", "el", "bin", "ibn",
    ];
    let words: Vec<&str> = s.split_whitespace().filter(|w| !w.is_empty()).collect();
    if words.is_empty() || words.len() > 4 {
        return false;
    }
    let mut has_cap_word = false;
    for w in &words {
        if w.chars()
            .any(|c| c.is_ascii_digit() || matches!(c, ':' | '?' | '!' | '(' | ')' | '[' | ']'))
        {
            return false;
        }
        let clean = w.trim_end_matches('.');
        if clean.is_empty() {
            return false;
        }
        let Some(first) = clean.chars().next() else {
            return false;
        };
        if first.is_uppercase() {
            if !clean
                .chars()
                .all(|c| c.is_alphabetic() || matches!(c, '-' | '\'' | '\u{2019}' | '.'))
            {
                return false;
            }
            has_cap_word = true;
        } else if PARTICLES.contains(&clean.to_ascii_lowercase().as_str()) {
            // Nobiliary particle allowed alongside a capitalized surname.
        } else {
            return false;
        }
    }
    has_cap_word
}

fn strip_edge_conjunction(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower == "and" {
            return "";
        }
        if lower.starts_with("and ") && trimmed.is_char_boundary(4) {
            s = &trimmed[4..];
            continue;
        }
        if lower.ends_with(" and") && trimmed.is_char_boundary(trimmed.len() - 4) {
            s = &trimmed[..trimmed.len() - 4];
            continue;
        }
        return trimmed;
    }
}

fn parse_personal_name_segment(raw: &str) -> Option<usize> {
    let cleaned = strip_edge_conjunction(raw.trim().trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(c, ',' | '，' | '、' | ';' | '；' | '&' | '·')
            || is_corresponding_marker(c)
    }));
    if cleaned.is_empty() {
        return Some(0);
    }
    let normalized = cleaned
        .replace(" and ", ",")
        .replace(" AND ", ",")
        .replace(" And ", ",");
    let mut total = 0usize;
    for part in normalized.split(|c: char| matches!(c, ',' | '，' | '、' | ';' | '；' | '&')) {
        let p = strip_edge_conjunction(
            part.trim()
                .trim_matches(|c: char| is_corresponding_marker(c) || c.is_whitespace()),
        );
        if p.is_empty() {
            continue;
        }
        if contains_cjk_ideograph(p) {
            let ws_tokens: Vec<&str> = p.split_whitespace().collect();
            if ws_tokens.len() == 2
                && ws_tokens
                    .iter()
                    .all(|t| t.chars().count() == 1 && contains_cjk_ideograph(t))
            {
                total += 1;
            } else if ws_tokens.iter().all(|t| is_cjk_personal_name_token(t)) {
                total += ws_tokens.len();
            } else {
                return None;
            }
        } else if is_latin_personal_name_chunk(p) {
            total += 1;
        } else {
            return None;
        }
    }
    Some(total)
}

fn count_personal_names_in_byline(runs: &[RunPiece]) -> Option<usize> {
    let mut total_names = 0usize;
    for r in runs {
        if r.is_superscript {
            continue;
        }
        let n = parse_personal_name_segment(&r.text)?;
        total_names += n;
    }
    (total_names > 0).then_some(total_names)
}

fn is_author_list_paragraph(
    part_name: &str,
    para_idx: usize,
    para_text: &str,
    runs: &[RunPiece],
    seen_body_section: bool,
    prev_non_empty: Option<&wordx_span::ParagraphSpan>,
    next_non_empty: Option<&wordx_span::ParagraphSpan>,
) -> bool {
    if ends_with_prose_sentence(para_text) {
        return false;
    }
    if !all_sups_look_like_affiliation_indices(runs) {
        return false;
    }
    let Some(name_count) = count_personal_names_in_byline(runs) else {
        return false;
    };

    let has_corr_marker = runs
        .iter()
        .any(|r| r.text.chars().any(is_corresponding_marker));

    // Context A: immediately precedes a parenthesized or numbered affiliation block
    // (works in both front matter and post-bibliography English back matter).
    if next_non_empty.is_some_and(|np| looks_like_affiliation_block(&np.plain_text)) {
        return true;
    }

    // Context C: personal-name byline carrying corresponding-author marker (* / † / ‡ / §)
    // anywhere in document.xml (including post-bibliography English back matter).
    if part_name == "word/document.xml" && has_corr_marker {
        return true;
    }

    // Context B: near the front of document.xml (before Abstract/Introduction) or
    // immediately following a Title/Subtitle/Heading paragraph.
    let near_front = part_name == "word/document.xml" && !seen_body_section && para_idx < 30;
    let after_title =
        prev_non_empty.is_some_and(|pp| is_title_or_heading_style(pp.style.as_deref()));
    if (near_front || after_title) && (name_count >= 2 || has_corr_marker || after_title) {
        return true;
    }

    false
}

fn is_ordinal_superscript(sup: &str, preceding_raw: &str) -> bool {
    let lower = sup.to_ascii_lowercase();
    if matches!(lower.as_str(), "st" | "nd" | "rd" | "th") {
        return preceding_raw
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_digit());
    }
    for suf in ["st", "nd", "rd", "th"] {
        if let Some(stem) = lower.strip_suffix(suf) {
            return !stem.is_empty() && stem.chars().all(|c| c.is_ascii_digit());
        }
    }
    false
}

fn has_prose_sup_structure(sup: &str) -> bool {
    let alpha_words = count_alpha_words(sup);
    let has_ws = sup.chars().any(char::is_whitespace);
    let has_clause_punct = sup.chars().any(|c| {
        matches!(
            c,
            ',' | ';'
                | ':'
                | '.'
                | '。'
                | '，'
                | '；'
                | '、'
                | '？'
                | '！'
                | '?'
                | '!'
                | '('
                | ')'
                | '（'
                | '）'
        )
    });
    alpha_words >= 2
        || (has_ws && (alpha_words >= 1 || has_clause_punct))
        || contains_cjk_ideograph(sup)
}

fn is_compact_exponent_token(sup: &str) -> bool {
    let trimmed = sup.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > 8
        || trimmed.chars().any(char::is_whitespace)
        || contains_cjk_ideograph(trimmed)
        || count_alpha_words(trimmed) > 0
    {
        return false;
    }
    let alpha_count = trimmed.chars().filter(|c| c.is_alphabetic()).count();
    alpha_count <= 1
        && trimmed.chars().all(|c| {
            c.is_ascii_digit()
                || c.is_ascii_alphabetic()
                || matches!(c, '−' | '-' | '+' | '.' | '/' | '°' | '·')
        })
}

fn is_compact_marker_sup(sup: &str) -> bool {
    let trimmed = sup.trim();
    !trimmed.is_empty()
        && trimmed.chars().count() <= 8
        && !trimmed.chars().any(char::is_whitespace)
        && count_alpha_words(trimmed) == 0
        && !contains_cjk_ideograph(trimmed)
}

fn is_unit_or_exponent_context(sup: &str, preceding_raw: &str) -> bool {
    if has_prose_sup_structure(sup) {
        return false;
    }
    if sup.starts_with(['−', '-', '+', '°']) {
        return is_compact_exponent_token(sup);
    }
    if sup
        .chars()
        .any(|c| matches!(c, '*' | '†' | '‡' | '§' | '#'))
    {
        return is_compact_marker_sup(sup);
    }
    if is_ordinal_superscript(sup, preceding_raw) {
        return true;
    }
    if let Some(last_ch) = preceding_raw.chars().last() {
        if matches!(last_ch, '^' | '−' | '-' | '×' | '°') {
            return is_compact_exponent_token(sup);
        }
        if !last_ch.is_whitespace() && is_compact_exponent_token(sup) {
            let token_start = preceding_raw
                .rfind(|c: char| {
                    c.is_whitespace() || c.is_ascii_digit() || matches!(c, '(' | '[' | '/' | '·')
                })
                .map_or(0, |idx| {
                    let ch_len = preceding_raw[idx..]
                        .chars()
                        .next()
                        .map_or(1, char::len_utf8);
                    idx + ch_len
                });
            let trailing_unit = &preceding_raw[token_start..];
            if SUPERSCRIPT_UNIT_TOKENS.contains(&trailing_unit) {
                return true;
            }
            if preceding_raw.ends_with("10")
                && !preceding_raw
                    .strip_suffix("10")
                    .and_then(|s| s.chars().last())
                    .is_some_and(|c| c.is_ascii_digit())
                && sup.chars().all(|c| c.is_ascii_digit())
            {
                return true;
            }
        }
    }
    false
}

fn is_missing_citation_placeholder(sup: &str) -> bool {
    let lower = sup.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "xx" | "xxx"
            | "??"
            | "?"
            | "[?]"
            | "[xx]"
            | "[xxx]"
            | "[cite]"
            | "[ref]"
            | "cite?"
            | "ref?"
    ) || lower.starts_with("cite:")
        || lower.starts_with("ref:")
}

fn is_naked_numeric_citation(sup: &str) -> bool {
    let mut inner = sup.trim();
    if let Some(stripped) = inner.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        inner = stripped.trim();
    }
    if inner.is_empty() {
        return false;
    }
    let has_digit = inner.chars().any(|c| c.is_ascii_digit());
    let valid_chars = inner.chars().all(|c| {
        c.is_ascii_digit()
            || matches!(
                c,
                ',' | ';' | ' ' | '-' | '\u{2013}' | '\u{2014}' | '\u{2212}'
            )
    });
    has_digit && valid_chars && !inner.chars().all(|c| c == '0')
}

fn count_alpha_words(text: &str) -> usize {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|tok| tok.chars().filter(|c| c.is_alphabetic()).count() >= 2)
        .count()
}

fn make_para_snippet(para_text: &str, needle: &str) -> String {
    let trimmed = para_text.trim();
    if trimmed.chars().count() <= 110 {
        return trimmed.to_string();
    }
    if let Some(pos) = trimmed.find(needle) {
        let start_byte = trimmed[..pos]
            .char_indices()
            .rev()
            .nth(30)
            .map_or(0, |(idx, _)| idx);
        trimmed[start_byte..].chars().take(110).collect()
    } else {
        trimmed.chars().take(110).collect()
    }
}

/// Evaluates superscript citation and formatting-leak rules on pre-scanned paragraph run pieces.
///
/// Paragraphs must be supplied in the exact order in which their closing `</w:p>` tags appear
/// in `xml`.
pub fn evaluate_superscript_findings_from_runs(
    part_name: &str,
    xml: &str,
    index: &DocumentIndex,
    paragraphs: &[ScannedSupParagraph],
) -> Vec<SuperscriptFinding> {
    let max_idx = index
        .paragraphs
        .iter()
        .map(|p| p.index)
        .max()
        .map_or(0, |m| m + 1);
    let mut para_by_idx: Vec<Option<&wordx_span::ParagraphSpan>> = vec![None; max_idx];
    for p in &index.paragraphs {
        if let Some(slot) = para_by_idx.get_mut(p.index) {
            *slot = Some(p);
        }
    }

    let mut citation_field_spans: Vec<ByteSpan> = index
        .fields
        .iter()
        .filter(|f| {
            f.balanced
                && matches!(
                    classify_instr(&f.instr_text),
                    CitationKind::ZoteroItem
                        | CitationKind::EndNoteCite
                        | CitationKind::MendeleyLegacy
                        | CitationKind::NoteExpressRef
                )
        })
        .map(|f| f.full_span)
        .collect();
    citation_field_spans.extend(index.sdt_citation_spans.iter().copied());

    let mut findings = Vec::new();
    let mut entered_body = false;
    let mut active_byline_markers: HashSet<String> = HashSet::new();
    let mut last_byline_para: Option<usize> = None;

    for ScannedSupParagraph {
        para_idx,
        para_id,
        runs: raw_runs,
    } in paragraphs
    {
        let p_idx = *para_idx;
        let mut coalesced: Vec<RunPiece> = Vec::with_capacity(raw_runs.len());
        for piece in raw_runs {
            if piece.text.is_empty() {
                continue;
            }
            if let Some(last) = coalesced.last_mut()
                && last.is_superscript == piece.is_superscript
            {
                last.text.push_str(&piece.text);
                continue;
            }
            coalesced.push(piece.clone());
        }

        let para_text: String = coalesced.iter().map(|r| r.text.as_str()).collect();
        let trimmed_para = para_text.trim();
        let para_lower = trimmed_para.to_ascii_lowercase();
        let para_meta = para_by_idx.get(p_idx).and_then(|o| *o);
        if part_name == "word/document.xml" && !entered_body {
            let has_cite_field = para_meta.is_some_and(|pm| {
                citation_field_spans
                    .iter()
                    .any(|cf| pm.span.start < cf.end && cf.start < pm.span.end)
            });
            let is_body_heading = p_idx > 0
                && para_meta.is_some_and(|pm| {
                    is_body_heading_para(pm.style.as_deref(), Some(pm.span.slice(xml)))
                });
            let is_parenthesized = (trimmed_para.starts_with('(') && trimmed_para.ends_with(')'))
                || (trimmed_para.starts_with('（') && trimmed_para.ends_with('）'));
            let has_contact = para_lower.contains('@') || para_lower.contains("orcid.org/");
            let is_prose_body_start = !trimmed_para.is_empty()
                && ends_with_prose_sentence(trimmed_para)
                && !is_parenthesized
                && !has_contact
                && !looks_like_affiliation_block(trimmed_para);
            if has_cite_field || is_body_heading || is_prose_body_start {
                entered_body = true;
            }
        }

        if coalesced.iter().all(|r| !r.is_superscript) {
            continue;
        }

        let prev_non_empty = (0..p_idx)
            .rev()
            .take(4)
            .filter_map(|k| para_by_idx.get(k).and_then(|o| *o))
            .find(|p| !p.plain_text.trim().is_empty());
        let next_non_empty = ((p_idx + 1)..para_by_idx.len())
            .take(4)
            .filter_map(|k| para_by_idx.get(k).and_then(|o| *o))
            .find(|p| !p.plain_text.trim().is_empty());

        let is_author = is_author_list_paragraph(
            part_name,
            p_idx,
            trimmed_para,
            &coalesced,
            entered_body,
            prev_non_empty,
            next_non_empty,
        );
        if is_author {
            for tok in extract_byline_markers(&coalesced) {
                active_byline_markers.insert(tok);
            }
            last_byline_para = Some(p_idx);
        }

        let skip_naked_citation = is_author
            || is_affiliation_paragraph(
                p_idx,
                trimmed_para,
                &coalesced,
                entered_body,
                &active_byline_markers,
                last_byline_para,
            );

        let mut preceding = String::new();
        for piece in &coalesced {
            if piece.is_superscript {
                let sup_trim = piece.text.trim();
                if !sup_trim.is_empty() && !is_unit_or_exponent_context(sup_trim, &preceding) {
                    if is_missing_citation_placeholder(sup_trim) {
                        if !skip_naked_citation {
                            findings.push(SuperscriptFinding {
                                kind: SuperscriptIssueKind::NakedCitation,
                                part: part_name.to_string(),
                                para_idx: Some(p_idx),
                                para_id: para_id.clone(),
                                text: sup_trim.to_string(),
                                snippet: make_para_snippet(trimmed_para, sup_trim),
                                reason:
                                    "missing-citation superscript placeholder outside dynamic field"
                                        .to_string(),
                            });
                        }
                    } else if is_naked_numeric_citation(sup_trim) {
                        if !skip_naked_citation {
                            findings.push(SuperscriptFinding {
                                kind: SuperscriptIssueKind::NakedCitation,
                                part: part_name.to_string(),
                                para_idx: Some(p_idx),
                                para_id: para_id.clone(),
                                text: sup_trim.to_string(),
                                snippet: make_para_snippet(trimmed_para, sup_trim),
                                reason:
                                    "naked hardcoded superscript citation outside dynamic field"
                                        .to_string(),
                            });
                        }
                    } else {
                        let non_space_chars =
                            sup_trim.chars().filter(|c| !c.is_whitespace()).count();
                        let alpha_words = count_alpha_words(sup_trim);
                        let boundary_space_leak = alpha_words >= 1
                            && (piece.text.starts_with(char::is_whitespace)
                                || piece.text.ends_with(char::is_whitespace));
                        if non_space_chars >= 12 || alpha_words >= 2 || boundary_space_leak {
                            findings.push(SuperscriptFinding {
                                kind: SuperscriptIssueKind::SuperscriptLeak,
                                part: part_name.to_string(),
                                para_idx: Some(p_idx),
                                para_id: para_id.clone(),
                                text: piece.text.clone(),
                                snippet: make_para_snippet(trimmed_para, sup_trim),
                                reason: format!(
                                    "superscript formatting (<w:vertAlign w:val=\"superscript\"/>) leaked onto prose text ({non_space_chars} chars, {alpha_words} words)"
                                ),
                            });
                        }
                    }
                }
            }
            preceding.push_str(&piece.text);
        }
    }

    findings
}

/// Scans an OOXML text part (`word/document.xml`, `footnotes.xml`, `endnotes.xml`) in a single pass
/// for non-field `<w:vertAlign w:val="superscript"/>` runs indicating hardcoded citations (`NakedCitation`)
struct ActiveSupRun {
    start: usize,
    ignored: bool,
    is_superscript: bool,
    has_note_ref: bool,
    in_wt: bool,
    text: String,
}

struct TxbxStoryState {
    start: usize,
    prev_fld_simple_depth: usize,
    prev_math_depth: usize,
}

/// Streaming event-driven XML scanner that collects [`ScannedSupParagraph`] records
/// from an OOXML story part so callers can fold superscript run collection into a
/// single shared `quick_xml::Reader` pass.
pub struct SuperscriptXmlScanner {
    balanced_fields: BalancedFieldSpanIndex,
    scanned_paragraphs: Vec<ScannedSupParagraph>,
    next_para_idx: usize,
    para_stack: Vec<(usize, Option<String>, Vec<RunPiece>)>,
    fallback_depth: usize,
    ppr_depth: usize,
    rpr_change_depth: usize,
    math_depth: usize,
    del_depth: usize,
    fld_simple_depth: usize,
    txbx_story_stack: Vec<TxbxStoryState>,
    run_stack: Vec<ActiveSupRun>,
}

impl SuperscriptXmlScanner {
    /// Creates a new streaming superscript run scanner for `index`.
    pub fn new(index: &DocumentIndex) -> Self {
        Self {
            balanced_fields: BalancedFieldSpanIndex::new(index),
            scanned_paragraphs: Vec::with_capacity(index.paragraphs.len()),
            next_para_idx: 0,
            para_stack: Vec::new(),
            fallback_depth: 0,
            ppr_depth: 0,
            rpr_change_depth: 0,
            math_depth: 0,
            del_depth: 0,
            fld_simple_depth: 0,
            txbx_story_stack: Vec::new(),
            run_stack: Vec::new(),
        }
    }

    fn push_non_sup_barrier(&mut self) {
        if let Some((_, _, runs)) = self.para_stack.last_mut()
            && runs
                .last()
                .is_some_and(|r| r.is_superscript || !r.text.ends_with(char::is_whitespace))
        {
            runs.push(RunPiece {
                text: " ".to_string(),
                is_superscript: false,
            });
        }
    }

    /// Consumes a single `quick_xml` event along with its byte span `[ev_start, ev_end)`.
    pub fn on_event(&mut self, ev: &Event<'_>, ev_start: usize, ev_end: usize) {
        match ev {
            Event::Start(e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    self.fallback_depth += 1;
                    return;
                }
                if self.fallback_depth > 0 {
                    return;
                }
                match qn.as_ref() {
                    "w:p" => {
                        let p_idx = self.next_para_idx;
                        self.next_para_idx += 1;
                        let mut p_id = None;
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == "paraId"
                                && let Ok(decoded) = wordx_span::decode_attr_value(&attr)
                            {
                                let t = decoded.trim();
                                if !t.is_empty() {
                                    p_id = Some(t.to_string());
                                }
                            }
                        }
                        self.para_stack.push((p_idx, p_id, Vec::new()));
                    }
                    "w:pPr" if !self.para_stack.is_empty() => self.ppr_depth += 1,
                    "w:rPrChange" => self.rpr_change_depth += 1,
                    "m:oMath" | "m:oMathPara" => {
                        if self.ppr_depth == 0 && self.del_depth == 0 {
                            self.push_non_sup_barrier();
                        }
                        self.math_depth += 1;
                    }
                    "w:drawing" if self.ppr_depth == 0 && self.del_depth == 0 => {
                        self.push_non_sup_barrier();
                    }
                    "w:del" | "w:moveFrom" if self.ppr_depth == 0 => self.del_depth += 1,
                    "w:txbxContent" => {
                        self.txbx_story_stack.push(TxbxStoryState {
                            start: ev_start,
                            prev_fld_simple_depth: self.fld_simple_depth,
                            prev_math_depth: self.math_depth,
                        });
                        self.fld_simple_depth = 0;
                        self.math_depth = 0;
                    }
                    "w:fldSimple" => self.fld_simple_depth += 1,
                    "w:r" => {
                        self.run_stack.push(ActiveSupRun {
                            start: ev_start,
                            ignored: self.ppr_depth > 0 || self.del_depth > 0,
                            is_superscript: false,
                            has_note_ref: false,
                            in_wt: false,
                            text: String::new(),
                        });
                    }
                    "w:vertAlign"
                        if self.ppr_depth == 0
                            && self.del_depth == 0
                            && self.rpr_change_depth == 0
                            && self.math_depth == 0 =>
                    {
                        if let Some(r) = self.run_stack.last_mut().filter(|r| !r.ignored)
                            && attr_w_val_matches(e, |v| {
                                v.trim().eq_ignore_ascii_case("superscript")
                            })
                        {
                            r.is_superscript = true;
                        }
                    }
                    "w:footnoteReference" | "w:endnoteReference" => {
                        if let Some(r) = self.run_stack.last_mut().filter(|r| !r.ignored) {
                            r.has_note_ref = true;
                        }
                    }
                    "w:fldChar" => {
                        if self.ppr_depth == 0 && self.del_depth == 0 {
                            self.push_non_sup_barrier();
                        }
                    }
                    "w:t" if self.ppr_depth == 0 && self.del_depth == 0 => {
                        if let Some(r) = self.run_stack.last_mut().filter(|r| !r.ignored) {
                            r.in_wt = true;
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(e) => {
                if self.fallback_depth > 0 {
                    return;
                }
                match e.name().as_ref() {
                    "w:p" => {
                        self.next_para_idx += 1;
                    }
                    "m:oMath" | "m:oMathPara" | "w:drawing"
                        if self.ppr_depth == 0 && self.del_depth == 0 =>
                    {
                        self.push_non_sup_barrier();
                    }
                    "w:vertAlign"
                        if self.ppr_depth == 0
                            && self.del_depth == 0
                            && self.rpr_change_depth == 0
                            && self.math_depth == 0 =>
                    {
                        if let Some(r) = self.run_stack.last_mut().filter(|r| !r.ignored)
                            && attr_w_val_matches(e, |v| {
                                v.trim().eq_ignore_ascii_case("superscript")
                            })
                        {
                            r.is_superscript = true;
                        }
                    }
                    "w:footnoteReference" | "w:endnoteReference" => {
                        if let Some(r) = self.run_stack.last_mut().filter(|r| !r.ignored) {
                            r.has_note_ref = true;
                        }
                    }
                    "w:fldChar" if self.ppr_depth == 0 && self.del_depth == 0 => {
                        self.push_non_sup_barrier();
                    }
                    _ => {}
                }
            }
            Event::Text(e) if self.fallback_depth == 0 && self.del_depth == 0 => {
                if let Some(r) = self.run_stack.last_mut().filter(|r| !r.ignored && r.in_wt) {
                    r.text.push_str(&e.xml10_content());
                }
            }
            Event::CData(e) if self.fallback_depth == 0 && self.del_depth == 0 => {
                if let Some(r) = self.run_stack.last_mut().filter(|r| !r.ignored && r.in_wt) {
                    r.text.push_str(e.as_ref());
                }
            }
            Event::GeneralRef(e) if self.fallback_depth == 0 && self.del_depth == 0 => {
                if let Some(r) = self.run_stack.last_mut().filter(|r| !r.ignored && r.in_wt)
                    && let Ok(t) = wordx_span::decode_general_ref(e)
                {
                    r.text.push_str(&t);
                }
            }
            Event::End(e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    self.fallback_depth = self.fallback_depth.saturating_sub(1);
                    return;
                }
                if self.fallback_depth > 0 {
                    return;
                }
                match qn.as_ref() {
                    "w:t" => {
                        if let Some(r) = self.run_stack.last_mut() {
                            r.in_wt = false;
                        }
                    }
                    "w:r" => {
                        if let Some(r) = self.run_stack.pop()
                            && !r.ignored
                            && !r.text.is_empty()
                        {
                            let run_end = ev_end;
                            let txbx_start = self.txbx_story_stack.last().map(|s| s.start);
                            let in_balanced_field = self
                                .balanced_fields
                                .contains_run(r.start, run_end, txbx_start);
                            let is_sup = r.is_superscript
                                && !in_balanced_field
                                && self.fld_simple_depth == 0
                                && self.math_depth == 0
                                && !r.has_note_ref;
                            if let Some((_, _, runs)) = self.para_stack.last_mut() {
                                runs.push(RunPiece {
                                    text: r.text,
                                    is_superscript: is_sup,
                                });
                            }
                        }
                    }
                    "w:fldSimple" => {
                        self.fld_simple_depth = self.fld_simple_depth.saturating_sub(1);
                    }
                    "w:txbxContent" => {
                        if let Some(prev) = self.txbx_story_stack.pop() {
                            self.fld_simple_depth = prev.prev_fld_simple_depth;
                            self.math_depth = prev.prev_math_depth;
                        }
                    }
                    "w:pPr" if !self.para_stack.is_empty() => {
                        self.ppr_depth = self.ppr_depth.saturating_sub(1);
                    }
                    "w:rPrChange" => {
                        self.rpr_change_depth = self.rpr_change_depth.saturating_sub(1);
                    }
                    "m:oMath" | "m:oMathPara" => {
                        self.math_depth = self.math_depth.saturating_sub(1);
                    }
                    "w:drawing" if self.ppr_depth == 0 && self.del_depth == 0 => {
                        self.push_non_sup_barrier();
                    }
                    "w:del" | "w:moveFrom" if self.ppr_depth == 0 => {
                        self.del_depth = self.del_depth.saturating_sub(1);
                    }
                    "w:p" => {
                        if let Some((para_idx, para_id, runs)) = self.para_stack.pop() {
                            self.scanned_paragraphs.push(ScannedSupParagraph {
                                para_idx,
                                para_id,
                                runs,
                            });
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// Consumes the scanner and returns the collected paragraphs.
    pub fn finish(self) -> Vec<ScannedSupParagraph> {
        self.scanned_paragraphs
    }
}

/// Scans an OOXML story part for naked superscript citations (`NakedSuperscriptCitation`)
/// or accidental superscript formatting leakage (`SuperscriptLeak`).
pub fn scan_superscript_findings_in_part(
    part_name: &str,
    xml: &str,
    index: &DocumentIndex,
) -> Vec<SuperscriptFinding> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut scanner = SuperscriptXmlScanner::new(index);

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event();
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Ok(Event::Eof) | Err(_) => break,
            Ok(ev) => scanner.on_event(&ev, ev_start, ev_end),
        }
    }

    let scanned_paragraphs = scanner.finish();
    evaluate_superscript_findings_from_runs(part_name, xml, index, &scanned_paragraphs)
}

fn is_bibliography_kind(kind: CitationKind) -> bool {
    matches!(
        kind,
        CitationKind::ZoteroBibl | CitationKind::EndNoteReflist | CitationKind::NoteExpressBib
    )
}

fn revision_overlap_reason(manager: &str, in_revision: bool, touches_internal_rev: bool) -> String {
    if in_revision && touches_internal_rev {
        format!(
            "{manager} citation overlaps enclosing and internal <w:ins>/<w:del> Track Changes markup"
        )
    } else if in_revision {
        format!("{manager} citation resides inside <w:ins>/<w:del> Track Changes markup")
    } else {
        format!("{manager} citation contains internal <w:ins>/<w:del> Track Changes markup")
    }
}

fn audit_zotero_preferences_with_locale(
    custom_xml: Option<&str>,
    zotero_items_count: usize,
    zotero_bibs_count: usize,
) -> (bool, Option<String>, Option<String>, Vec<AuditPrefIssue>) {
    let mut issues = Vec::new();
    let has_zotero_fields = zotero_items_count + zotero_bibs_count > 0;
    let has_bib_field = zotero_bibs_count > 0;

    match read_zotero_prefs(custom_xml) {
        Err(e) => {
            issues.push(AuditPrefIssue {
                kind: "corrupt_zotero_prefs".to_string(),
                message: format!("Failed to parse ZOTERO_PREF_* metadata: {e}"),
            });
            (false, None, None, issues)
        }
        Ok(None) => {
            if has_zotero_fields {
                issues.push(AuditPrefIssue {
                    kind: "missing_zotero_prefs".to_string(),
                    message: "Document contains live Zotero fields but docProps/custom.xml has no ZOTERO_PREF_* settings".to_string(),
                });
            }
            (false, None, None, issues)
        }
        Ok(Some(prefs)) => {
            let style_id = prefs
                .style_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let locale = prefs
                .locale
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            if has_zotero_fields && style_id.is_none() {
                issues.push(AuditPrefIssue {
                    kind: "missing_style_id".to_string(),
                    message: "ZOTERO_PREF_* is missing a CSL <style id=\"...\"/> selection"
                        .to_string(),
                });
            }

            if has_bib_field && prefs.has_bibliography == Some(false) {
                issues.push(AuditPrefIssue {
                    kind: "has_bibliography_mismatch".to_string(),
                    message: "Document contains ADDIN ZOTERO_BIBL field(s), but ZOTERO_PREF_* reports hasBibliography=\"0\"".to_string(),
                });
            } else if !has_bib_field && prefs.has_bibliography == Some(true) {
                issues.push(AuditPrefIssue {
                    kind: "has_bibliography_mismatch".to_string(),
                    message: "ZOTERO_PREF_* reports hasBibliography=\"1\", but no ADDIN ZOTERO_BIBL field was found in scanned parts".to_string(),
                });
            }

            if has_zotero_fields
                && prefs
                    .field_type
                    .as_deref()
                    .is_some_and(|ft| ft.eq_ignore_ascii_case("Bookmark"))
            {
                issues.push(AuditPrefIssue {
                    kind: "field_type_bookmark".to_string(),
                    message: "ZOTERO_PREF_* specifies fieldType=\"Bookmark\" while document uses live Word fields".to_string(),
                });
            }

            (true, style_id, locale, issues)
        }
    }
}

#[derive(Default)]
struct DuplicateWorkBucket {
    item_keys: BTreeSet<String>,
    field_ids: BTreeSet<String>,
    titles: BTreeSet<String>,
}

#[derive(Default)]
struct DuplicateWorkTracker {
    by_doi: BTreeMap<String, DuplicateWorkBucket>,
    by_title_year: BTreeMap<String, DuplicateWorkBucket>,
}

impl DuplicateWorkTracker {
    fn record(
        &mut self,
        item_key: &str,
        location: &CitationLocation,
        doi: Option<&str>,
        title: Option<&str>,
        year: Option<&str>,
    ) {
        if item_key.is_empty() {
            return;
        }
        let field_label = location.citation_id.clone().unwrap_or_else(|| {
            format!(
                "{}#{}",
                location.part,
                location
                    .field_index
                    .map_or_else(|| "?".to_string(), |i| i.to_string())
            )
        });
        if let Some(raw_doi) = doi {
            let norm = normalize_doi_value(raw_doi);
            if !norm.is_empty() {
                let bucket = self.by_doi.entry(norm).or_default();
                bucket.item_keys.insert(item_key.to_string());
                bucket.field_ids.insert(field_label.clone());
                if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
                    bucket.titles.insert(t.to_string());
                }
            }
        }
        if let (Some(raw_title), Some(raw_year)) = (title, year) {
            let norm_title = normalize_title_for_dedup(raw_title);
            let norm_year = raw_year.trim();
            if !norm_title.is_empty() && !norm_year.is_empty() {
                let key = format!("{norm_title}::{norm_year}");
                let bucket = self.by_title_year.entry(key).or_default();
                bucket.item_keys.insert(item_key.to_string());
                bucket.field_ids.insert(field_label);
                let trimmed_t = raw_title.trim();
                if !trimmed_t.is_empty() {
                    bucket.titles.insert(trimmed_t.to_string());
                }
            }
        }
    }

    fn into_reports(self) -> Vec<DuplicateBibliographyWork> {
        let mut out = Vec::new();
        let mut reported_key_sets: HashSet<Vec<String>> = HashSet::new();

        for (doi, bucket) in self.by_doi {
            if bucket.item_keys.len() >= 2 {
                let item_keys: Vec<String> = bucket.item_keys.into_iter().collect();
                reported_key_sets.insert(item_keys.clone());
                out.push(DuplicateBibliographyWork {
                    canonical_reason: "same_normalized_doi".to_string(),
                    normalized_match: doi,
                    item_keys,
                    field_ids: bucket.field_ids.into_iter().collect(),
                    titles: bucket.titles.into_iter().collect(),
                });
            }
        }

        for (title_year, bucket) in self.by_title_year {
            if bucket.item_keys.len() >= 2 {
                let item_keys: Vec<String> = bucket.item_keys.into_iter().collect();
                if reported_key_sets.contains(&item_keys) {
                    continue;
                }
                out.push(DuplicateBibliographyWork {
                    canonical_reason: "same_title_and_year".to_string(),
                    normalized_match: title_year,
                    item_keys,
                    field_ids: bucket.field_ids.into_iter().collect(),
                    titles: bucket.titles.into_iter().collect(),
                });
            }
        }

        out
    }
}

fn normalize_title_for_dedup(raw: &str) -> String {
    let stripped = crate::bib_sync::strip_csl_inline_html(raw);
    let mut out = String::with_capacity(stripped.len());
    let mut prev_space = true;
    for ch in stripped.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    out.trim().to_string()
}

fn is_placeholder_pdf_title(title: &str) -> bool {
    let trimmed = title.trim();
    let Some((stem, ext)) = trimmed.rsplit_once('.') else {
        return false;
    };
    ext.eq_ignore_ascii_case("pdf") && !stem.trim().is_empty()
}

#[derive(Default)]
struct MetadataHygieneTracker {
    cjk_creators: BTreeMap<(String, String, String), CjkUnsplitCreatorWarning>,
    pdf_titles: BTreeMap<(String, String), PlaceholderPdfTitleWarning>,
}

impl MetadataHygieneTracker {
    #[allow(clippy::too_many_arguments)]
    fn record_pdf_title_if_placeholder(
        &mut self,
        identity: &str,
        resolved_key: &str,
        uri: &str,
        title: &str,
        source: &str,
        location: Option<&CitationLocation>,
    ) {
        if !is_placeholder_pdf_title(title) {
            return;
        }
        let entry = self
            .pdf_titles
            .entry((identity.to_string(), title.to_ascii_lowercase()))
            .or_insert_with(|| PlaceholderPdfTitleWarning {
                item_key: resolved_key.to_string(),
                uri: uri.to_string(),
                title: title.to_string(),
                source: source.to_string(),
                locations: Vec::new(),
                reason: "bibliographic title appears to be an unresolved .pdf filename placeholder"
                    .to_string(),
            });
        if entry.source != source {
            entry.source = "cited_and_library".to_string();
        }
        if entry.uri.is_empty() && !uri.is_empty() {
            entry.uri = uri.to_string();
        }
        if let Some(loc) = location
            && !entry.locations.contains(loc)
        {
            entry.locations.push(loc.clone());
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_unsplit_cjk_warning(
        &mut self,
        identity: &str,
        resolved_key: &str,
        uri: &str,
        role: &str,
        family: &str,
        resolved_title: Option<&str>,
        source: &str,
        location: Option<&CitationLocation>,
        reason: &str,
    ) {
        let entry = self
            .cjk_creators
            .entry((identity.to_string(), role.to_string(), family.to_string()))
            .or_insert_with(|| CjkUnsplitCreatorWarning {
                item_key: resolved_key.to_string(),
                uri: uri.to_string(),
                role: role.to_string(),
                family: family.to_string(),
                title: resolved_title.map(str::to_string),
                source: source.to_string(),
                locations: Vec::new(),
                reason: reason.to_string(),
            });
        if entry.source != source {
            entry.source = "cited_and_library".to_string();
        }
        if entry.uri.is_empty() && !uri.is_empty() {
            entry.uri = uri.to_string();
        }
        if entry.title.is_none() && resolved_title.is_some() {
            entry.title = resolved_title.map(str::to_string);
        }
        if let Some(loc) = location
            && !entry.locations.contains(loc)
        {
            entry.locations.push(loc.clone());
        }
    }

    fn record_endnote_field(&mut self, field: &wordx_span::FieldSpan, location: &CitationLocation) {
        let Ok(parsed) = crate::endnote::parse_endnote_en_cite_field(
            &field.instr_text,
            field.fld_data.as_deref(),
        ) else {
            return;
        };
        for cite in &parsed.cites {
            let rec_num = cite.effective_rec_num().unwrap_or("");
            let identity = if !rec_num.is_empty() {
                format!("endnote:{rec_num}")
            } else {
                format!(
                    "endnote:{}:{}",
                    cite.author.as_deref().unwrap_or(""),
                    cite.year.as_deref().unwrap_or("")
                )
            };
            let resolved_key = if !rec_num.is_empty() {
                format!("endnote:{rec_num}")
            } else {
                identity.clone()
            };
            let uri = if !rec_num.is_empty() {
                format!("urn:wordx:endnote:{rec_num}")
            } else {
                String::new()
            };
            let resolved_title = cite
                .record
                .as_ref()
                .and_then(|r| r.title.as_deref())
                .map(crate::bib_sync::strip_csl_inline_html)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());

            if let Some(ref title) = resolved_title {
                self.record_pdf_title_if_placeholder(
                    &identity,
                    &resolved_key,
                    &uri,
                    title,
                    "cited_item_data",
                    Some(location),
                );
            }

            let raw_authors: Vec<&str> = cite
                .record
                .as_ref()
                .map(|r| r.authors.iter().map(String::as_str).collect::<Vec<_>>())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| cite.author.as_deref().into_iter().collect());

            for raw_author in raw_authors {
                let trimmed = raw_author.trim();
                if is_unsplit_cjk_personal_name(trimmed) {
                    self.record_unsplit_cjk_warning(
                        &identity,
                        &resolved_key,
                        &uri,
                        "author",
                        trimmed,
                        resolved_title.as_deref(),
                        "cited_item_data",
                        Some(location),
                        "unsplit 2-4 char CJK personal name in EndNote author metadata",
                    );
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_csl_metadata(
        &mut self,
        identity: &str,
        item_key: &str,
        uri: &str,
        csl_obj: &Value,
        fallback_title: Option<&str>,
        source: &str,
        location: Option<&CitationLocation>,
    ) {
        let resolved_key = if item_key.is_empty() {
            identity.to_string()
        } else {
            item_key.to_string()
        };
        let resolved_title = csl_obj
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| fallback_title.map(str::trim).filter(|s| !s.is_empty()))
            .map(str::to_string);

        if let Some(ref title) = resolved_title {
            self.record_pdf_title_if_placeholder(
                identity,
                &resolved_key,
                uri,
                title,
                source,
                location,
            );
        }

        for role in ["author", "editor", "translator"] {
            let Some(arr) = csl_obj.get(role).and_then(|v| v.as_array()) else {
                continue;
            };
            for creator in arr {
                let Some(obj) = creator.as_object() else {
                    continue;
                };
                let Some(family) = obj
                    .get("family")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let has_given = obj
                    .get("given")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty());
                let has_literal = obj
                    .get("literal")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty());
                let has_name = obj
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .is_some_and(|s| !s.is_empty());
                if !has_given && !has_literal && !has_name && is_unsplit_cjk_personal_name(family) {
                    self.record_unsplit_cjk_warning(
                        identity,
                        &resolved_key,
                        uri,
                        role,
                        family,
                        resolved_title.as_deref(),
                        source,
                        location,
                        "unsplit 2-4 char CJK personal name stored in \"family\" without \"given\" or \"literal\"",
                    );
                }
            }
        }
    }

    fn into_reports(
        self,
    ) -> (
        Vec<CjkUnsplitCreatorWarning>,
        Vec<PlaceholderPdfTitleWarning>,
    ) {
        (
            self.cjk_creators.into_values().collect(),
            self.pdf_titles.into_values().collect(),
        )
    }
}

fn extract_original_var_keys(csl: &Value) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    if let Some(obj) = csl.as_object() {
        for (k, v) in obj {
            let k_lower = k.to_ascii_lowercase();
            if k_lower.starts_with("original-") {
                let non_empty = match v {
                    Value::String(s) => !s.trim().is_empty(),
                    Value::Array(a) => !a.is_empty(),
                    Value::Object(o) => !o.is_empty(),
                    Value::Null => false,
                    Value::Bool(_) | Value::Number(_) => true,
                };
                if non_empty {
                    keys.insert(k_lower);
                }
            }
        }
    }
    for field in ["note", "extra"] {
        if let Some(raw) = csl.get(field).and_then(|v| v.as_str()) {
            let parsed = parse_zotero_extra(raw);
            for (k, v) in parsed.csl_vars {
                let k_lower = k.to_ascii_lowercase();
                if k_lower.starts_with("original-") && !v.trim().is_empty() {
                    keys.insert(k_lower);
                }
            }
        }
    }
    keys
}

fn extract_author_surnames_for_drift(csl: &Value) -> Vec<String> {
    let Some(arr) = csl.get("author").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|creator| {
            creator
                .get("family")
                .and_then(|v| v.as_str())
                .or_else(|| creator.get("literal").and_then(|v| v.as_str()))
                .or_else(|| creator.get("name").and_then(|v| v.as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .collect()
}

fn detect_db_uri_drift_reasons(embedded: &Value, live_csl: &Value) -> Vec<String> {
    let mut reasons = Vec::new();

    // (a1) Embedded itemData carries language missing from live Zotero DB.
    let emb_lang = embedded
        .get("language")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let live_lang = live_csl
        .get("language")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(lang) = emb_lang
        && live_lang.is_none()
    {
        reasons.push(format!(
            "embedded itemData has language '{lang}' missing from live Zotero DB"
        ));
    }

    // (a2) Embedded itemData carries original-* metadata in note/extra/top-level missing from live DB.
    let emb_orig = extract_original_var_keys(embedded);
    let live_orig = extract_original_var_keys(live_csl);
    let missing_orig: Vec<&str> = emb_orig
        .difference(&live_orig)
        .map(String::as_str)
        .collect();
    if !missing_orig.is_empty() {
        reasons.push(format!(
            "embedded itemData has {} missing from live Zotero DB",
            missing_orig.join(", ")
        ));
    }

    // (b) Author count or surname casing diverges between live DB and embedded itemData.
    let emb_authors = extract_author_surnames_for_drift(embedded);
    let live_authors = extract_author_surnames_for_drift(live_csl);
    if !emb_authors.is_empty() || !live_authors.is_empty() {
        if emb_authors.len() != live_authors.len() {
            reasons.push(format!(
                "author count diverges (embedded={} vs live DB={})",
                emb_authors.len(),
                live_authors.len()
            ));
        } else {
            for (ea, la) in emb_authors.iter().zip(live_authors.iter()) {
                if ea != la && ea.to_lowercase() == la.to_lowercase() {
                    reasons.push(format!(
                        "author surname casing diverges (embedded='{ea}' vs live DB='{la}')"
                    ));
                    break;
                }
            }
        }
    }

    reasons
}

#[allow(clippy::too_many_arguments)]
fn inspect_zotero_citation_items(
    val: &Value,
    location: &CitationLocation,
    library_checked: bool,
    check_db_uri_drift: bool,
    lib_by_uri: &HashMap<&str, &BibEntry>,
    lib_by_key: &HashMap<&str, &BibEntry>,
    unique_cited_identities: &mut HashSet<String>,
    cited_keys: &mut HashSet<String>,
    cited_uris: &mut HashSet<String>,
    missing_map: &mut BTreeMap<String, MissingCitedItem>,
    stale_map: &mut BTreeMap<String, StaleCitedItem>,
    db_uri_drift_map: &mut BTreeMap<(String, String), AuditFinding>,
    dup_work_tracker: &mut DuplicateWorkTracker,
    hygiene_tracker: &mut MetadataHygieneTracker,
    lang_tracker: &mut LanguageAuditTracker,
    bib_crosscheck: &mut BibCrossCheckTracker,
    display_text: &str,
) {
    let Some(items) = val.get("citationItems").and_then(|v| v.as_array()) else {
        return;
    };

    let display_numeric_indices = parse_numeric_citation_indices(display_text);

    for item in items {
        let uris: Vec<&str> = item
            .get("uris")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|u| u.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();

        let primary_uri = uris.first().copied().unwrap_or("");
        let primary_key = uris
            .iter()
            .find_map(|u| extract_item_key_from_uri(u))
            .or_else(|| {
                item.get("id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("");

        if !primary_key.is_empty() {
            cited_keys.insert(primary_key.to_string());
        }
        for u in &uris {
            cited_uris.insert((*u).to_string());
            if let Some(k) = extract_item_key_from_uri(u) {
                cited_keys.insert(k.to_string());
            }
        }

        let numeric_id_fallback = item
            .get("id")
            .and_then(|v| v.as_i64())
            .map(|n| n.to_string());
        let identity = if !primary_key.is_empty() {
            primary_key.to_string()
        } else if !primary_uri.is_empty() {
            primary_uri.to_string()
        } else {
            if let Some(ref num_id) = numeric_id_fallback {
                let item_data = item.get("itemData");
                bib_crosscheck.record_zotero_item(
                    &format!("id:{num_id}"),
                    None,
                    None,
                    item_data,
                    &display_numeric_indices,
                    location,
                );
            }
            continue;
        };
        unique_cited_identities.insert(identity.clone());

        let matched = uris
            .iter()
            .find_map(|u| lib_by_uri.get(u).copied())
            .or_else(|| {
                uris.iter()
                    .filter_map(|u| extract_item_key_from_uri(u))
                    .find_map(|k| lib_by_key.get(k).copied())
            })
            .or_else(|| {
                if !primary_key.is_empty() {
                    lib_by_key.get(primary_key).copied()
                } else {
                    None
                }
            });

        let item_data = item.get("itemData");
        if let Some(data) = item_data {
            hygiene_tracker.record_csl_metadata(
                &identity,
                primary_key,
                primary_uri,
                data,
                None,
                "cited_item_data",
                Some(location),
            );
            lang_tracker.record_cited_item(&identity, primary_key, data, location);
        }
        bib_crosscheck.record_zotero_item(
            &identity,
            if primary_key.is_empty() {
                None
            } else {
                Some(primary_key)
            },
            if primary_uri.is_empty() {
                None
            } else {
                Some(primary_uri)
            },
            item_data,
            &display_numeric_indices,
            location,
        );
        let embedded_title = item_data
            .and_then(|d| d.get("title"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let embedded_year = item_data.and_then(extract_csl_year);
        let embedded_doi = item_data
            .and_then(|d| d.get("DOI"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let eff_doi = embedded_doi.or_else(|| {
            matched
                .and_then(|e| e.csl_json.get("DOI"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
        let eff_title = embedded_title.clone().or_else(|| {
            matched
                .map(|e| e.title.trim().to_string())
                .filter(|s| !s.is_empty())
        });
        let eff_year = embedded_year.clone().or_else(|| {
            matched
                .map(|e| e.year.trim().to_string())
                .filter(|s| !s.is_empty())
        });
        dup_work_tracker.record(
            &identity,
            location,
            eff_doi.as_deref(),
            eff_title.as_deref(),
            eff_year.as_deref(),
        );

        if !library_checked {
            continue;
        }

        match matched {
            None => {
                let entry = missing_map
                    .entry(identity)
                    .or_insert_with(|| MissingCitedItem {
                        key: primary_key.to_string(),
                        uri: primary_uri.to_string(),
                        title: embedded_title.clone(),
                        locations: Vec::new(),
                    });
                if entry.title.is_none() && embedded_title.is_some() {
                    entry.title = embedded_title;
                }
                entry.locations.push(location.clone());
            }
            Some(lib_entry) => {
                if !lib_entry.key.is_empty() {
                    cited_keys.insert(lib_entry.key.clone());
                }
                if !lib_entry.uri.is_empty() {
                    cited_uris.insert(lib_entry.uri.clone());
                }

                let mut reasons = Vec::new();
                if let Some(ref emb_t) = embedded_title {
                    let lib_t = lib_entry.title.trim();
                    if !lib_t.is_empty() && normalize_ws(emb_t) != normalize_ws(lib_t) {
                        reasons.push(format!(
                            "title mismatch (document='{}' vs library='{}')",
                            emb_t, lib_t
                        ));
                    }
                }
                if let Some(ref emb_y) = embedded_year {
                    let lib_y = lib_entry.year.trim();
                    if !lib_y.is_empty() && emb_y != lib_y {
                        reasons.push(format!(
                            "year mismatch (document='{}' vs library='{}')",
                            emb_y, lib_y
                        ));
                    }
                }

                if !reasons.is_empty() {
                    let stale =
                        stale_map
                            .entry(lib_entry.key.clone())
                            .or_insert_with(|| StaleCitedItem {
                                key: lib_entry.key.clone(),
                                uri: lib_entry.uri.clone(),
                                embedded_title: embedded_title.clone(),
                                library_title: lib_entry.title.clone(),
                                embedded_year: embedded_year.clone(),
                                library_year: lib_entry.year.clone(),
                                reasons: Vec::new(),
                                locations: Vec::new(),
                            });
                    for r in reasons {
                        if !stale.reasons.contains(&r) {
                            stale.reasons.push(r);
                        }
                    }
                    stale.locations.push(location.clone());
                }

                if check_db_uri_drift
                    && let Some(emb_data) = item_data
                    && let Some(live_uri) = uris.iter().copied().find(|u| is_live_zotero_uri(u))
                {
                    let drift_reasons = detect_db_uri_drift_reasons(emb_data, &lib_entry.csl_json);
                    if !drift_reasons.is_empty() {
                        let resolved_key = if primary_key.is_empty() {
                            lib_entry.key.clone()
                        } else {
                            primary_key.to_string()
                        };
                        let resolved_title = embedded_title.clone().or_else(|| {
                            (!lib_entry.title.is_empty()).then(|| lib_entry.title.clone())
                        });
                        let suggested = rewrite_live_zotero_uri_to_local(live_uri);
                        db_uri_drift_map
                            .entry((identity.clone(), live_uri.to_string()))
                            .or_insert_with(|| AuditFinding {
                                code: "ZOTERO_DB_URI_DRIFT".to_string(),
                                severity: "warning".to_string(),
                                part: location.part.clone(),
                                para_idx: location.para_idx,
                                field_index: location.field_index,
                                citation_id: location.citation_id.clone(),
                                item_key: Some(resolved_key.clone()),
                                title: resolved_title,
                                current_value: Some(live_uri.to_string()),
                                suggested_value: suggested,
                                message: format!(
                                    "Cited item '{resolved_key}' binds live Zotero URI '{live_uri}' whose DB record diverges from embedded itemData ({}); Zotero Refresh may overwrite embedded metadata",
                                    drift_reasons.join("; ")
                                ),
                            });
                    }
                }
            }
        }
    }
}

fn extract_item_key_from_uri(uri: &str) -> Option<&str> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("urn:") {
        trimmed.rsplit(':').next().filter(|s| !s.is_empty())
    } else {
        trimmed.rsplit('/').next().filter(|s| !s.is_empty())
    }
}

fn extract_csl_year(item_data: &Value) -> Option<String> {
    let issued = item_data.get("issued")?;
    if let Some(first_part) = issued
        .get("date-parts")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|row| row.as_array())
        .and_then(|row| row.first())
    {
        if let Some(n) = first_part.as_i64() {
            return Some(n.to_string());
        }
        if let Some(s) = first_part.as_str()
            && let Some(y) = extract_4digit_year(s)
        {
            return Some(y);
        }
    }
    issued
        .get("literal")
        .and_then(|v| v.as_str())
        .and_then(extract_4digit_year)
}

fn extract_4digit_year(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    for i in 0..=bytes.len().saturating_sub(4) {
        let slice = &bytes[i..i + 4];
        if slice.iter().all(|b| b.is_ascii_digit()) {
            let s = std::str::from_utf8(slice).ok()?;
            if s.starts_with("19") || s.starts_with("20") || s.starts_with("18") {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn normalize_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn collect_sdt_enclosing_revisions(xml: &str, sdt_spans: &[ByteSpan]) -> Vec<bool> {
    let start_to_idx: HashMap<usize, usize> = sdt_spans
        .iter()
        .enumerate()
        .map(|(idx, s)| (s.start, idx))
        .collect();
    let mut out = vec![false; sdt_spans.len()];
    let mut reader = Reader::from_str(xml);
    let mut ins_depth = 0usize;
    let mut del_depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut seen: BTreeSet<usize> = BTreeSet::new();

    loop {
        let pos = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth += 1,
                _ if fallback_depth > 0 => {}
                "w:ins" | "w:moveTo" => ins_depth += 1,
                "w:del" | "w:moveFrom" => del_depth += 1,
                "w:sdt" => {
                    if let Some(&idx) = start_to_idx.get(&pos) {
                        out[idx] = ins_depth > 0 || del_depth > 0;
                        seen.insert(idx);
                        if seen.len() == sdt_spans.len() {
                            break;
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(ref e)) if fallback_depth == 0 => {
                if e.name().as_ref() == "w:sdt"
                    && let Some(&idx) = start_to_idx.get(&pos)
                {
                    out[idx] = ins_depth > 0 || del_depth > 0;
                    seen.insert(idx);
                    if seen.len() == sdt_spans.len() {
                        break;
                    }
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                _ if fallback_depth > 0 => {}
                "w:ins" | "w:moveTo" => ins_depth = ins_depth.saturating_sub(1),
                "w:del" | "w:moveFrom" => del_depth = del_depth.saturating_sub(1),
                _ => {}
            },
            _ => {}
        }
    }
    out
}

/// Decodes Zotero RTF `formattedCitation` markup (including `\ucN`, `\uN`, `\'hh`,
/// `\super`, `\nosupersub`, `\i`, etc.) to normalized plain text for lock/desync checks.
pub(crate) fn strip_rtf_to_plain_unicode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let chars: Vec<char> = raw.chars().collect();
    let mut uc_stack: Vec<usize> = vec![1];
    let mut i = 0usize;

    while i < chars.len() {
        match chars[i] {
            '{' => {
                let cur = *uc_stack.last().unwrap_or(&1);
                uc_stack.push(cur);
                i += 1;
            }
            '}' => {
                if uc_stack.len() > 1 {
                    uc_stack.pop();
                }
                i += 1;
            }
            '\\' => {
                if i + 1 >= chars.len() {
                    break;
                }
                let next = chars[i + 1];
                match next {
                    '{' | '}' | '\\' => {
                        out.push(next);
                        i += 2;
                    }
                    '~' => {
                        out.push(' ');
                        i += 2;
                    }
                    '_' => {
                        out.push('-');
                        i += 2;
                    }
                    '\'' => {
                        if i + 3 < chars.len()
                            && chars[i + 2].is_ascii_hexdigit()
                            && chars[i + 3].is_ascii_hexdigit()
                        {
                            let hex: String = chars[i + 2..i + 4].iter().collect();
                            if let Ok(byte) = u8::from_str_radix(&hex, 16) {
                                let decoded = match byte {
                                    0xA0 => ' ',
                                    0x91 | 0x92 => '\'',
                                    0x93 | 0x94 => '"',
                                    0x96 => '\u{2013}',
                                    0x97 => '\u{2014}',
                                    b if b.is_ascii() => b as char,
                                    _ => ' ',
                                };
                                out.push(decoded);
                            }
                            i += 4;
                        } else {
                            i += 2;
                        }
                    }
                    c if c.is_ascii_alphabetic() => {
                        let word_start = i + 1;
                        let mut j = word_start;
                        while j < chars.len() && chars[j].is_ascii_alphabetic() {
                            j += 1;
                        }
                        let word: String = chars[word_start..j].iter().collect();
                        let param_start = j;
                        if j < chars.len() && chars[j] == '-' {
                            j += 1;
                        }
                        let digit_start = j;
                        while j < chars.len() && chars[j].is_ascii_digit() {
                            j += 1;
                        }
                        let param = if j > digit_start {
                            let s: String = chars[param_start..j].iter().collect();
                            s.parse::<i32>().ok()
                        } else {
                            j = param_start;
                            None
                        };
                        if j < chars.len() && chars[j] == ' ' {
                            j += 1;
                        }

                        if word == "uc" {
                            if let Some(n) = param
                                && let Some(top) = uc_stack.last_mut()
                            {
                                *top = n.max(0) as usize;
                            }
                            i = j;
                        } else if word == "u" {
                            if let Some(n) = param {
                                let code = if n < 0 { (65536 + n) as u32 } else { n as u32 };
                                if let Some(ch) = char::from_u32(code) {
                                    out.push(ch);
                                }
                                let skip = *uc_stack.last().unwrap_or(&1);
                                let mut skipped = 0usize;
                                while skipped < skip
                                    && j < chars.len()
                                    && !matches!(chars[j], '{' | '}' | '\\')
                                {
                                    j += 1;
                                    skipped += 1;
                                }
                            }
                            i = j;
                        } else if word == "tab" {
                            out.push(' ');
                            i = j;
                        } else {
                            i = j;
                        }
                    }
                    _ => {
                        i += 2;
                    }
                }
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    out.trim().to_string()
}

fn is_truthy_lock_flag(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_i64().is_some_and(|x| x != 0),
        Value::String(s) => {
            let t = s.trim();
            !t.is_empty() && !t.eq_ignore_ascii_case("false") && t != "0"
        }
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Null => false,
    }
}

/// Detects manually-modified or desynced Zotero citation lock state in `ADDIN ZOTERO_ITEM`
/// fields: explicit `manual`/`dontUpdate`/`custom` flags, `noteIndex` mismatch in
/// body text, or display text diverging from `plainCitation` / `formattedCitation` cache.
pub(crate) fn detect_zotero_modified_lock(
    field: &wordx_span::FieldSpan,
    part_name: &str,
    payload: &Value,
) -> Option<(String, Option<String>)> {
    let props = payload.get("properties").and_then(|v| v.as_object())?;

    if props.get("manual").is_some_and(is_truthy_lock_flag) {
        let cached = props
            .get("plainCitation")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        return Some((
            "Zotero citation carries manual edit lock flag (properties.manual)".to_string(),
            cached,
        ));
    }
    if props.get("dontUpdate").is_some_and(is_truthy_lock_flag) {
        let cached = props
            .get("plainCitation")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        return Some((
            "Zotero citation update lock is active (properties.dontUpdate)".to_string(),
            cached,
        ));
    }
    if props.get("custom").is_some_and(is_truthy_lock_flag) {
        let cached = props
            .get("plainCitation")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        return Some((
            "Zotero citation carries custom edit override (properties.custom)".to_string(),
            cached,
        ));
    }

    if let Some(note_idx_val) = props.get("noteIndex") {
        let invalid_note_idx = match note_idx_val {
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    i < 0 || (i > 0 && part_name == "word/document.xml")
                } else {
                    true
                }
            }
            Value::String(s) => {
                let t = s.trim();
                if t.is_empty() {
                    false
                } else if let Ok(i) = t.parse::<i64>() {
                    i < 0 || (i > 0 && part_name == "word/document.xml")
                } else {
                    true
                }
            }
            Value::Null => false,
            _ => true,
        };
        if invalid_note_idx {
            let cached = props
                .get("plainCitation")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            return Some((
                format!(
                    "Zotero citation properties.noteIndex ({note_idx_val}) is inconsistent with {part_name}"
                ),
                cached,
            ));
        }
    }

    if !field.balanced {
        return None;
    }

    let disp = normalize_ws(&field.display_text);
    let plain = props
        .get("plainCitation")
        .and_then(|v| v.as_str())
        .map(normalize_ws)
        .filter(|s| !s.is_empty());
    let fmt_plain = props
        .get("formattedCitation")
        .and_then(|v| v.as_str())
        .map(strip_rtf_to_plain_unicode)
        .map(|s| normalize_ws(&s))
        .filter(|s| !s.is_empty());

    if let (Some(p), Some(fp)) = (&plain, &fmt_plain)
        && p != fp
    {
        return Some((
            format!(
                "Zotero citation properties.plainCitation ('{p}') diverges from formattedCitation cache ('{fp}')"
            ),
            Some(fp.clone()),
        ));
    }

    if !disp.is_empty() {
        if let Some(ref p) = plain {
            if &disp != p {
                return Some((
                    format!(
                        "Zotero citation display text ('{disp}') was manually modified and diverges from properties.plainCitation ('{p}')"
                    ),
                    Some(p.clone()),
                ));
            }
        } else if let Some(ref fp) = fmt_plain
            && &disp != fp
        {
            return Some((
                format!(
                    "Zotero citation display text ('{disp}') diverges from properties.formattedCitation cache ('{fp}')"
                ),
                Some(fp.clone()),
            ));
        }
    } else if let Some(ref expected) = plain.as_ref().or(fmt_plain.as_ref()) {
        return Some((
            format!(
                "Zotero citation display text is empty while cached properties expect '{}'",
                expected
            ),
            Some((*expected).clone()),
        ));
    }

    None
}

// ---------------------------------------------------------------------------
// BCP-47 language tag validation on cited Zotero itemData.language
// ---------------------------------------------------------------------------

fn contains_cjk_ideograph(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c as u32,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF
        )
    })
}

fn contains_japanese_kana(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c as u32, 0x3040..=0x309F | 0x30A0..=0x30FF))
}

fn contains_korean_hangul(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c as u32, 0xAC00..=0xD7AF | 0x1100..=0x11FF))
}

fn contains_latin_alpha(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_alphabetic())
}

fn is_valid_bcp47_language_tag(tag: &str) -> bool {
    let trimmed = tag.trim();
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) || trimmed.contains('_') {
        return false;
    }
    let mut parts = trimmed.split('-');
    let Some(primary) = parts.next() else {
        return false;
    };
    let primary_len = primary.len();
    if !(2..=3).contains(&primary_len) || !primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    let primary_lower = primary.to_ascii_lowercase();
    if matches!(primary_lower.as_str(), "cn" | "jp" | "kr" | "tw" | "hk") {
        return false;
    }

    let mut seen_singleton = false;
    let mut need_ext_subtag = false;
    for sub in parts {
        if sub.is_empty() || sub.len() > 8 || !sub.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return false;
        }
        if need_ext_subtag {
            if sub.len() < 2 {
                return false;
            }
            need_ext_subtag = false;
            continue;
        }
        if sub.len() == 1 {
            seen_singleton = true;
            need_ext_subtag = true;
            continue;
        }
        if seen_singleton {
            continue;
        }
        // Reject obvious un-normalized country/language mistakes like "zh-Chinese" or "en-English"
        let sub_lower = sub.to_ascii_lowercase();
        if matches!(
            sub_lower.as_str(),
            "english" | "chinese" | "japanese" | "korean" | "french" | "german" | "spanish"
        ) {
            return false;
        }
    }

    !need_ext_subtag
}

fn canonicalize_bcp47_subtags(parts: &[&str]) -> Option<String> {
    if parts.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(parts.len());
    for (idx, p) in parts.iter().enumerate() {
        let t = p.trim();
        if t.is_empty() {
            return None;
        }
        if idx == 0 {
            out.push(t.to_ascii_lowercase());
        } else if t.len() == 4 && t.bytes().all(|b| b.is_ascii_alphabetic()) {
            let mut s = t.to_ascii_lowercase();
            if let Some(first) = s.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            out.push(s);
        } else if (t.len() == 2 && t.bytes().all(|b| b.is_ascii_alphabetic()))
            || (t.len() == 3 && t.bytes().all(|b| b.is_ascii_digit()))
        {
            out.push(t.to_ascii_uppercase());
        } else {
            out.push(t.to_ascii_lowercase());
        }
    }
    let joined = out.join("-");
    if is_valid_bcp47_language_tag(&joined) {
        Some(joined)
    } else {
        None
    }
}

fn infer_bcp47_from_fields(
    title: Option<&str>,
    container: Option<&str>,
    authors: &[String],
) -> Option<String> {
    let primary = title.or(container).unwrap_or("");
    if !primary.is_empty() {
        if contains_japanese_kana(primary) {
            return Some("ja".to_string());
        }
        if contains_korean_hangul(primary) {
            return Some("ko".to_string());
        }
        if contains_cjk_ideograph(primary) {
            return Some("zh-CN".to_string());
        }
        if contains_latin_alpha(primary) {
            return Some("en".to_string());
        }
    }
    let joined_authors = authors.join(" ");
    if contains_japanese_kana(&joined_authors) {
        return Some("ja".to_string());
    }
    if contains_korean_hangul(&joined_authors) {
        return Some("ko".to_string());
    }
    if contains_cjk_ideograph(&joined_authors) {
        return Some("zh-CN".to_string());
    }
    if contains_latin_alpha(&joined_authors) {
        return Some("en".to_string());
    }
    None
}

fn suggest_bcp47_for_invalid_language(
    raw: &str,
    title: Option<&str>,
    container: Option<&str>,
    authors: &[String],
) -> Option<String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    match lower.as_str() {
        "english" | "eng" | "en-us english" | "英文" | "英语" => return Some("en".to_string()),
        "american english" | "us english" => return Some("en-US".to_string()),
        "british english" | "uk english" => return Some("en-GB".to_string()),
        "chinese" | "zho" | "chi" | "中文" | "汉语" | "简体中文" | "普通话" | "cn" => {
            return Some("zh-CN".to_string());
        }
        "traditional chinese" | "繁体中文" | "繁體中文" | "tw" => {
            return Some("zh-TW".to_string());
        }
        "hk" => return Some("zh-HK".to_string()),
        "japanese" | "jpn" | "日本語" | "日文" | "日语" | "jp" => {
            return Some("ja".to_string());
        }
        "korean" | "kor" | "한국어" | "韩文" | "韩语" | "kr" => {
            return Some("ko".to_string());
        }
        "french" | "fra" | "fre" | "français" | "法文" | "法语" => {
            return Some("fr".to_string());
        }
        "german" | "deu" | "ger" | "deutsch" | "德文" | "德语" => {
            return Some("de".to_string());
        }
        "spanish" | "spa" | "español" | "西班牙语" => return Some("es".to_string()),
        "russian" | "rus" | "русский" | "俄语" => return Some("ru".to_string()),
        "portuguese" | "por" | "português" | "葡萄牙语" => {
            return Some("pt".to_string());
        }
        "italian" | "ita" | "italiano" | "意大利语" => return Some("it".to_string()),
        _ => {}
    }

    if trimmed.contains('_') || trimmed.contains(' ') || trimmed.contains('-') {
        let subtags: Vec<&str> = trimmed
            .split(|c: char| c == '_' || c == '-' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(canon) = canonicalize_bcp47_subtags(&subtags) {
            return Some(canon);
        }
    }

    infer_bcp47_from_fields(title, container, authors)
}

#[derive(Debug, Clone)]
struct CitedLanguageRecord {
    item_key: String,
    title: Option<String>,
    container: Option<String>,
    authors: Vec<String>,
    has_language_key: bool,
    language_raw: Option<String>,
    location: CitationLocation,
}

#[derive(Default)]
struct LanguageAuditTracker {
    cited_items: BTreeMap<String, CitedLanguageRecord>,
    has_cjk_work: bool,
    has_latin_work: bool,
    doc_has_cjk_signal: bool,
}

impl LanguageAuditTracker {
    fn record_cited_item(
        &mut self,
        identity: &str,
        item_key: &str,
        item_data: &Value,
        location: &CitationLocation,
    ) {
        let title = item_data
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let container = item_data
            .get("container-title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let authors = extract_csl_author_names(item_data);

        let work_text = title.as_deref().or(container.as_deref()).unwrap_or("");
        if contains_cjk_ideograph(work_text)
            || contains_japanese_kana(work_text)
            || contains_korean_hangul(work_text)
        {
            self.has_cjk_work = true;
        } else if contains_latin_alpha(work_text) {
            self.has_latin_work = true;
        }

        let has_language_key = item_data.get("language").is_some();
        let language_raw = item_data
            .get("language")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string());

        self.cited_items
            .entry(identity.to_string())
            .or_insert_with(|| CitedLanguageRecord {
                item_key: if item_key.is_empty() {
                    identity.to_string()
                } else {
                    item_key.to_string()
                },
                title,
                container,
                authors,
                has_language_key,
                language_raw,
                location: location.clone(),
            });
    }

    fn note_doc_cjk_signal(&mut self) {
        self.doc_has_cjk_signal = true;
    }

    fn into_findings(
        self,
        style_id: Option<&str>,
        prefs_locale: Option<&str>,
    ) -> Vec<AuditFinding> {
        let style_suggests_gbt_or_cjk = style_id.is_some_and(|s| {
            let lower = s.to_ascii_lowercase();
            lower.contains("gb-t-7714")
                || lower.contains("gbt7714")
                || lower.contains("gb7714")
                || lower.contains("china-national-standard")
                || lower.contains("chinese")
        }) || prefs_locale
            .is_some_and(|l| l.trim().to_ascii_lowercase().starts_with("zh"));

        let require_missing_language = style_suggests_gbt_or_cjk
            || self.doc_has_cjk_signal
            || (self.has_cjk_work && self.has_latin_work)
            || self.has_cjk_work;

        let mut out = Vec::new();
        for (_id, rec) in self.cited_items {
            match rec.language_raw.as_deref() {
                Some(raw) if !raw.is_empty() => {
                    if !is_valid_bcp47_language_tag(raw) {
                        let suggested = suggest_bcp47_for_invalid_language(
                            raw,
                            rec.title.as_deref(),
                            rec.container.as_deref(),
                            &rec.authors,
                        );
                        let sug_note = suggested
                            .as_deref()
                            .map(|s| format!("; suggested BCP-47 tag: '{s}'"))
                            .unwrap_or_default();
                        out.push(AuditFinding {
                            code: "ZOTERO_LANGUAGE_NON_BCP47".to_string(),
                            severity: "warning".to_string(),
                            part: rec.location.part,
                            para_idx: rec.location.para_idx,
                            field_index: rec.location.field_index,
                            citation_id: rec.location.citation_id,
                            item_key: Some(rec.item_key.clone()),
                            title: rec.title.clone(),
                            current_value: Some(raw.to_string()),
                            suggested_value: suggested,
                            message: format!(
                                "Cited item '{}' has non-BCP-47 itemData.language '{}'{}",
                                rec.item_key, raw, sug_note
                            ),
                        });
                    }
                }
                _ => {
                    let explicit_empty =
                        rec.has_language_key && rec.language_raw.as_deref() == Some("");
                    if require_missing_language || explicit_empty {
                        let suggested = infer_bcp47_from_fields(
                            rec.title.as_deref(),
                            rec.container.as_deref(),
                            &rec.authors,
                        );
                        let sug_note = suggested
                            .as_deref()
                            .map(|s| format!(" (suggested: '{s}')"))
                            .unwrap_or_default();
                        let reason_ctx = if style_suggests_gbt_or_cjk {
                            " for GB/T 7714 / Chinese CSL style"
                        } else if self.has_cjk_work && self.has_latin_work {
                            " in mixed CJK/Latin bibliography"
                        } else if explicit_empty {
                            " (empty string)"
                        } else {
                            " in CJK-aware bibliography"
                        };
                        out.push(AuditFinding {
                            code: "ZOTERO_LANGUAGE_MISSING".to_string(),
                            severity: "warning".to_string(),
                            part: rec.location.part,
                            para_idx: rec.location.para_idx,
                            field_index: rec.location.field_index,
                            citation_id: rec.location.citation_id,
                            item_key: Some(rec.item_key.clone()),
                            title: rec.title.clone(),
                            current_value: if explicit_empty {
                                Some(String::new())
                            } else {
                                None
                            },
                            suggested_value: suggested,
                            message: format!(
                                "Cited item '{}' is missing BCP-47 itemData.language{}{}",
                                rec.item_key, reason_ctx, sug_note
                            ),
                        });
                    }
                }
            }
        }
        out
    }
}

fn extract_csl_author_names(item_data: &Value) -> Vec<String> {
    let mut names = Vec::new();
    for role in ["author", "editor"] {
        let Some(arr) = item_data.get(role).and_then(|v| v.as_array()) else {
            continue;
        };
        for creator in arr {
            if let Some(fam) = creator
                .get("family")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let ndp = creator
                    .get("non-dropping-particle")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let full_fam = match ndp {
                    Some(p) => format!("{p} {fam}"),
                    None => fam.to_string(),
                };
                let giv = creator
                    .get("given")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(g) = giv
                    && (!full_fam.is_ascii() || !g.is_ascii())
                {
                    names.push(format!("{full_fam}{g}"));
                } else {
                    names.push(full_fam);
                }
            } else if let Some(lit) = creator
                .get("literal")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                names.push(lit.to_string());
            } else if let Some(nm) = creator
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                names.push(nm.to_string());
            }
        }
    }
    names
}

// ---------------------------------------------------------------------------
// In-text ↔ ZOTERO_BIBL / rendered References cross-check
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CitedCrossCheckItem {
    identity: String,
    item_key: Option<String>,
    title: Option<String>,
    authors: Vec<String>,
    year: Option<String>,
    doi: Option<String>,
    pages: Option<String>,
    container_title: Option<String>,
    numeric_indices: BTreeSet<usize>,
    first_location: CitationLocation,
}

impl CitedCrossCheckItem {
    fn has_metadata(&self) -> bool {
        self.title.is_some() || !self.authors.is_empty()
    }
}

#[derive(Debug, Clone)]
struct RenderedRefEntry {
    source_is_zotero_bibl: bool,
    part: String,
    para_idx: Option<usize>,
    field_index: Option<usize>,
    text: String,
    leading_num: Option<usize>,
}

#[derive(Debug, Clone)]
struct ZoteroBiblUncitedEntry {
    part: String,
    para_idx: Option<usize>,
    field_index: Option<usize>,
    key: String,
    uri: String,
    title: Option<String>,
}

#[derive(Default)]
struct BibCrossCheckTracker {
    cited_items: BTreeMap<String, CitedCrossCheckItem>,
    plain_numeric_indices: BTreeMap<usize, CitationLocation>,
    all_cited_numeric_indices: BTreeSet<usize>,
    pending_prose_citations: Vec<(String, usize, String)>,
    bibl_lock_findings: Vec<AuditFinding>,
    bibl_uncited_entries: Vec<ZoteroBiblUncitedEntry>,
    rendered_entries: Vec<RenderedRefEntry>,
    has_rendered_zotero_bibl: bool,
    has_rendered_references: bool,
}

impl BibCrossCheckTracker {
    fn record_zotero_item(
        &mut self,
        identity: &str,
        item_key: Option<&str>,
        _uri: Option<&str>,
        item_data: Option<&Value>,
        numeric_indices: &[usize],
        location: &CitationLocation,
    ) {
        for &n in numeric_indices {
            self.all_cited_numeric_indices.insert(n);
        }

        let title = item_data
            .and_then(|d| d.get("title"))
            .and_then(|v| v.as_str())
            .map(crate::bib_sync::strip_csl_inline_html)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let year = item_data.and_then(extract_csl_year);
        let authors = item_data.map(extract_csl_author_names).unwrap_or_default();
        let doi = item_data
            .and_then(|d| d.get("DOI").or_else(|| d.get("doi")))
            .and_then(|v| v.as_str())
            .map(normalize_doi_value)
            .filter(|s| !s.is_empty());
        let pages = item_data
            .and_then(|d| d.get("page"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let container_title = item_data
            .and_then(|d| {
                d.get("container-title")
                    .or_else(|| d.get("journalAbbreviation"))
                    .or_else(|| d.get("publisher"))
            })
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if title.is_none() && authors.is_empty() && !numeric_indices.is_empty() {
            for &n in numeric_indices {
                self.plain_numeric_indices
                    .entry(n)
                    .or_insert_with(|| location.clone());
            }
        }

        let entry = self
            .cited_items
            .entry(identity.to_string())
            .or_insert_with(|| CitedCrossCheckItem {
                identity: identity.to_string(),
                item_key: item_key.map(str::to_string),
                title: title.clone(),
                authors: authors.clone(),
                year: year.clone(),
                doi: doi.clone(),
                pages: pages.clone(),
                container_title: container_title.clone(),
                numeric_indices: BTreeSet::new(),
                first_location: location.clone(),
            });
        if entry.title.is_none() && title.is_some() {
            entry.title = title;
        }
        if entry.authors.is_empty() && !authors.is_empty() {
            entry.authors = authors;
        }
        if entry.year.is_none() && year.is_some() {
            entry.year = year;
        }
        if entry.doi.is_none() && doi.is_some() {
            entry.doi = doi;
        }
        if entry.pages.is_none() && pages.is_some() {
            entry.pages = pages;
        }
        if entry.container_title.is_none() && container_title.is_some() {
            entry.container_title = container_title;
        }
        for &n in numeric_indices {
            entry.numeric_indices.insert(n);
        }
    }

    fn record_non_zotero_field(
        &mut self,
        kind: CitationKind,
        field: &wordx_span::FieldSpan,
        location: &CitationLocation,
    ) {
        let numeric_indices = parse_numeric_citation_indices(&field.display_text);
        let mut recorded_structured = false;
        if kind == CitationKind::EndNoteCite
            && let Ok(parsed) = crate::endnote::parse_endnote_en_cite_field(
                &field.instr_text,
                field.fld_data.as_deref(),
            )
        {
            for cite in &parsed.cites {
                let author = cite
                    .author
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        cite.record
                            .as_ref()
                            .and_then(|r| r.authors.first())
                            .map(|a| crate::endnote::split_endnote_author_for_csl(a).family)
                            .filter(|s| !s.is_empty())
                    });
                let year = cite
                    .year
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        cite.record
                            .as_ref()
                            .and_then(|r| r.year.as_deref())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                    })
                    .map(str::to_string);
                let title = cite
                    .record
                    .as_ref()
                    .and_then(|r| r.title.as_deref())
                    .map(crate::bib_sync::strip_csl_inline_html)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let doi = cite
                    .record
                    .as_ref()
                    .and_then(|r| r.doi.as_deref())
                    .map(normalize_doi_value)
                    .filter(|s| !s.is_empty());
                let pages = cite
                    .record
                    .as_ref()
                    .and_then(|r| r.pages.as_deref())
                    .or(cite.pages.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let container_title = cite
                    .record
                    .as_ref()
                    .and_then(|r| r.secondary_title.as_deref().or(r.publisher.as_deref()))
                    .map(crate::bib_sync::strip_csl_inline_html)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                if author.is_some() || title.is_some() {
                    recorded_structured = true;
                    for &n in &numeric_indices {
                        self.all_cited_numeric_indices.insert(n);
                    }
                    let id = format!(
                        "endnote:{}::{}::{}",
                        author.as_deref().unwrap_or(""),
                        year.as_deref().unwrap_or(""),
                        title.as_deref().unwrap_or("")
                    );
                    let entry =
                        self.cited_items
                            .entry(id.clone())
                            .or_insert_with(|| CitedCrossCheckItem {
                                identity: id,
                                item_key: None,
                                title,
                                authors: author.into_iter().collect(),
                                year,
                                doi,
                                pages,
                                container_title,
                                numeric_indices: BTreeSet::new(),
                                first_location: location.clone(),
                            });
                    for &n in &numeric_indices {
                        entry.numeric_indices.insert(n);
                    }
                }
            }
        }

        if !recorded_structured {
            self.record_display_text_citation(&field.display_text, location);
        }
    }

    fn record_sdt_citation(&mut self, plain_text: &str, part_name: &str, para_idx: Option<usize>) {
        let loc = CitationLocation {
            part: part_name.to_string(),
            para_idx,
            field_index: None,
            citation_id: None,
        };
        self.record_display_text_citation(plain_text, &loc);
    }

    fn record_display_text_citation(&mut self, disp: &str, location: &CitationLocation) {
        let nums = parse_numeric_citation_indices(disp);
        if !nums.is_empty() {
            for n in &nums {
                self.all_cited_numeric_indices.insert(*n);
                self.plain_numeric_indices
                    .entry(*n)
                    .or_insert_with(|| location.clone());
            }
            return;
        }
        for (author, year) in parse_author_year_segments(disp) {
            let id = format!("ay:{}::{}", author.to_ascii_lowercase(), year);
            self.cited_items
                .entry(id.clone())
                .or_insert_with(|| CitedCrossCheckItem {
                    identity: id,
                    item_key: None,
                    title: None,
                    authors: vec![author],
                    year: Some(year),
                    doi: None,
                    pages: None,
                    container_title: None,
                    numeric_indices: BTreeSet::new(),
                    first_location: location.clone(),
                });
        }
    }

    fn record_plain_numeric_text(&mut self, part_name: &str, para_idx: Option<usize>, text: &str) {
        for n in parse_numeric_citation_indices(text) {
            self.all_cited_numeric_indices.insert(n);
            self.plain_numeric_indices
                .entry(n)
                .or_insert_with(|| CitationLocation {
                    part: part_name.to_string(),
                    para_idx,
                    field_index: None,
                    citation_id: None,
                });
        }
    }

    fn record_plain_prose_citations(
        &mut self,
        part_name: &str,
        para_idx: usize,
        prose_without_fields: &str,
    ) {
        let loc = CitationLocation {
            part: part_name.to_string(),
            para_idx: Some(para_idx),
            field_index: None,
            citation_id: None,
        };
        for n in extract_bracketed_numeric_citations(prose_without_fields) {
            self.all_cited_numeric_indices.insert(n);
            self.plain_numeric_indices
                .entry(n)
                .or_insert_with(|| loc.clone());
        }
        for (author, year) in extract_parenthetical_author_year(prose_without_fields) {
            let id = format!("ay:{}::{}", author.to_ascii_lowercase(), year);
            self.cited_items
                .entry(id.clone())
                .or_insert_with(|| CitedCrossCheckItem {
                    identity: id,
                    item_key: None,
                    title: None,
                    authors: vec![author],
                    year: Some(year),
                    doi: None,
                    pages: None,
                    container_title: None,
                    numeric_indices: BTreeSet::new(),
                    first_location: loc.clone(),
                });
        }
    }

    fn record_zotero_bibl_field(
        &mut self,
        part_name: &str,
        xml: &str,
        field: &wordx_span::FieldSpan,
    ) {
        if let Some(json_str) = extract_zotero_bibl_json_slice(&field.instr_text)
            && let Ok(val) = serde_json::from_str::<Value>(json_str)
        {
            if let Some(omitted) = val.get("omitted").and_then(|v| v.as_array())
                && !omitted.is_empty()
            {
                let keys: Vec<String> = omitted
                    .iter()
                    .filter_map(|e| extract_bibl_entry_key_or_uri(e).0)
                    .collect();
                let sample = if keys.is_empty() {
                    format!("{} omitted entry(ies)", omitted.len())
                } else {
                    keys.join(", ")
                };
                self.bibl_lock_findings.push(AuditFinding {
                    code: "ZOTERO_BIBL_LOCK_OVERRIDE".to_string(),
                    severity: "warning".to_string(),
                    part: part_name.to_string(),
                    para_idx: field.para_idx,
                    field_index: Some(field.index),
                    citation_id: None,
                    item_key: keys.first().cloned(),
                    title: None,
                    current_value: Some(format!("omitted:[{sample}]")),
                    suggested_value: Some("omitted:[]".to_string()),
                    message: format!(
                        "ADDIN ZOTERO_BIBL contains {} active 'omitted' lock override(s): {}",
                        omitted.len(),
                        sample
                    ),
                });
            }
            if let Some(custom_val) = val.get("custom") {
                let custom_count = match custom_val {
                    Value::Array(a) => a.len(),
                    Value::Object(o) => o.len(),
                    Value::String(s) if !s.trim().is_empty() => 1,
                    _ => 0,
                };
                if custom_count > 0 {
                    self.bibl_lock_findings.push(AuditFinding {
                            code: "ZOTERO_BIBL_LOCK_OVERRIDE".to_string(),
                            severity: "warning".to_string(),
                            part: part_name.to_string(),
                            para_idx: field.para_idx,
                            field_index: Some(field.index),
                            citation_id: None,
                            item_key: None,
                            title: None,
                            current_value: Some(format!("custom({custom_count})")),
                            suggested_value: Some("custom:[]".to_string()),
                            message: format!(
                                "ADDIN ZOTERO_BIBL contains {custom_count} active 'custom' manual bibliography lock override(s)"
                            ),
                        });
                }
            }
            if let Some(uncited) = val.get("uncited").and_then(|v| v.as_array()) {
                for entry in uncited {
                    let (key_opt, uri_opt, title_opt) = extract_bibl_entry_key_or_uri(entry);
                    let key = key_opt.unwrap_or_default();
                    let uri = uri_opt.unwrap_or_default();
                    if !key.is_empty() || !uri.is_empty() {
                        self.bibl_uncited_entries.push(ZoteroBiblUncitedEntry {
                            part: part_name.to_string(),
                            para_idx: field.para_idx,
                            field_index: Some(field.index),
                            key,
                            uri,
                            title: title_opt,
                        });
                    }
                }
            }
        }

        if let (Some(sep), Some(end)) = (field.separate_run_span, field.end_run_span)
            && sep.end <= end.start
            && end.start <= xml.len()
        {
            let disp_xml = &xml[sep.end..end.start];
            let lines = extract_rendered_bibl_lines(disp_xml);
            if !lines.is_empty() {
                self.has_rendered_zotero_bibl = true;
                let parsed: Vec<(String, Option<usize>)> = lines
                    .into_iter()
                    .map(|line| {
                        let leading_num = parse_leading_bib_number(&line);
                        (line, leading_num)
                    })
                    .collect();
                let has_numbered = parsed.iter().any(|(_, num)| num.is_some());
                let start_len = self.rendered_entries.len();
                for (line, leading_num) in parsed {
                    if has_numbered
                        && leading_num.is_none()
                        && self.rendered_entries.len() > start_len
                        && let Some(prev) = self.rendered_entries.last_mut()
                        && prev.leading_num.is_some()
                    {
                        prev.text.push(' ');
                        prev.text.push_str(&line);
                    } else {
                        self.rendered_entries.push(RenderedRefEntry {
                            source_is_zotero_bibl: true,
                            part: part_name.to_string(),
                            para_idx: field.para_idx,
                            field_index: Some(field.index),
                            text: line,
                            leading_num,
                        });
                    }
                }
            }
        }
    }

    fn record_rendered_reference_paragraph(
        &mut self,
        part_name: &str,
        para_idx: usize,
        text: &str,
        seen_numbered_in_section: bool,
    ) {
        let trimmed = text.trim();
        if trimmed.chars().count() < 5 {
            return;
        }
        self.has_rendered_references = true;
        let leading_num = parse_leading_bib_number(trimmed);
        if seen_numbered_in_section
            && leading_num.is_none()
            && looks_like_bib_reference_line(trimmed)
            && let Some(prev) = self.rendered_entries.last_mut()
            && !prev.source_is_zotero_bibl
            && prev.leading_num.is_some()
        {
            prev.text.push(' ');
            prev.text.push_str(trimmed);
            return;
        }
        self.rendered_entries.push(RenderedRefEntry {
            source_is_zotero_bibl: false,
            part: part_name.to_string(),
            para_idx: Some(para_idx),
            field_index: None,
            text: trimmed.to_string(),
            leading_num,
        });
    }

    fn into_findings(
        mut self,
        cited_keys: &HashSet<String>,
        cited_uris: &HashSet<String>,
    ) -> Vec<AuditFinding> {
        let mut out = std::mem::take(&mut self.bibl_lock_findings);

        for unc in &self.bibl_uncited_entries {
            let is_cited = (!unc.key.is_empty() && cited_keys.contains(&unc.key))
                || (!unc.uri.is_empty() && cited_uris.contains(&unc.uri));
            if !is_cited {
                let label = if !unc.key.is_empty() {
                    unc.key.as_str()
                } else {
                    unc.uri.as_str()
                };
                out.push(AuditFinding {
                    code: "ZOTERO_BIBL_UNCITED_ENTRY".to_string(),
                    severity: "warning".to_string(),
                    part: unc.part.clone(),
                    para_idx: unc.para_idx,
                    field_index: unc.field_index,
                    citation_id: None,
                    item_key: if unc.key.is_empty() {
                        None
                    } else {
                        Some(unc.key.clone())
                    },
                    title: unc.title.clone(),
                    current_value: Some(label.to_string()),
                    suggested_value: None,
                    message: format!(
                        "ADDIN ZOTERO_BIBL 'uncited' list includes '{label}', which is not cited in-text"
                    ),
                });
            }
        }

        if self.rendered_entries.is_empty() {
            return out;
        }

        let pending = std::mem::take(&mut self.pending_prose_citations);
        for (p_name, p_idx, outside) in pending {
            self.record_plain_prose_citations(&p_name, p_idx, &outside);
        }

        let missing_code = if self.has_rendered_zotero_bibl && !self.has_rendered_references {
            "ZOTERO_BIBL_MISSING_CITED"
        } else {
            "REFERENCES_MISSING_CITED"
        };
        let uncited_code = if self.has_rendered_zotero_bibl && !self.has_rendered_references {
            "ZOTERO_BIBL_UNCITED_ENTRY"
        } else {
            "REFERENCES_UNCITED_ENTRY"
        };

        let mut num_owners: HashMap<usize, usize> = HashMap::new();
        for cited in self.cited_items.values() {
            for &n in &cited.numeric_indices {
                *num_owners.entry(n).or_insert(0) += 1;
            }
        }
        for &n in self.plain_numeric_indices.keys() {
            num_owners.entry(n).or_insert(1);
        }
        let colliding_nums: HashSet<usize> = num_owners
            .into_iter()
            .filter(|(_, count)| *count > 1)
            .map(|(n, _)| n)
            .collect();

        let mut matched_rendered = vec![false; self.rendered_entries.len()];
        let prepared_rendered: Vec<PreparedRenderedEntry<'_>> = self
            .rendered_entries
            .iter()
            .map(PreparedRenderedEntry::new)
            .collect();

        let mut rendered_by_leading_num: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut rendered_by_year: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, r) in self.rendered_entries.iter().enumerate() {
            if let Some(num) = r.leading_num {
                rendered_by_leading_num.entry(num).or_default().push(idx);
            }
            let bytes = r.text.as_bytes();
            if bytes.len() >= 4 {
                for i in 0..=bytes.len() - 4 {
                    let slice = &bytes[i..i + 4];
                    if slice.iter().all(u8::is_ascii_digit)
                        && let Ok(year_str) = std::str::from_utf8(slice)
                    {
                        let bucket = rendered_by_year.entry(year_str.to_string()).or_default();
                        if bucket.last() != Some(&idx) {
                            bucket.push(idx);
                        }
                    }
                }
            }
        }

        let cited_list: Vec<&CitedCrossCheckItem> = self.cited_items.values().collect();
        let mut found_cited = vec![false; cited_list.len()];
        let mut prepared_cited_items: Vec<Option<PreparedCitedItem<'_>>> =
            Vec::with_capacity(cited_list.len());

        // Phase 1: Metadata-less numeric lookup and fast Layers 1 & 2 (DOI / exact / subtitle / prefix)
        for (c_idx, cited) in cited_list.iter().enumerate() {
            if !cited.has_metadata() {
                for &num in &cited.numeric_indices {
                    if let Some(indices) = rendered_by_leading_num.get(&num) {
                        for &idx in indices {
                            matched_rendered[idx] = true;
                            found_cited[c_idx] = true;
                        }
                    }
                }
                prepared_cited_items.push(None);
                continue;
            }

            let prepared_cited = PreparedCitedItem::new(cited);
            if prepared_cited.has_layer1_or_2_signals() {
                for (r_idx, r) in prepared_rendered.iter().enumerate() {
                    if found_cited[c_idx] && matched_rendered[r_idx] {
                        continue;
                    }
                    if matches_layers_1_and_2(&prepared_cited, r) {
                        matched_rendered[r_idx] = true;
                        found_cited[c_idx] = true;
                    }
                }
            }
            prepared_cited_items.push(Some(prepared_cited));
        }

        // Phase 2: Layers 3, 4, and 5 (year-indexed when a 4-digit year is present)
        for (c_idx, cited) in cited_list.iter().enumerate() {
            let Some(prepared_cited) = prepared_cited_items[c_idx].as_ref() else {
                continue;
            };
            let indexed_year = cited
                .year
                .as_deref()
                .filter(|y| y.len() == 4 && y.bytes().all(|b| b.is_ascii_digit()));
            if let Some(year) = indexed_year {
                if let Some(bucket) = rendered_by_year.get(year) {
                    for &r_idx in bucket {
                        if found_cited[c_idx] && matched_rendered[r_idx] {
                            continue;
                        }
                        if let Some(r) = prepared_rendered.get(r_idx)
                            && matches_layers_3_to_5(prepared_cited, r, &colliding_nums, true)
                        {
                            matched_rendered[r_idx] = true;
                            found_cited[c_idx] = true;
                        }
                    }
                }
            } else {
                for (r_idx, r) in prepared_rendered.iter().enumerate() {
                    if found_cited[c_idx] && matched_rendered[r_idx] {
                        continue;
                    }
                    if matches_layers_3_to_5(prepared_cited, r, &colliding_nums, false) {
                        matched_rendered[r_idx] = true;
                        found_cited[c_idx] = true;
                    }
                }
            }
        }

        for (c_idx, cited) in cited_list.iter().enumerate() {
            if !found_cited[c_idx] {
                let label = cited
                    .title
                    .as_deref()
                    .or_else(|| cited.item_key.as_deref())
                    .or_else(|| cited.authors.first().map(String::as_str))
                    .unwrap_or(&cited.identity);
                out.push(AuditFinding {
                    code: missing_code.to_string(),
                    severity: "warning".to_string(),
                    part: cited.first_location.part.clone(),
                    para_idx: cited.first_location.para_idx,
                    field_index: cited.first_location.field_index,
                    citation_id: cited.first_location.citation_id.clone(),
                    item_key: cited.item_key.clone(),
                    title: cited.title.clone(),
                    current_value: Some(label.to_string()),
                    suggested_value: None,
                    message: format!(
                        "In-text cited item '{label}' is missing from embedded ZOTERO_BIBL / rendered References"
                    ),
                });
            }
        }

        for (num, loc) in &self.plain_numeric_indices {
            let mut found = false;
            if let Some(indices) = rendered_by_leading_num.get(num) {
                for &idx in indices {
                    matched_rendered[idx] = true;
                    found = true;
                }
            }
            if !found {
                out.push(AuditFinding {
                    code: missing_code.to_string(),
                    severity: "warning".to_string(),
                    part: loc.part.clone(),
                    para_idx: loc.para_idx,
                    field_index: loc.field_index,
                    citation_id: loc.citation_id.clone(),
                    item_key: None,
                    title: None,
                    current_value: Some(format!("[{num}]")),
                    suggested_value: None,
                    message: format!(
                        "In-text numeric citation [{num}] is missing from rendered References / ZOTERO_BIBL"
                    ),
                });
            }
        }

        for (idx, r) in self.rendered_entries.iter().enumerate() {
            if matched_rendered[idx] {
                continue;
            }
            let code = if r.source_is_zotero_bibl {
                "ZOTERO_BIBL_UNCITED_ENTRY"
            } else {
                uncited_code
            };
            let snippet: String = r.text.chars().take(100).collect();
            out.push(AuditFinding {
                code: code.to_string(),
                severity: "warning".to_string(),
                part: r.part.clone(),
                para_idx: r.para_idx,
                field_index: r.field_index,
                citation_id: None,
                item_key: None,
                title: Some(snippet.clone()),
                current_value: Some(snippet.clone()),
                suggested_value: None,
                message: format!("Rendered bibliography entry is not cited in-text: '{snippet}'"),
            });
        }

        out
    }
}

fn is_cjk_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x4E00..=0x9FFF
            | 0x3400..=0x4DBF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x3040..=0x309F
            | 0x30A0..=0x30FF
            | 0xAC00..=0xD7AF
            | 0x1100..=0x11FF
    )
}

fn strip_cjk_adjacent_spaces(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    for (i, &ch) in chars.iter().enumerate() {
        if ch.is_whitespace() {
            let prev_cjk = i > 0 && is_cjk_char(chars[i - 1]);
            let next_cjk = i + 1 < chars.len() && is_cjk_char(chars[i + 1]);
            if prev_cjk || next_cjk {
                continue;
            }
        }
        out.push(ch);
    }
    out
}

fn normalize_title_for_crosscheck(raw: &str) -> String {
    strip_cjk_adjacent_spaces(&normalize_title_for_dedup(raw))
}

fn strip_scraped_site_suffix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some((prefix, _)) = trimmed.split_once(" | ") {
        let p = prefix.trim();
        if p.chars().filter(|c| !c.is_whitespace()).count() >= 12 {
            return p;
        }
    }
    if let Some((prefix, _)) = trimmed.rsplit_once(" | ") {
        let p = prefix.trim();
        if p.chars().filter(|c| !c.is_whitespace()).count() >= 12 {
            return p;
        }
    }
    trimmed
}

fn strip_subtitle_for_prefix(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    for sep in [": ", "：", " — ", " – ", " - "] {
        if let Some((prefix, _)) = trimmed.split_once(sep) {
            let p = prefix.trim();
            if normalize_title_for_crosscheck(p).chars().count() >= 24 {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
thread_local! {
    static NORMALIZE_CROSSCHECK_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static MATCHES_LAYERS_3_TO_5_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static FIELD_SPAN_CURSOR_STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn normalize_crosscheck_with_raw_ends(raw: &str) -> (String, Vec<usize>) {
    #[cfg(test)]
    NORMALIZE_CROSSCHECK_CALLS.with(|c| c.set(c.get() + 1));

    let mut dedup_chars: Vec<(char, usize)> = Vec::with_capacity(raw.len());
    let mut prev_space = true;
    for (byte_idx, ch) in raw.char_indices() {
        let end_idx = byte_idx + ch.len_utf8();
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                dedup_chars.push((lc, end_idx));
            }
            prev_space = false;
        } else if !prev_space {
            dedup_chars.push((' ', end_idx));
            prev_space = true;
        }
    }
    while dedup_chars.first().is_some_and(|(c, _)| *c == ' ') {
        dedup_chars.remove(0);
    }
    while dedup_chars.last().is_some_and(|(c, _)| *c == ' ') {
        dedup_chars.pop();
    }

    let mut out = String::with_capacity(dedup_chars.len());
    let mut ends = Vec::with_capacity(dedup_chars.len());
    for (i, &(ch, end_idx)) in dedup_chars.iter().enumerate() {
        if ch.is_whitespace() {
            let prev_cjk = i > 0 && is_cjk_char(dedup_chars[i - 1].0);
            let next_cjk = i + 1 < dedup_chars.len() && is_cjk_char(dedup_chars[i + 1].0);
            if prev_cjk || next_cjk {
                continue;
            }
        }
        out.push(ch);
        ends.push(end_idx);
    }
    (out, ends)
}

struct PreparedRenderedEntry<'a> {
    raw: &'a RenderedRefEntry,
    r_ascii_lower: String,
    r_lower: String,
    norm_r: String,
    norm_r_ends: Vec<usize>,
    norm_r_chars: Vec<char>,
    norm_r_nospace: Vec<char>,
    norm_r_words: HashSet<String>,
    has_4digit_year: bool,
}

impl<'a> PreparedRenderedEntry<'a> {
    fn new(raw: &'a RenderedRefEntry) -> Self {
        let r_ascii_lower = raw.text.to_ascii_lowercase();
        let r_lower = raw.text.to_lowercase();
        let (norm_r, norm_r_ends) = normalize_crosscheck_with_raw_ends(&raw.text);
        let norm_r_chars: Vec<char> = norm_r.chars().collect();
        let norm_r_nospace: Vec<char> = norm_r_chars
            .iter()
            .copied()
            .filter(|c| !c.is_whitespace())
            .collect();
        let norm_r_words: HashSet<String> = norm_r.split_whitespace().map(str::to_string).collect();
        let has_4digit_year = extract_4digit_year(&raw.text).is_some();
        Self {
            raw,
            r_ascii_lower,
            r_lower,
            norm_r,
            norm_r_ends,
            norm_r_chars,
            norm_r_nospace,
            norm_r_words,
            has_4digit_year,
        }
    }
}

struct PreparedAuthor {
    norm_a: String,
    char_len: usize,
    trimmed_lower: String,
    is_single_cjk: bool,
}

impl PreparedAuthor {
    fn new(author: &str) -> Self {
        let norm_a = normalize_title_for_crosscheck(author);
        let char_len = norm_a.chars().count();
        let trimmed_lower = author.trim().to_lowercase();
        let is_single_cjk = char_len == 1 && norm_a.chars().next().is_some_and(is_cjk_char);
        Self {
            norm_a,
            char_len,
            trimmed_lower,
            is_single_cjk,
        }
    }
}

struct PreparedCitedItem<'a> {
    raw: &'a CitedCrossCheckItem,
    authors: Vec<PreparedAuthor>,
    norm_stripped_title: Option<String>,
    norm_stripped_title_eligible: bool,
    norm_raw_title: Option<String>,
    norm_raw_title_eligible: bool,
    norm_subtitle_prefix: Option<String>,
    norm_title_chars: Vec<char>,
    title_prefix24: Option<String>,
    norm_title_nospace: Vec<char>,
    norm_title_has_cjk: bool,
    norm_title_words: Vec<String>,
    container_chars: Option<Vec<char>>,
    page_tokens_lower: Vec<String>,
    has_non_ascii_author: bool,
}

impl<'a> PreparedCitedItem<'a> {
    fn new(raw: &'a CitedCrossCheckItem) -> Self {
        let authors: Vec<PreparedAuthor> =
            raw.authors.iter().map(|a| PreparedAuthor::new(a)).collect();
        let stripped_title = raw.title.as_deref().map(strip_scraped_site_suffix);
        let norm_stripped_title = stripped_title.map(normalize_title_for_crosscheck);
        let norm_stripped_title_eligible = norm_stripped_title
            .as_deref()
            .is_some_and(|nt| nt.chars().count() >= 8 || nt.split_whitespace().count() >= 2);

        let (norm_raw_title, norm_raw_title_eligible) = match (raw.title.as_deref(), stripped_title)
        {
            (Some(title), Some(stripped)) if title != stripped => {
                let norm = normalize_title_for_crosscheck(title);
                let eligible = norm.chars().count() >= 8 || norm.split_whitespace().count() >= 2;
                (Some(norm), eligible)
            }
            _ => (None, false),
        };

        let norm_subtitle_prefix = stripped_title
            .and_then(strip_subtitle_for_prefix)
            .map(normalize_title_for_crosscheck)
            .filter(|s| s.chars().count() >= 24);

        let norm_title_chars: Vec<char> = norm_stripped_title
            .as_deref()
            .map(|s| s.chars().collect())
            .unwrap_or_default();
        let title_prefix24 = if norm_title_chars.len() >= 24 {
            Some(norm_title_chars.iter().take(24).collect())
        } else {
            None
        };
        let norm_title_nospace: Vec<char> = norm_title_chars
            .iter()
            .copied()
            .filter(|c| !c.is_whitespace())
            .collect();
        let norm_title_has_cjk = norm_title_chars.iter().copied().any(is_cjk_char);
        let norm_title_words: Vec<String> = norm_stripped_title
            .as_deref()
            .map(|nt| {
                nt.split_whitespace()
                    .filter(|w| w.chars().count() >= 2)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();

        let container_chars = raw.container_title.as_deref().and_then(|ct| {
            let chars: Vec<char> = normalize_title_for_crosscheck(ct)
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            if chars.len() >= 3 { Some(chars) } else { None }
        });

        let page_tokens_lower: Vec<String> = raw
            .pages
            .as_deref()
            .map(|pages| {
                pages
                    .split(['-', '–', '—', '\u{2212}', ',', '/', ' ', '\t'])
                    .map(|part| {
                        part.chars()
                            .filter(|c| c.is_alphanumeric())
                            .collect::<String>()
                    })
                    .filter(|tok| !tok.is_empty() && tok.chars().any(|c| c.is_ascii_digit()))
                    .map(|tok| tok.to_ascii_lowercase())
                    .collect()
            })
            .unwrap_or_default();

        let has_non_ascii_author = raw.authors.iter().any(|a| !a.is_ascii());

        Self {
            raw,
            authors,
            norm_stripped_title,
            norm_stripped_title_eligible,
            norm_raw_title,
            norm_raw_title_eligible,
            norm_subtitle_prefix,
            norm_title_chars,
            title_prefix24,
            norm_title_nospace,
            norm_title_has_cjk,
            norm_title_words,
            container_chars,
            page_tokens_lower,
            has_non_ascii_author,
        }
    }

    fn has_layer1_or_2_signals(&self) -> bool {
        self.raw.doi.as_deref().is_some_and(|d| !d.is_empty()) || self.raw.title.is_some()
    }
}

fn rendered_matches_title_prefix_prepared(
    cited: &PreparedCitedItem<'_>,
    r: &PreparedRenderedEntry<'_>,
    mut eval_author_matched: impl FnMut() -> bool,
) -> bool {
    let Some(prefix24) = cited.title_prefix24.as_deref() else {
        return false;
    };
    if let Some(y) = cited.raw.year.as_deref()
        && r.has_4digit_year
        && !r.raw.text.contains(y)
    {
        return false;
    }

    let mut search_from = 0usize;
    while let Some(rel_pos) = r.norm_r[search_from..].find(prefix24) {
        let byte_pos = search_from + rel_pos;
        let r_start = r.norm_r[..byte_pos].chars().count();
        let common_len = r
            .norm_r_chars
            .get(r_start..)
            .map(|tail| {
                cited
                    .norm_title_chars
                    .iter()
                    .zip(tail.iter())
                    .take_while(|(a, b)| a == b)
                    .count()
            })
            .unwrap_or(0);
        if common_len >= 24 {
            let end_char_idx = r_start + common_len - 1;
            let boundary_clean = r.norm_r_ends.get(end_char_idx).is_some_and(|&raw_end| {
                let after = r.raw.text.get(raw_end..).unwrap_or("").trim_start();
                after.is_empty()
                    || after.starts_with([
                        '.', '。', ',', '，', ';', '；', ':', '：', '[', ']', '(', '（', '…', '—',
                        '–',
                    ])
                    || after.starts_with("...")
            });
            if boundary_clean || common_len >= 36 || eval_author_matched() {
                return true;
            }
        }
        let step = r.norm_r[byte_pos..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1);
        search_from = byte_pos + step;
    }
    false
}

#[cfg(test)]
thread_local! {
    static TEST_LCS_CALL_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn ordered_char_lcs_ratio(needle: &[char], hay: &[char]) -> (usize, usize) {
    #[cfg(test)]
    TEST_LCS_CALL_COUNT.with(|c| c.set(c.get() + 1));

    if needle.is_empty() || hay.is_empty() {
        return (0, needle.len());
    }
    let needle_set: HashSet<char> = needle.iter().copied().collect();
    let filtered_hay: Vec<char> = hay
        .iter()
        .copied()
        .filter(|c| needle_set.contains(c))
        .collect();
    if filtered_hay.is_empty() {
        return (0, needle.len());
    }
    let m = needle.len();
    let mut dp = vec![0usize; m + 1];
    for &hc in &filtered_hay {
        let mut prev_diag = 0usize;
        for j in 0..m {
            let old = dp[j + 1];
            if hc == needle[j] {
                dp[j + 1] = prev_diag + 1;
            } else {
                dp[j + 1] = dp[j + 1].max(dp[j]);
            }
            prev_diag = old;
        }
    }
    (dp[m], m)
}

fn has_non_alnum_boundaries(hay: &str, byte_start: usize, byte_end: usize) -> bool {
    let left_ok = byte_start == 0
        || !hay[..byte_start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric);
    let right_ok = byte_end == hay.len()
        || !hay[byte_end..]
            .chars()
            .next()
            .is_some_and(char::is_alphanumeric);
    left_ok && right_ok
}

fn match_bounded_token(hay_lower: &str, tok_lower: &str) -> Option<(usize, usize)> {
    let mut search_from = 0usize;
    while let Some(rel) = hay_lower[search_from..].find(tok_lower) {
        let start = search_from + rel;
        let end = start + tok_lower.len();
        if has_non_alnum_boundaries(hay_lower, start, end) {
            return Some((start, end));
        }
        let step = hay_lower[start..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1);
        search_from = start + step;
    }
    None
}

fn pages_match_prepared(tokens_lower: &[String], r_ascii_lower: &str) -> bool {
    if tokens_lower.is_empty() {
        return false;
    }

    if let (Some(start_l), Some(end_l)) = (tokens_lower.first(), tokens_lower.get(1)) {
        let mut search_from = 0usize;
        while let Some(rel_s) = r_ascii_lower[search_from..].find(start_l.as_str()) {
            let s_pos = search_from + rel_s;
            let s_end = s_pos + start_l.len();
            if has_non_alnum_boundaries(r_ascii_lower, s_pos, s_end) {
                let tail = &r_ascii_lower[s_end..];
                let mut e_from = 0usize;
                while let Some(rel_e) = tail[e_from..].find(end_l.as_str()) {
                    let e_pos = e_from + rel_e;
                    let gap = &tail[..e_pos];
                    let gap_chars = gap.chars().count();
                    if gap_chars > 6 {
                        break;
                    }
                    let gap_valid = (1..=6).contains(&gap_chars)
                        && gap.chars().all(|c| !c.is_alphanumeric())
                        && gap.chars().any(|c| {
                            c.is_whitespace() || matches!(c, '-' | '–' | '—' | '\u{2212}' | ',')
                        });
                    if gap_valid && has_non_alnum_boundaries(tail, e_pos, e_pos + end_l.len()) {
                        return true;
                    }
                    let step = tail[e_pos..]
                        .chars()
                        .next()
                        .map(char::len_utf8)
                        .unwrap_or(1);
                    e_from = e_pos + step;
                }
            }
            let step = r_ascii_lower[s_pos..]
                .chars()
                .next()
                .map(char::len_utf8)
                .unwrap_or(1);
            search_from = s_pos + step;
        }
    }

    if tokens_lower.len() == 1
        && let Some(tok) = tokens_lower.first()
        && tok.len() >= 4
        && tok.chars().any(|c| c.is_ascii_digit())
    {
        return match_bounded_token(r_ascii_lower, tok).is_some();
    }

    false
}

fn author_shares_cjk_char(authors: &[String], raw_r: &str, year: Option<&str>) -> bool {
    let prefix = author_prefix_slice(raw_r, year);
    let prefix_chars: HashSet<char> = prefix.chars().filter(|&c| is_cjk_char(c)).collect();
    if prefix_chars.is_empty() {
        return false;
    }
    authors
        .iter()
        .flat_map(|a| a.chars())
        .filter(|&c| is_cjk_char(c))
        .any(|c| prefix_chars.contains(&c))
}

fn titles_overlap_significantly_prepared(
    cited: &PreparedCitedItem<'_>,
    r: &PreparedRenderedEntry<'_>,
) -> bool {
    let Some(norm_t) = cited.norm_stripped_title.as_deref() else {
        return false;
    };
    if norm_t.is_empty() || r.norm_r.is_empty() {
        return false;
    }
    if r.norm_r.contains(norm_t) {
        return true;
    }
    if cited.norm_title_has_cjk {
        let t_chars = &cited.norm_title_nospace;
        let r_chars = &r.norm_r_nospace;
        if t_chars.len() < 4 {
            return !t_chars.is_empty()
                && r_chars
                    .windows(t_chars.len())
                    .any(|w| w == t_chars.as_slice());
        }
        let (lcs, total) = ordered_char_lcs_ratio(t_chars, r_chars);
        return lcs * 100 >= total * 55;
    }
    if cited.norm_title_words.len() < 2 {
        return false;
    }
    let matched = cited
        .norm_title_words
        .iter()
        .filter(|w| r.norm_r_words.contains(w.as_str()))
        .count();
    matched >= 2 && matched * 2 >= cited.norm_title_words.len()
}

fn author_prefix_slice<'a>(raw_r: &'a str, year: Option<&str>) -> &'a str {
    let mut s = raw_r.trim_start();
    if let Some(rest) = s.strip_prefix('[')
        && let Some((_, tail)) = rest.split_once(']')
    {
        s = tail.trim_start();
    }
    let mut cutoff = s.len();
    if let Some(y) = year
        && let Some(pos) = s.find(y)
    {
        cutoff = cutoff.min(pos);
    }
    for delim in [". ", "。", "《", "“"] {
        if let Some(pos) = s.find(delim) {
            cutoff = cutoff.min(pos);
        }
    }
    &s[..cutoff]
}

fn author_matches_prepared(
    author: &PreparedAuthor,
    r: &PreparedRenderedEntry<'_>,
    year: Option<&str>,
) -> bool {
    if author.char_len >= 2 {
        return r.norm_r.contains(&author.norm_a) || r.r_lower.contains(&author.trimmed_lower);
    }
    if author.is_single_cjk {
        let prefix = normalize_title_for_crosscheck(author_prefix_slice(&r.raw.text, year));
        return prefix.contains(&author.norm_a);
    }
    false
}

fn matches_layers_1_and_2(cited: &PreparedCitedItem<'_>, r: &PreparedRenderedEntry<'_>) -> bool {
    // Layer 1: Exact normalized DOI match
    if let Some(ref doi) = cited.raw.doi
        && !doi.is_empty()
        && r.r_ascii_lower.contains(doi)
    {
        return true;
    }

    // Layer 2: Normalized Title Exact / Subtitle / Prefix Match
    if cited.raw.title.is_some() {
        if cited.norm_stripped_title_eligible
            && cited
                .norm_stripped_title
                .as_deref()
                .is_some_and(|nt| r.norm_r.contains(nt))
        {
            return true;
        }
        if cited.norm_raw_title_eligible
            && cited
                .norm_raw_title
                .as_deref()
                .is_some_and(|nt| r.norm_r.contains(nt))
        {
            return true;
        }
        if let Some(norm_sub) = cited.norm_subtitle_prefix.as_deref()
            && r.norm_r.contains(norm_sub)
        {
            return true;
        }
        let mut author_matched_cache: Option<bool> = None;
        if rendered_matches_title_prefix_prepared(cited, r, || {
            if let Some(cached) = author_matched_cache {
                return cached;
            }
            let matched = !cited.authors.is_empty()
                && cited
                    .authors
                    .iter()
                    .any(|a| author_matches_prepared(a, r, cited.raw.year.as_deref()));
            author_matched_cache = Some(matched);
            matched
        }) {
            return true;
        }
    }

    false
}

fn matches_layers_3_to_5(
    cited: &PreparedCitedItem<'_>,
    r: &PreparedRenderedEntry<'_>,
    colliding_nums: &HashSet<usize>,
    year_known_in_r: bool,
) -> bool {
    #[cfg(test)]
    MATCHES_LAYERS_3_TO_5_CALLS.with(|c| c.set(c.get() + 1));

    let year_in_r = if year_known_in_r {
        true
    } else {
        cited
            .raw
            .year
            .as_deref()
            .is_some_and(|y| r.raw.text.contains(y))
    };
    let leading_num_match = r
        .raw
        .leading_num
        .is_some_and(|n| cited.raw.numeric_indices.contains(&n));

    let mut author_matched_cache: Option<bool> = None;
    let mut eval_author_matched = || -> bool {
        if let Some(cached) = author_matched_cache {
            return cached;
        }
        let matched = !cited.authors.is_empty()
            && cited
                .authors
                .iter()
                .any(|a| author_matches_prepared(a, r, cited.raw.year.as_deref()));
        author_matched_cache = Some(matched);
        matched
    };

    let mut container_matches_cache: Option<bool> = None;
    let mut eval_container_matches = || -> bool {
        if let Some(cached) = container_matches_cache {
            return cached;
        }
        let matched = cited.container_chars.as_deref().is_some_and(|ct_chars| {
            let (lcs, total) = ordered_char_lcs_ratio(ct_chars, &r.norm_r_nospace);
            lcs * 100 >= total * 50
        });
        container_matches_cache = Some(matched);
        matched
    };

    // Layer 3: Year + Pages / Article-ID Anchor
    if year_in_r
        && !cited.page_tokens_lower.is_empty()
        && pages_match_prepared(&cited.page_tokens_lower, &r.r_ascii_lower)
        && (eval_author_matched()
            || leading_num_match
            || eval_container_matches()
            || (cited.norm_stripped_title.is_some() && {
                let shared_latin = cited
                    .norm_title_words
                    .iter()
                    .filter(|w| w.is_ascii() && r.norm_r_words.contains(w.as_str()))
                    .count();
                shared_latin >= 2 || {
                    let (lcs, total) =
                        ordered_char_lcs_ratio(&cited.norm_title_nospace, &r.norm_r_nospace);
                    total >= 4 && lcs * 100 >= total * 40
                }
            }))
    {
        return true;
    }

    // Layer 4: Year + Ordered Character LCS Title Similarity (for books/theses lacking pages/DOI)
    if year_in_r && cited.norm_stripped_title.is_some() {
        let (lcs, total) = ordered_char_lcs_ratio(&cited.norm_title_nospace, &r.norm_r_nospace);
        if total >= 10 && lcs * 100 >= total * 72 {
            return true;
        }
        if total >= 6
            && lcs * 100 >= total * 55
            && (leading_num_match
                || eval_container_matches()
                || author_shares_cjk_char(
                    &cited.raw.authors,
                    &r.raw.text,
                    cited.raw.year.as_deref(),
                ))
        {
            return true;
        }
    }

    // Layer 5: Author + year path
    let year_ok = year_in_r || cited.raw.year.is_none();
    if year_ok && eval_author_matched() {
        if cited.has_non_ascii_author
            && cited.raw.year.is_some()
            && cited.norm_stripped_title.is_some()
        {
            let title_overlap = titles_overlap_significantly_prepared(cited, r);
            let safe_num_match = r.raw.leading_num.is_some_and(|n| {
                cited.raw.numeric_indices.contains(&n) && !colliding_nums.contains(&n)
            });
            return title_overlap || safe_num_match;
        }
        return true;
    }

    false
}

#[cfg(test)]
fn cited_matches_prepared(
    cited: &PreparedCitedItem<'_>,
    r: &PreparedRenderedEntry<'_>,
    colliding_nums: &HashSet<usize>,
) -> bool {
    if !cited.raw.has_metadata() {
        return r
            .raw
            .leading_num
            .is_some_and(|n| cited.raw.numeric_indices.contains(&n));
    }

    matches_layers_1_and_2(cited, r) || matches_layers_3_to_5(cited, r, colliding_nums, false)
}

fn extract_zotero_bibl_json_slice(instr: &str) -> Option<&str> {
    let trimmed = instr.trim();
    let rest = trimmed.strip_prefix("ADDIN ZOTERO_BIBL")?.trim();
    let candidate = rest
        .strip_suffix("CSL_BIBLIOGRAPHY")
        .map(str::trim)
        .unwrap_or(rest);
    let start = candidate.find('{')?;
    let end = candidate.rfind('}')?;
    if end >= start {
        Some(&candidate[start..=end])
    } else {
        None
    }
}

fn extract_bibl_entry_key_or_uri(
    entry: &Value,
) -> (Option<String>, Option<String>, Option<String>) {
    match entry {
        Value::String(s) => {
            let t = s.trim();
            let k = extract_item_key_from_uri(t).map(str::to_string);
            let u = if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            };
            (k, u, None)
        }
        Value::Array(arr) => {
            let mut key = None;
            let mut uri = None;
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    if uri.is_none() {
                        uri = Some(s.to_string());
                    }
                    if key.is_none() {
                        key = extract_item_key_from_uri(s).map(str::to_string);
                    }
                }
            }
            (key, uri, None)
        }
        Value::Object(obj) => {
            let title = obj
                .get("itemData")
                .and_then(|d| d.get("title"))
                .and_then(|v| v.as_str())
                .or_else(|| obj.get("title").and_then(|v| v.as_str()))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let mut uri = obj
                .get("uri")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let mut key = uri
                .as_deref()
                .and_then(extract_item_key_from_uri)
                .map(str::to_string);
            if let Some(uris) = obj.get("uris").and_then(|v| v.as_array()) {
                for u in uris {
                    if let Some(s) = u.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        if uri.is_none() {
                            uri = Some(s.to_string());
                        }
                        if key.is_none() {
                            key = extract_item_key_from_uri(s).map(str::to_string);
                        }
                    }
                }
            }
            if key.is_none() {
                key = obj
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
            (key, uri, title)
        }
        _ => (None, None, None),
    }
}

fn extract_rendered_bibl_lines(fragment: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    // Multi-paragraph ZOTERO_BIBL slices open mid-paragraph-1 after fldChar separate
    // and end mid-paragraph-N before fldChar end. Wrapping in <w:p>...</w:p> balances
    // the outer paragraph boundary so quick_xml does not raise UnmatchedEndTag on </w:p>.
    let wrapped = format!("<w:p>{fragment}</w:p>");
    let mut reader = Reader::from_str(&wrapped);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;
    let mut in_wt = false;
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut txbx_depth = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:txbxContent" {
                    txbx_depth += 1;
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:pPr" => ppr_depth += 1,
                    "w:del" | "w:moveFrom" if ppr_depth == 0 => del_depth += 1,
                    "w:t" if ppr_depth == 0 && del_depth == 0 => in_wt = true,
                    "w:br" if ppr_depth == 0 && del_depth == 0 => {
                        let t = cur.trim();
                        if !t.is_empty() {
                            lines.push(t.to_string());
                        }
                        cur.clear();
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e))
                if fallback_depth == 0 && del_depth == 0 && ppr_depth == 0 && txbx_depth == 0 =>
            {
                match e.name().as_ref() {
                    "w:br" | "w:cr" | "w:p" => {
                        let t = cur.trim();
                        if !t.is_empty() {
                            lines.push(t.to_string());
                        }
                        cur.clear();
                    }
                    "w:tab" if !cur.is_empty() && !cur.ends_with(char::is_whitespace) => {
                        cur.push(' ');
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref e))
                if in_wt && fallback_depth == 0 && del_depth == 0 && txbx_depth == 0 =>
            {
                cur.push_str(&e.xml10_content());
            }
            Ok(Event::CData(ref e))
                if in_wt && fallback_depth == 0 && del_depth == 0 && txbx_depth == 0 =>
            {
                cur.push_str(e.as_ref());
            }
            Ok(Event::GeneralRef(ref e))
                if in_wt && fallback_depth == 0 && del_depth == 0 && txbx_depth == 0 =>
            {
                if let Ok(t) = wordx_span::decode_general_ref(e) {
                    cur.push_str(&t);
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:txbxContent" {
                    txbx_depth = txbx_depth.saturating_sub(1);
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:pPr" => ppr_depth = ppr_depth.saturating_sub(1),
                    "w:t" => in_wt = false,
                    "w:del" | "w:moveFrom" if ppr_depth == 0 => {
                        del_depth = del_depth.saturating_sub(1);
                    }
                    "w:p" => {
                        in_wt = false;
                        let t = cur.trim();
                        if !t.is_empty() {
                            lines.push(t.to_string());
                        }
                        cur.clear();
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let tail = cur.trim();
    if !tail.is_empty() {
        lines.push(tail.to_string());
    }
    lines
        .into_iter()
        .flat_map(|l| {
            l.lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .collect()
}

fn parse_leading_bib_number(entry: &str) -> Option<usize> {
    let t = entry.trim_start();
    if let Some(rest) = t.strip_prefix('[') {
        let end = rest.find(']')?;
        let inner = rest[..end].trim();
        let n = inner.parse::<usize>().ok()?;
        return (1..=999).contains(&n).then_some(n);
    }
    if let Some(rest) = t.strip_prefix('(') {
        let end = rest.find(')')?;
        let inner = rest[..end].trim();
        let n = inner.parse::<usize>().ok()?;
        return (1..=999).contains(&n).then_some(n);
    }
    let digits_end = t.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_end == 0 {
        return None;
    }
    let n = t[..digits_end].parse::<usize>().ok()?;
    if !(1..=999).contains(&n) {
        return None;
    }
    let after = &t[digits_end..];
    if after.starts_with('.')
        || after.starts_with(')')
        || after.starts_with('、')
        || after.starts_with(' ')
    {
        Some(n)
    } else {
        None
    }
}

fn parse_numeric_citation_indices(raw: &str) -> Vec<usize> {
    let mut inner = raw.trim();
    if inner.is_empty() {
        return Vec::new();
    }
    for (open, close) in [('[', ']'), ('(', ')'), ('【', '】')] {
        if let Some(stripped) = inner.strip_prefix(open).and_then(|s| s.strip_suffix(close)) {
            inner = stripped.trim();
            break;
        }
    }
    if inner.is_empty() {
        return Vec::new();
    }
    let valid_chars = inner.chars().all(|c| {
        c.is_ascii_digit()
            || matches!(
                c,
                ',' | ';' | ' ' | '-' | '\u{2013}' | '\u{2014}' | '\u{2212}'
            )
    });
    if !valid_chars || !inner.chars().any(|c| c.is_ascii_digit()) {
        return Vec::new();
    }

    let mut out = Vec::new();
    for seg in inner.split(|c| c == ',' || c == ';') {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        if let Some((a_str, b_str)) =
            seg.split_once(|c| matches!(c, '-' | '\u{2013}' | '\u{2014}' | '\u{2212}'))
        {
            if let (Ok(a), Ok(b)) = (a_str.trim().parse::<usize>(), b_str.trim().parse::<usize>())
                && (1..=999).contains(&a)
                && (a..=999).contains(&b)
                && b - a <= 50
            {
                for n in a..=b {
                    out.push(n);
                }
            }
        } else if let Ok(n) = seg.parse::<usize>()
            && (1..=999).contains(&n)
        {
            out.push(n);
        }
    }
    out
}

fn parse_author_year_segments(raw: &str) -> Vec<(String, String)> {
    let mut inner = raw.trim();
    for (open, close) in [('(', ')'), ('（', '）')] {
        if let Some(stripped) = inner.strip_prefix(open).and_then(|s| s.strip_suffix(close)) {
            inner = stripped.trim();
            break;
        }
    }
    if inner.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for seg in inner.split(|c| c == ';' || c == '；') {
        if let Some((author, year)) = parse_single_author_year_segment(seg) {
            out.push((author, year));
        }
    }
    out
}

fn parse_single_author_year_segment(seg: &str) -> Option<(String, String)> {
    let t = seg.trim();
    if t.is_empty() {
        return None;
    }

    let bytes = t.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    let mut year_info: Option<(usize, String)> = None;
    for i in 0..=bytes.len() - 4 {
        let slice = &bytes[i..i + 4];
        if slice.iter().all(|b| b.is_ascii_digit()) {
            let prev_is_digit = i > 0 && bytes[i - 1].is_ascii_digit();
            let next_is_digit = bytes.get(i + 4).is_some_and(|b| b.is_ascii_digit());
            if prev_is_digit || next_is_digit {
                continue;
            }
            let s = std::str::from_utf8(slice).ok()?;
            if s.starts_with("18") || s.starts_with("19") || s.starts_with("20") {
                year_info = Some((i, s.to_string()));
            }
        }
    }
    let (year_pos, year) = year_info?;
    let raw_before = t[..year_pos].trim_end();
    let after_year = t[year_pos + 4..].trim_start();
    // Skip segments where the matched 4-digit year is part of a year range or CJK year phrasing ending in 年.
    if raw_before
        .ends_with(|c: char| matches!(c, '-' | '–' | '—' | '\u{2212}' | '~' | '～' | '至' | '到'))
        || raw_before.to_ascii_lowercase().ends_with(" to")
        || after_year.starts_with(|c: char| {
            matches!(
                c,
                '-' | '–' | '—' | '\u{2212}' | '~' | '～' | '年' | '至' | '到'
            )
        })
    {
        return None;
    }

    const CJK_MULTI_CHAR_CONNECTORS: &[&str] = &[
        "例如", "比如", "譬如", "截至", "始于", "终于", "约于", "大约", "自从", "基于",
    ];
    const CJK_SINGLE_CHAR_PREPOSITIONS: &[&str] = &["即", "自", "从", "约", "于", "在"];

    // Structural author-clause extraction before year_pos:
    let mut clause = raw_before.trim();

    // 1) Colon delimiter: advance past the last colon and trim whitespace/punctuation.
    if let Some(colon_pos) = clause.rfind([':', '：']) {
        let after_colon = clause[colon_pos
            + if clause[colon_pos..].starts_with('：') {
                3
            } else {
                1
            }..]
            .trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, ',' | '，' | '、' | ';' | '；')
            });
        clause = after_colon;
    }

    // 2) Script-boundary extraction (CJK lead-in -> Latin author):
    if clause.chars().next().is_some_and(is_cjk_char) {
        let mut latin_start: Option<usize> = None;
        let mut prev_is_ascii_alnum = false;
        for (idx, ch) in clause.char_indices() {
            if !prev_is_ascii_alnum && ch.is_ascii_uppercase() {
                latin_start = Some(idx);
                break;
            }
            prev_is_ascii_alnum = ch.is_ascii_alphanumeric();
        }
        if let Some(idx) = latin_start {
            let head = &clause[..idx];
            let head_cjk_count = head.chars().filter(|&c| is_cjk_char(c)).count();
            if head_cjk_count <= 12
                && !CJK_MULTI_CHAR_CONNECTORS
                    .iter()
                    .any(|conn| head.contains(conn))
            {
                clause = &clause[idx..];
            }
        }
    }

    // 3) English lead-in stripping (case-driven):
    if clause.chars().next().is_some_and(|c| c.is_ascii()) {
        for _ in 0..3 {
            let trimmed = clause.trim_start();
            let Some(tok_end) = trimmed.find(char::is_whitespace) else {
                break;
            };
            let tok = &trimmed[..tok_end];
            if !tok.chars().any(|c| c.is_ascii_uppercase()) {
                clause = trimmed[tok_end..].trim_start();
            } else {
                break;
            }
        }
        let trimmed = clause.trim_start();
        let mut word_spans = Vec::new();
        let mut in_word = false;
        let mut w_start = 0usize;
        for (idx, ch) in trimmed.char_indices() {
            if ch.is_whitespace() {
                if in_word {
                    word_spans.push((w_start, idx));
                    in_word = false;
                }
            } else if !in_word {
                w_start = idx;
                in_word = true;
            }
        }
        if in_word {
            word_spans.push((w_start, trimmed.len()));
        }
        if word_spans.len() >= 3 {
            let tok0 = &trimmed[word_spans[0].0..word_spans[0].1];
            let tok1 = &trimmed[word_spans[1].0..word_spans[1].1];
            let tok2 = &trimmed[word_spans[2].0..word_spans[2].1];
            let tok0_title = tok0.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && tok0.chars().any(|c| c.is_ascii_lowercase());
            let tok1_prep = matches!(tok1, "from" | "after" | "on" | "by" | "in" | "per" | "to");
            let tok2_cap = tok2.chars().next().is_some_and(|c| c.is_ascii_uppercase());
            if tok0_title && tok1_prep && tok2_cap {
                clause = &trimmed[word_spans[2].0..];
            }
        }
    }

    // 4) Structural CJK lead-in -> CJK author:
    let trimmed_cjk = clause.trim_end_matches([',', '，', ' ']).trim();
    let cjk_core = trimmed_cjk
        .strip_suffix('等')
        .filter(|s| s.chars().count() >= 2)
        .unwrap_or(trimmed_cjk);
    if !cjk_core.is_empty() && cjk_core.chars().all(is_cjk_char) {
        let mut stripped_cjk: Option<&str> = None;
        let mut rejected_empty = false;
        'outer: for particle in ["自于", "参见", "详见", "根据", "参考", "自", "见", "据"]
        {
            for (idx, _) in cjk_core.match_indices(particle) {
                let lead_end = idx + particle.len();
                let lead_chars = cjk_core[..lead_end].chars().count();
                if (1..=4).contains(&lead_chars) {
                    let rest = &cjk_core[lead_end..];
                    let rest_chars = rest.chars().count();
                    if rest_chars == 0 {
                        rejected_empty = true;
                        break 'outer;
                    }
                    if (2..=6).contains(&rest_chars) {
                        stripped_cjk = Some(rest);
                        break 'outer;
                    }
                }
            }
        }
        if rejected_empty {
            return None;
        }
        if let Some(rest) = stripped_cjk {
            clause = rest;
        }
    }

    let before = clause
        .trim_end_matches(|c: char| matches!(c, ',' | '，' | ' '))
        .trim();
    if before.is_empty() {
        return None;
    }
    let raw_first_word = before
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | '&' | '、' | '和' | '与'))
        .next()
        .unwrap_or("")
        .trim();
    let first_word = raw_first_word
        .strip_suffix('等')
        .filter(|s| s.chars().count() >= 2 && s.chars().all(is_cjk_char))
        .unwrap_or(raw_first_word);
    if first_word.chars().count() < 2 {
        return None;
    }
    let has_year_separator =
        t[..year_pos].ends_with(|c: char| matches!(c, ',' | '，' | ' ' | '\t'));
    if first_word
        .chars()
        .any(|c| c.is_ascii_digit() || matches!(c, '-' | '–' | '—' | '\u{2212}' | '~' | '～'))
        || CJK_MULTI_CHAR_CONNECTORS
            .iter()
            .any(|conn| before.contains(conn))
        || (!has_year_separator
            && CJK_SINGLE_CHAR_PREPOSITIONS
                .iter()
                .any(|conn| before.ends_with(conn)))
    {
        return None;
    }
    let first_lower = first_word.to_ascii_lowercase();
    if matches!(
        first_lower.as_str(),
        "fig"
            | "figure"
            | "table"
            | "eq"
            | "equation"
            | "section"
            | "sec"
            | "chapter"
            | "vol"
            | "no"
            | "pp"
            | "page"
            | "ref"
            | "refs"
            | "jan"
            | "january"
            | "feb"
            | "february"
            | "mar"
            | "march"
            | "apr"
            | "april"
            | "may"
            | "jun"
            | "june"
            | "jul"
            | "july"
            | "aug"
            | "august"
            | "sep"
            | "september"
            | "oct"
            | "october"
            | "nov"
            | "november"
            | "dec"
            | "december"
            | "since"
            | "from"
            | "after"
            | "before"
            | "during"
            | "circa"
    ) {
        return None;
    }
    let starts_valid = first_word
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_uppercase() || contains_cjk_ideograph(first_word));
    if !starts_valid || before.split_whitespace().count() > 6 {
        return None;
    }
    Some((first_word.to_string(), year))
}

fn extract_bracketed_numeric_citations(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(']') else {
            break;
        };
        let candidate = &after_open[..close];
        out.extend(parse_numeric_citation_indices(candidate));
        rest = &after_open[close + 1..];
    }
    out
}

fn extract_parenthetical_author_year(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < text.len() {
        let ch = match text[i..].chars().next() {
            Some(c) => c,
            None => break,
        };
        if ch == '(' || ch == '（' {
            let close_ch = if ch == '(' { ')' } else { '）' };
            let start = i + ch.len_utf8();
            if let Some(rel_close) = text[start..].find(close_ch) {
                let inner = &text[start..start + rel_close];
                out.extend(parse_author_year_segments(inner));
                i = start + rel_close + close_ch.len_utf8();
                continue;
            }
        }
        i += ch.len_utf8();
    }
    out
}

fn strip_heading_prefix(raw: &str) -> String {
    let mut t = raw.trim();
    t = t.trim_end_matches(|c: char| matches!(c, ':' | '：' | ' '));
    // Strip optional leading numbering like "5.", "5.1 ", "IV. ", "五、"
    let mut chars = t.char_indices().peekable();
    let mut saw_num = false;
    while let Some(&(_, c)) = chars.peek() {
        if c.is_ascii_digit() || matches!(c, '.' | '、') {
            saw_num = true;
            chars.next();
        } else {
            break;
        }
    }
    if saw_num && let Some(&(idx, _)) = chars.peek() {
        t = t[idx..].trim_start();
    }
    t.trim().to_string()
}

fn is_references_heading(plain_text: &str) -> bool {
    let stripped = strip_heading_prefix(plain_text);
    if stripped.is_empty() || stripped.chars().count() > 40 {
        return false;
    }
    let lower = stripped.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "references"
            | "bibliography"
            | "works cited"
            | "literature cited"
            | "reference list"
            | "cited references"
    ) || matches!(stripped.as_str(), "参考文献" | "引用文献" | "参考书目")
}

fn is_post_references_heading(plain_text: &str, style: Option<&str>) -> bool {
    let trimmed = plain_text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let stripped = strip_heading_prefix(trimmed);
    let lower = stripped.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "appendix"
            | "appendices"
            | "acknowledgments"
            | "acknowledgements"
            | "supplementary"
            | "supplementary material"
            | "supplementary information"
            | "supporting information"
            | "figure legends"
            | "figure captions"
    ) || matches!(stripped.as_str(), "附录" | "致谢" | "补充材料")
    {
        return true;
    }
    style.is_some_and(|st| {
        let sl = st.to_ascii_lowercase();
        (sl.starts_with("heading") || sl.contains("heading1") || sl.contains("heading2"))
            && !is_references_heading(trimmed)
    })
}

fn merge_sorted_field_spans(spans: &[ByteSpan]) -> Vec<ByteSpan> {
    let mut sorted: Vec<ByteSpan> = spans
        .iter()
        .copied()
        .filter(|sp| sp.start < sp.end)
        .collect();
    sorted.sort_unstable_by_key(|sp| (sp.start, sp.end));
    let mut merged: Vec<ByteSpan> = Vec::with_capacity(sorted.len());
    for sp in sorted {
        if let Some(last) = merged.last_mut()
            && sp.start <= last.end
        {
            if sp.end > last.end {
                last.end = sp.end;
            }
        } else {
            merged.push(sp);
        }
    }
    merged
}

fn extract_paragraph_text_outside_fields(
    para_xml: &str,
    para_start: usize,
    field_spans: &[ByteSpan],
) -> String {
    let mut out = String::new();
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);
    let mut in_wt = false;
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut span_idx = field_spans.partition_point(|sp| sp.end <= para_start);

    loop {
        let pos = reader.buffer_position() as usize;
        let abs_pos = para_start + pos;
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:txbxContent" {
                    txbx_depth += 1;
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:del" | "w:moveFrom" => del_depth += 1,
                    "w:t" if del_depth == 0 => {
                        while field_spans
                            .get(span_idx)
                            .is_some_and(|sp| sp.end <= abs_pos)
                        {
                            #[cfg(test)]
                            FIELD_SPAN_CURSOR_STEPS.with(|c| c.set(c.get() + 1));
                            span_idx += 1;
                        }
                        let inside_field = field_spans
                            .get(span_idx)
                            .is_some_and(|sp| sp.start <= abs_pos && abs_pos < sp.end);
                        if !inside_field {
                            in_wt = true;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref e))
                if in_wt && fallback_depth == 0 && del_depth == 0 && txbx_depth == 0 =>
            {
                out.push_str(&e.xml10_content());
            }
            Ok(Event::CData(ref e))
                if in_wt && fallback_depth == 0 && del_depth == 0 && txbx_depth == 0 =>
            {
                out.push_str(e.as_ref());
            }
            Ok(Event::GeneralRef(ref e))
                if in_wt && fallback_depth == 0 && del_depth == 0 && txbx_depth == 0 =>
            {
                if let Ok(t) = wordx_span::decode_general_ref(e) {
                    out.push_str(&t);
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qn.as_ref() == "w:txbxContent" {
                    txbx_depth = txbx_depth.saturating_sub(1);
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:t" => in_wt = false,
                    "w:del" | "w:moveFrom" => del_depth = del_depth.saturating_sub(1),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    out
}

fn starts_with_back_matter_label(lower: &str, label: &str) -> bool {
    let Some(rest) = lower.strip_prefix(label) else {
        return false;
    };
    rest.is_empty()
        || rest.starts_with(|c: char| matches!(c, ':' | '：' | ' ' | '\t' | '-' | '–' | '—' | '.'))
}

fn is_post_references_boundary(plain_text: &str, style: Option<&str>) -> bool {
    if is_post_references_heading(plain_text, style) {
        return true;
    }
    let trimmed = plain_text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if style.is_some_and(|st| {
        let sl = st.to_ascii_lowercase();
        (sl.starts_with("title") || sl.starts_with("subtitle")) && !is_references_heading(trimmed)
    }) {
        return true;
    }

    let lower = trimmed.to_ascii_lowercase();
    if starts_with_back_matter_label(&lower, "abstract")
        || starts_with_back_matter_label(&lower, "key words")
        || starts_with_back_matter_label(&lower, "keywords")
        || starts_with_back_matter_label(&lower, "key word")
        || starts_with_back_matter_label(&lower, "keyword")
        || starts_with_back_matter_label(&lower, "appendix")
        || starts_with_back_matter_label(&lower, "appendices")
        || starts_with_back_matter_label(&lower, "acknowledgements")
        || starts_with_back_matter_label(&lower, "acknowledgments")
        || starts_with_back_matter_label(&lower, "acknowledgement")
        || starts_with_back_matter_label(&lower, "acknowledgment")
        || starts_with_back_matter_label(&lower, "funding")
        || starts_with_back_matter_label(&lower, "author contributions")
        || starts_with_back_matter_label(&lower, "competing interests")
        || starts_with_back_matter_label(&lower, "conflict of interest")
        || starts_with_back_matter_label(&lower, "data availability")
    {
        return !looks_like_bib_reference_line(trimmed);
    }

    const CJK_BACK_MATTER_PREFIXES: &[&str] = &[
        "致谢",
        "鸣谢",
        "谢辞",
        "附录",
        "补充材料",
        "摘要",
        "关键词",
        "作者简介",
        "基金项目",
        "中图分类号",
        "通讯作者",
        "通信作者",
    ];
    for pfx in CJK_BACK_MATTER_PREFIXES {
        if let Some(rest) = trimmed.strip_prefix(pfx)
            && (rest.is_empty()
                || rest.starts_with(|c: char| {
                    matches!(c, ':' | '：' | ' ' | '\t' | '　' | '—' | '-' | '–')
                        || (*pfx == "附录"
                            && (c.is_ascii_alphanumeric()
                                || matches!(
                                    c,
                                    '一' | '二'
                                        | '三'
                                        | '四'
                                        | '五'
                                        | '六'
                                        | '七'
                                        | '八'
                                        | '九'
                                        | '十'
                                )))
                }))
        {
            return true;
        }
    }

    false
}

fn has_standalone_4digit_year(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 4 {
        return false;
    }
    for i in 0..=bytes.len() - 4 {
        let slice = &bytes[i..i + 4];
        if slice.iter().all(|b| b.is_ascii_digit()) {
            let prev_is_digit = i > 0 && bytes[i - 1].is_ascii_digit();
            let next_is_digit = bytes.get(i + 4).is_some_and(|b| b.is_ascii_digit());
            if !prev_is_digit
                && !next_is_digit
                && let Ok(s) = std::str::from_utf8(slice)
                && (s.starts_with("18") || s.starts_with("19") || s.starts_with("20"))
            {
                return true;
            }
        }
    }
    false
}

fn looks_like_bib_reference_line(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    const DOC_TYPE_MARKERS: &[&str] = &[
        "[J]", "[M]", "[C]", "[D]", "[R]", "[S]", "[P]", "[N]", "[Z]", "[EB/OL]", "[J/OL]",
        "[M/OL]", "[DB/OL]",
    ];
    if DOC_TYPE_MARKERS.iter().any(|m| trimmed.contains(m)) {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("doi:") || lower.contains("doi.org/") || lower.contains("arxiv:") {
        return true;
    }
    has_standalone_4digit_year(trimmed)
        && (trimmed.contains('.') || trimmed.contains('(') || trimmed.contains(':'))
}

fn is_post_ref_byline_or_affiliation(text: &str, para_xml: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || looks_like_bib_reference_line(trimmed) {
        return false;
    }
    if looks_like_affiliation_block(trimmed) {
        return true;
    }
    if !ends_with_prose_sentence(trimmed)
        && parse_leading_bib_number(trimmed).is_none()
        && trimmed.chars().count() <= 250
        && has_postal_code_token(trimmed)
        && (trimmed.contains(',')
            || trimmed.contains('，')
            || trimmed.contains(';')
            || trimmed.contains('；'))
    {
        return true;
    }
    if parse_leading_bib_number(trimmed).is_some() || ends_with_prose_sentence(trimmed) {
        return false;
    }
    // Author byline after numbered references: e.g. "ZHANG San^1, LI Si^2*" or "Zhang San1, Li Si2*"
    if scan_top_level_para_xml(para_xml, |qname, e, in_ppr, run_depth| {
        qname == "w:vertAlign"
            && !in_ppr
            && run_depth > 0
            && attr_w_val_matches(e, |v| v.trim().eq_ignore_ascii_case("superscript"))
    }) {
        return true;
    }
    let has_corr_or_aff_digits = trimmed.chars().any(is_corresponding_marker)
        || trimmed
            .split(|c: char| matches!(c, ',' | '，' | '、' | ';'))
            .any(|part| {
                let p = part.trim();
                let has_letter = p
                    .chars()
                    .any(|c| c.is_alphabetic() || contains_cjk_ideograph(p));
                let ends_with_small_digit = p
                    .trim_end_matches(is_corresponding_marker)
                    .chars()
                    .last()
                    .is_some_and(|c| c.is_ascii_digit());
                has_letter && ends_with_small_digit
            });
    has_corr_or_aff_digits && trimmed.chars().count() <= 200
}

fn upcoming_paras_signal_back_matter(rest: &[wordx_span::ParagraphSpan], xml: &str) -> bool {
    let mut checked = 0usize;
    for np in rest {
        let t = np.plain_text.trim();
        if t.is_empty() {
            continue;
        }
        checked += 1;
        if parse_leading_bib_number(t).is_some() && looks_like_bib_reference_line(t) {
            return false;
        }
        if is_post_references_boundary(t, np.style.as_deref())
            || is_post_ref_byline_or_affiliation(t, np.span.slice(xml))
        {
            return true;
        }
        if checked >= 3 {
            break;
        }
    }
    false
}

fn scan_part_paragraphs_for_language_and_refs(
    part_name: &str,
    xml: &str,
    index: &DocumentIndex,
    zotero_bibl_spans: &[ByteSpan],
    field_spans: &[ByteSpan],
    lang_tracker: &mut LanguageAuditTracker,
    bib_crosscheck: &mut BibCrossCheckTracker,
) {
    let is_main_doc = part_name == "word/document.xml" || part_name.ends_with("/document.xml");
    let mut in_references_section = false;
    let mut seen_zotero_bibl_in_refs = false;
    let mut seen_numbered_ref_in_section = false;
    let mut prose_outside_refs: Vec<(usize, String)> = Vec::new();

    for (i, p) in index.paragraphs.iter().enumerate() {
        let overlaps_zotero_bibl = zotero_bibl_spans
            .iter()
            .any(|sp| sp.start < p.span.end && p.span.start < sp.end);
        let text = p.plain_text.trim();

        if is_main_doc {
            if is_references_heading(text) {
                if text.contains("参考文献") || text.contains("引用文献") {
                    lang_tracker.note_doc_cjk_signal();
                }
                in_references_section = true;
                seen_zotero_bibl_in_refs = false;
                seen_numbered_ref_in_section = false;
                continue;
            }
            if in_references_section {
                if overlaps_zotero_bibl {
                    seen_zotero_bibl_in_refs = true;
                    continue;
                }
                if seen_zotero_bibl_in_refs {
                    // Passed the end of ADDIN ZOTERO_BIBL (`fldChar="end"`): stop feeding
                    // subsequent post-bibliography paragraphs into rendered reference scanning.
                    in_references_section = false;
                    seen_zotero_bibl_in_refs = false;
                    seen_numbered_ref_in_section = false;
                } else if !text.is_empty() {
                    let p_xml = p.span.slice(xml);
                    let is_boundary = is_post_references_boundary(text, p.style.as_deref())
                        || (seen_numbered_ref_in_section
                            && is_post_ref_byline_or_affiliation(text, p_xml))
                        || (seen_numbered_ref_in_section
                            && parse_leading_bib_number(text).is_none()
                            && !looks_like_bib_reference_line(text)
                            && upcoming_paras_signal_back_matter(&index.paragraphs[i + 1..], xml));
                    if is_boundary {
                        in_references_section = false;
                        seen_numbered_ref_in_section = false;
                    } else {
                        if parse_leading_bib_number(text).is_some() {
                            seen_numbered_ref_in_section = true;
                        }
                        bib_crosscheck.record_rendered_reference_paragraph(
                            part_name,
                            p.index,
                            text,
                            seen_numbered_ref_in_section,
                        );
                        continue;
                    }
                } else {
                    continue;
                }
            }
        }

        if !overlaps_zotero_bibl && !text.is_empty() {
            let outside =
                extract_paragraph_text_outside_fields(p.span.slice(xml), p.span.start, field_spans);
            if contains_cjk_ideograph(&outside) {
                lang_tracker.note_doc_cjk_signal();
            }
            if !outside.trim().is_empty() {
                prose_outside_refs.push((p.index, outside));
            }
        }
    }

    for (p_idx, outside) in prose_outside_refs {
        bib_crosscheck
            .pending_prose_citations
            .push((part_name.to_string(), p_idx, outside));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use crate::backend::ZoteroLiveBuilder;
    use crate::custom_props::{default_zotero_pref_xml, ensure_zotero_prefs};

    fn wrap_doc(body: &str) -> String {
        format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">{body}</w:document>"#
        )
    }

    fn make_entry(key: &str, title: &str, year: &str, id: i64) -> BibEntry {
        BibEntry {
            key: key.to_string(),
            uri: format!("http://zotero.org/users/100/items/{key}"),
            title: title.to_string(),
            first_author: "Author".to_string(),
            year: year.to_string(),
            csl_json: json!({
                "id": id,
                "type": "article-journal",
                "title": title,
                "issued": { "date-parts": [[year.parse::<i64>().unwrap_or(2020)]] }
            }),
        }
    }

    #[test]
    fn audit_clean_document_with_matching_library_and_prefs() {
        let e1 = make_entry("KEY00001", "Adaptive Mesh Dynamics", "2020", 1);
        let f1 =
            ZoteroLiveBuilder::build_field_xml("citA1111", &[e1.clone()], "(1)", false).unwrap();
        let bib = crate::backend::build_zotero_bib_field_xml(&wordx_span::RunStyle::default());
        let doc = wrap_doc(&format!("<w:body><w:p>{f1}</w:p><w:p>{bib}</w:p></w:body>"));

        let pref_inner =
            default_zotero_pref_xml(Some("http://www.zotero.org/styles/nature"), "sess1")
                .replace(r#"hasBibliography="0""#, r#"hasBibliography="1""#);
        let custom = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">
  <property fmtid="{{D5CDD505-2E9C-101B-9397-08002B2CF9AE}}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>{}</vt:lpwstr></property>
</Properties>"#,
            wordx_span::escape_xml_text(&pref_inner)
        );

        let lib = vec![e1];
        let rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            Some(&lib),
            Some(&lib),
            CitationAuditOptions::default(),
        )
        .unwrap();

        assert!(rep.is_clean, "expected clean report, got: {rep:?}");
        assert_eq!(rep.total_citations, 1);
        assert_eq!(rep.total_bibliographies, 1);
        assert_eq!(rep.unique_cited_items, 1);
        assert!(rep.prefs_present);
    }

    #[test]
    fn audit_detects_duplicates_across_parts_orphans_track_hazards_prefs_missing_stale_uncited() {
        let old_e1 = make_entry("KEY00001", "Old Title", "2019", 1);
        let missing_e = make_entry("MISS0002", "Missing From DB", "2021", 2);
        let lib_e1 = make_entry("KEY00001", "Updated Title", "2020", 1);
        let uncited_e = make_entry("UNCIT003", "Uncited Paper", "2023", 3);

        let f_doc =
            ZoteroLiveBuilder::build_field_xml("dupID123", &[old_e1], "(1)", false).unwrap();
        let f_note =
            ZoteroLiveBuilder::build_field_xml("dupID123", &[missing_e], "(2)", false).unwrap();

        let doc = wrap_doc(&format!(
            concat!(
                r#"<w:body>"#,
                r#"<w:p>{}</w:p>"#,
                r#"<w:p><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                r#"<w:p><w:ins w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Lee&lt;/Author&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>(Lee)</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:ins></w:p>"#,
                r#"<w:p><w:ins w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:sdt><w:sdtPr><w:tag w:val="MENDELEY_CITATION_v3_1"/></w:sdtPr><w:sdtContent><w:r><w:t>(Mendeley)</w:t></w:r></w:sdtContent></w:sdt></w:ins></w:p>"#,
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN NE.Ref {{bad}} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:ins w:id="3" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>[NE]</w:t></w:r></w:ins><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                r#"</w:body>"#
            ),
            f_doc
        ));
        let footnotes = format!(
            r#"<w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="1"><w:p>{f_note}</w:p></w:footnote></w:footnotes>"#
        );

        let (custom, _) = ensure_zotero_prefs(None, None, "sess2").unwrap();
        // Force hasBibliography="1" with no ADDIN ZOTERO_BIBL field to trigger mismatch
        let custom_bad = custom
            .replace(r#"hasBibliography="0""#, r#"hasBibliography="1""#)
            .replace(
                "hasBibliography=&quot;0&quot;",
                "hasBibliography=&quot;1&quot;",
            );

        let lib = vec![lib_e1, uncited_e];
        let rep = audit_citations_in_parts_with_options(
            &[
                ("word/document.xml", &doc),
                ("word/footnotes.xml", &footnotes),
            ],
            Some(&custom_bad),
            Some(&lib),
            Some(&lib),
            CitationAuditOptions::default(),
        )
        .unwrap();

        assert!(!rep.is_clean);
        assert_eq!(rep.orphan_fld_chars.len(), 1);
        assert_eq!(rep.orphan_fld_chars[0].kind, "unmatched_end");

        assert_eq!(rep.duplicate_citation_ids.len(), 1);
        assert_eq!(rep.duplicate_citation_ids[0].citation_id, "dupID123");
        assert_eq!(rep.duplicate_citation_ids[0].locations.len(), 2);

        // EndNote, Mendeley SDT, NoteExpress Track Changes hazards
        assert_eq!(rep.track_changes_hazards.len(), 3);
        let managers: Vec<&str> = rep
            .track_changes_hazards
            .iter()
            .map(|h| h.manager.as_str())
            .collect();
        assert_eq!(managers, vec!["endnote", "noteexpress", "mendeley"]);

        assert!(
            rep.preference_issues
                .iter()
                .any(|p| p.kind == "has_bibliography_mismatch")
        );
        assert_eq!(rep.missing_items.len(), 1);
        assert_eq!(rep.missing_items[0].key, "MISS0002");

        assert_eq!(rep.stale_items.len(), 1);
        assert_eq!(rep.stale_items[0].key, "KEY00001");
        assert_eq!(rep.stale_items[0].reasons.len(), 2);

        assert_eq!(rep.uncited_items.len(), 1);
        assert_eq!(rep.uncited_items[0].key, "UNCIT003");

        let (c_keys, c_dois) = collect_cited_keys_and_dois(&[
            ("word/document.xml", &doc),
            ("word/footnotes.xml", &footnotes),
        ])
        .unwrap();
        assert!(c_keys.contains(&"KEY00001".to_string()));
        assert!(c_keys.contains(&"MISS0002".to_string()));
        assert!(!c_keys.contains(&"UNCIT003".to_string()));
        assert!(c_dois.is_empty());
    }

    #[test]
    fn detects_naked_superscripts_and_ignores_exponents_units_affiliations_and_fields() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            // p0: author affiliations (ignored)
            r#"<w:p><w:r><w:t>Alice Chen</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,*</w:t></w:r><w:r><w:t>, Bob Lee</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r></w:p>"#,
            // p1: institution affiliation (ignored)
            r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t>Department of Climate Dynamics, University of Example</w:t></w:r></w:p>"#,
            // p2: valid physics units, exponents, ordinals, math, dynamic Zotero field (all ignored)
            r#"<w:p><w:r><w:t xml:space="preserve">Wind 5 m s</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−1</w:t></w:r><w:r><w:t xml:space="preserve"> at 10</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r><w:r><w:t xml:space="preserve"> on 2</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>nd</w:t></w:r><w:r><w:t xml:space="preserve"> day at 25</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>°</w:t></w:r><w:r><w:t>C</w:t></w:r>"#,
            r#"<m:oMath><m:sSup><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup></m:oMath>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"Z1","citationItems":[{"id":1}]} </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:t>.</w:t></w:r></w:p>"#,
            // p3: naked citation "12", split range "40–42", placeholder "xx"
            r#"<w:p w14:paraId="AA00BB11"><w:r><w:t>Recent studies report weakening</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>12</w:t></w:r><w:r><w:t xml:space="preserve"> and expansion</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>40</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>–42</w:t></w:r><w:r><w:t xml:space="preserve"> pending cite</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>xx</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p>"#,
            // p4: leaked multi-word superscript
            r#"<w:p><w:r><w:t>Note </w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t xml:space="preserve">this phrase leaked </w:t></w:r><w:r><w:t>into prose.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let idx = DocumentIndex::parse(doc).unwrap();
        let findings = scan_superscript_findings_in_part("word/document.xml", doc, &idx);
        let naked: Vec<&SuperscriptFinding> = findings
            .iter()
            .filter(|f| f.kind == SuperscriptIssueKind::NakedCitation)
            .collect();
        let leaks: Vec<&SuperscriptFinding> = findings
            .iter()
            .filter(|f| f.kind == SuperscriptIssueKind::SuperscriptLeak)
            .collect();

        assert_eq!(naked.len(), 3, "naked findings: {naked:?}");
        assert_eq!(naked[0].text, "12");
        assert_eq!(naked[0].para_idx, Some(3));
        assert_eq!(naked[0].para_id.as_deref(), Some("AA00BB11"));
        assert_eq!(naked[1].text, "40–42");
        assert_eq!(naked[2].text, "xx");

        assert_eq!(leaks.len(), 1, "leak findings: {leaks:?}");
        assert_eq!(leaks[0].para_idx, Some(4));
        assert_eq!(leaks[0].text, "this phrase leaked ");

        let audit_rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", doc)],
            None,
            None,
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert_eq!(audit_rep.naked_superscripts.len(), 3);
        assert!(!audit_rep.is_clean);
    }

    #[test]
    fn handles_single_digit_en_dash_ranges_and_cjk_superscripts_without_panics() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:r><w:t>Single-digit ranges</w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1–2</w:t></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> and </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,2,4–6</w:t></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> and CJK </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>这是意外泄露到正文中的上标长句子</w:t></w:r>"#,
            r#"<w:r><w:t xml:space="preserve"> on the </w:t></w:r>"#,
            r#"<w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2nd</w:t></w:r>"#,
            r#"<w:r><w:t> attempt.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );

        let idx = DocumentIndex::parse(doc).unwrap();
        let findings = scan_superscript_findings_in_part("word/document.xml", doc, &idx);
        let naked: Vec<&str> = findings
            .iter()
            .filter(|f| f.kind == SuperscriptIssueKind::NakedCitation)
            .map(|f| f.text.as_str())
            .collect();
        let leaks: Vec<&str> = findings
            .iter()
            .filter(|f| f.kind == SuperscriptIssueKind::SuperscriptLeak)
            .map(|f| f.text.as_str())
            .collect();

        assert_eq!(naked, vec!["1–2", "1,2,4–6"]);
        assert_eq!(leaks, vec!["这是意外泄露到正文中的上标长句子"]);
    }

    #[test]
    fn audit_detects_duplicate_bibliography_works_by_doi_and_title_year() {
        let mut doi_a = make_entry("DOIKEY11", "Adaptive Mesh Weakening", "2024", 10);
        doi_a.csl_json["DOI"] = json!("10.1038/s41558-024-0001-x");
        let mut doi_b = make_entry("DOIKEY22", "Adaptive Mesh Weakening (Preprint)", "2024", 11);
        doi_b.csl_json["DOI"] = json!("https://doi.org/10.1038/S41558-024-0001-X");

        let ty_a = make_entry("TTLKEY11", "Arctic Amplification Dynamics.", "2023", 12);
        let ty_b = make_entry("TTLKEY22", "arctic  amplification dynamics", "2023", 13);

        let f1 = ZoteroLiveBuilder::build_field_xml("cidD1", &[doi_a], "1", true).unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml("cidD2", &[doi_b], "2", true).unwrap();
        let f3 = ZoteroLiveBuilder::build_field_xml("cidT1", &[ty_a], "3", true).unwrap();
        let f4 = ZoteroLiveBuilder::build_field_xml("cidT2", &[ty_b], "4", true).unwrap();
        let bib = crate::backend::build_zotero_bib_field_xml(&wordx_span::RunStyle::default());
        let doc = wrap_doc(&format!(
            "<w:body><w:p>{f1}{f2}{f3}{f4}</w:p><w:p>{bib}</w:p></w:body>"
        ));

        let (custom, _) = ensure_zotero_prefs(None, None, "sess_dup").unwrap();
        let custom_bib = custom
            .replace(r#"hasBibliography="0""#, r#"hasBibliography="1""#)
            .replace(
                "hasBibliography=&quot;0&quot;",
                "hasBibliography=&quot;1&quot;",
            );

        let rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom_bib),
            None,
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(!rep.is_clean);
        assert_eq!(rep.duplicate_bibliography_works.len(), 2);
        assert_eq!(rep.issue_count, 2);
        let by_doi = rep
            .duplicate_bibliography_works
            .iter()
            .find(|d| d.canonical_reason == "same_normalized_doi")
            .unwrap();
        assert_eq!(by_doi.normalized_match, "10.1038/s41558-024-0001-x");
        assert_eq!(by_doi.item_keys, vec!["DOIKEY11", "DOIKEY22"]);
        assert_eq!(by_doi.field_ids, vec!["cidD1", "cidD2"]);

        let by_ty = rep
            .duplicate_bibliography_works
            .iter()
            .find(|d| d.canonical_reason == "same_title_and_year")
            .unwrap();
        assert_eq!(
            by_ty.normalized_match,
            "arctic amplification dynamics::2023"
        );
        assert_eq!(by_ty.item_keys, vec!["TTLKEY11", "TTLKEY22"]);
        assert_eq!(by_ty.field_ids, vec!["cidT1", "cidT2"]);
    }

    #[test]
    fn audit_flags_unsplit_cjk_creators_and_placeholder_pdf_titles_and_preserves_compat_json() {
        // Malformed cited item: unsplit CJK personal name {"family": "张三"} + raw draft_2025.pdf title.
        let mut dirty_cited = make_entry("CJKDIRTY", "draft_2025.pdf", "2025", 101);
        dirty_cited.csl_json["author"] = json!([
            { "family": "张三" },
            { "family": "清华大学" },
            { "literal": "李四" },
            { "family": "王", "given": "五" }
        ]);
        // Library item also has unsplit CJK editor & uppercase .PDF filename placeholder;
        // clean item with "PDF" in prose title must NOT be flagged.
        let mut dirty_lib = make_entry("LIBDIRTY", "Review_v2.PDF", "2024", 102);
        dirty_lib.csl_json["editor"] = json!([{ "family": "欧阳明", "given": "" }]);
        let mut clean_pdf_prose = make_entry(
            "CLEANPDF",
            "Automated extraction of tables from PDF documents",
            "2024",
            103,
        );
        clean_pdf_prose.csl_json["author"] = json!([{ "literal": "李四" }]);

        let f1 = ZoteroLiveBuilder::build_field_xml("cidCjk1", &[dirty_cited.clone()], "(1)", true)
            .unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml(
            "cidClean1",
            &[clean_pdf_prose.clone()],
            "(2)",
            true,
        )
        .unwrap();
        let bib = crate::backend::build_zotero_bib_field_xml(&wordx_span::RunStyle::default());
        let doc = wrap_doc(&format!(
            "<w:body><w:p>{f1}{f2}</w:p><w:p>{bib}</w:p></w:body>"
        ));

        let (custom, _) = ensure_zotero_prefs(None, None, "sess_hygiene").unwrap();
        let custom_bib = custom
            .replace(r#"hasBibliography="0""#, r#"hasBibliography="1""#)
            .replace(
                "hasBibliography=&quot;0&quot;",
                "hasBibliography=&quot;1&quot;",
            );

        let library = vec![dirty_cited, dirty_lib, clean_pdf_prose];
        let rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom_bib),
            Some(&library),
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();

        assert!(!rep.is_clean);
        assert_eq!(rep.cjk_unsplit_creators.len(), 2);
        assert_eq!(rep.placeholder_pdf_titles.len(), 2);
        assert_eq!(rep.issue_count, 4);

        let cited_cjk = rep
            .cjk_unsplit_creators
            .iter()
            .find(|w| w.item_key == "CJKDIRTY")
            .unwrap();
        assert_eq!(cited_cjk.family, "张三");
        assert_eq!(cited_cjk.role, "author");
        assert_eq!(cited_cjk.source, "cited_and_library");
        assert_eq!(cited_cjk.locations.len(), 1);

        let lib_cjk = rep
            .cjk_unsplit_creators
            .iter()
            .find(|w| w.item_key == "LIBDIRTY")
            .unwrap();
        assert_eq!(lib_cjk.family, "欧阳明");
        assert_eq!(lib_cjk.role, "editor");
        assert_eq!(lib_cjk.source, "library");
        assert!(lib_cjk.locations.is_empty());

        let pdf_titles: Vec<&str> = rep
            .placeholder_pdf_titles
            .iter()
            .map(|w| w.title.as_str())
            .collect();
        assert!(pdf_titles.contains(&"draft_2025.pdf"));
        assert!(pdf_titles.contains(&"Review_v2.PDF"));
        assert!(!pdf_titles.iter().any(|t| t.contains("PDF documents")));

        // Verify backward-compatible JSON deserialization when new fields are omitted.
        let mut legacy_val = serde_json::to_value(&rep).unwrap();
        let obj = legacy_val.as_object_mut().unwrap();
        obj.remove("cjk_unsplit_creators");
        obj.remove("placeholder_pdf_titles");
        let parsed_legacy: CiteAuditReport = serde_json::from_value(legacy_val).unwrap();
        assert!(parsed_legacy.cjk_unsplit_creators.is_empty());
        assert!(parsed_legacy.placeholder_pdf_titles.is_empty());
    }

    #[test]
    fn audit_flags_missing_and_non_bcp47_language_tags_in_gbt_and_mixed_bib() {
        let mut en_missing = make_entry("ENMISS1", "Ocean Heat Uptake", "2022", 201);
        en_missing.csl_json["author"] = json!([{ "family": "Smith", "given": "A." }]);

        let mut cjk_non_bcp = make_entry("CJKINV2", "大气环流特征分析", "2023", 202);
        cjk_non_bcp.csl_json["author"] = json!([{ "family": "张", "given": "三" }]);
        cjk_non_bcp.csl_json["language"] = json!("中文");

        let mut en_non_bcp = make_entry("ENINV3", "Cloud Feedback Sensitivity", "2021", 203);
        en_non_bcp.csl_json["language"] = json!("English");

        let mut valid_zh = make_entry("ZHOK04", "全球气候变化研究", "2024", 204);
        valid_zh.csl_json["language"] = json!("zh-CN");

        let f1 = ZoteroLiveBuilder::build_field_xml("cidL1", &[en_missing], "[1]", true).unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml("cidL2", &[cjk_non_bcp], "[2]", true).unwrap();
        let f3 = ZoteroLiveBuilder::build_field_xml("cidL3", &[en_non_bcp], "[3]", true).unwrap();
        let f4 = ZoteroLiveBuilder::build_field_xml("cidL4", &[valid_zh], "[4]", true).unwrap();

        let doc = wrap_doc(&format!("<w:body><w:p>{f1}{f2}{f3}{f4}</w:p></w:body>"));
        let pref_inner = default_zotero_pref_xml(
            Some("http://www.zotero.org/styles/china-national-standard-gb-t-7714-2015-numeric"),
            "sess_lang",
        );
        let custom = format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/custom-properties" xmlns:vt="http://schemas.openxmlformats.org/officeDocument/2006/docPropsVTypes">
  <property fmtid="{{D5CDD505-2E9C-101B-9397-08002B2CF9AE}}" pid="2" name="ZOTERO_PREF_1"><vt:lpwstr>{}</vt:lpwstr></property>
</Properties>"#,
            wordx_span::escape_xml_text(&pref_inner)
        );

        let rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            None,
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(!rep.is_clean);

        let missing_lang: Vec<&AuditFinding> = rep
            .findings
            .iter()
            .filter(|f| f.code == "ZOTERO_LANGUAGE_MISSING")
            .collect();
        assert_eq!(missing_lang.len(), 1);
        assert_eq!(missing_lang[0].item_key.as_deref(), Some("ENMISS1"));
        assert_eq!(missing_lang[0].suggested_value.as_deref(), Some("en"));

        let invalid_lang: Vec<&AuditFinding> = rep
            .findings
            .iter()
            .filter(|f| f.code == "ZOTERO_LANGUAGE_NON_BCP47")
            .collect();
        assert_eq!(invalid_lang.len(), 2);
        let cjk_f = invalid_lang
            .iter()
            .find(|f| f.item_key.as_deref() == Some("CJKINV2"))
            .unwrap();
        assert_eq!(cjk_f.current_value.as_deref(), Some("中文"));
        assert_eq!(cjk_f.suggested_value.as_deref(), Some("zh-CN"));
        let en_f = invalid_lang
            .iter()
            .find(|f| f.item_key.as_deref() == Some("ENINV3"))
            .unwrap();
        assert_eq!(en_f.current_value.as_deref(), Some("English"));
        assert_eq!(en_f.suggested_value.as_deref(), Some("en"));
    }

    #[test]
    fn audit_detects_modified_lock_state_on_zotero_citations() {
        let e1 = make_entry("LOCK01", "Locked Study", "2020", 301);
        let e2 = make_entry("LOCK02", "Note Mismatch Study", "2021", 302);
        let e3 = make_entry("LOCK03", "Manual Flag Study", "2022", 303);

        // 1. User manually edited display text in Word without updating CSL cache
        let f_edited = ZoteroLiveBuilder::build_field_xml("cidLk1", &[e1], "(Smith, 2020)", false)
            .unwrap()
            .replace("<w:t>(Smith, 2020)</w:t>", "<w:t>(Smith, 2020, p. 4)</w:t>");
        // 2. Inline document.xml citation carrying noteIndex > 0
        let f_note_idx = ZoteroLiveBuilder::build_field_xml_with_specs_and_note_index(
            "cidLk2",
            &[crate::backend::ResolvedCitationItem {
                entry: e2,
                spec: crate::backend::CitationItemSpec {
                    key: "LOCK02".to_string(),
                    ..Default::default()
                },
            }],
            "(Lee, 2021)",
            false,
            &wordx_span::RunStyle::default(),
            4,
        )
        .unwrap();
        // 3. Explicit manual/dontUpdate flag in properties
        let f_manual = ZoteroLiveBuilder::build_field_xml("cidLk3", &[e3], "(Chen, 2022)", false)
            .unwrap()
            .replace(r#""unsorted":false"#, r#""unsorted":false,"manual":true"#);

        let doc = wrap_doc(&format!(
            "<w:body><w:p>{f_edited} {f_note_idx} {f_manual}</w:p></w:body>"
        ));
        let (custom, _) = ensure_zotero_prefs(None, None, "sess_lock").unwrap();

        let rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            None,
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(!rep.is_clean);
        assert_eq!(rep.modified_lock_count, 3);
        let lock_codes: Vec<&AuditFinding> = rep
            .findings
            .iter()
            .filter(|f| f.code == "ZOTERO_MODIFIED_LOCK")
            .collect();
        assert_eq!(lock_codes.len(), 3);
    }

    #[test]
    fn audit_crosschecks_intext_citations_against_zotero_bibl_and_rendered_references() {
        // Case A: ZOTERO_BIBL with rendered display + uncited/omitted/custom overrides
        let mut e_cited_ok = make_entry("KEYOK1", "Adaptive Mesh Dynamics", "2020", 1);
        e_cited_ok.csl_json["author"] = json!([{ "family": "Smith" }]);
        let mut e_cited_missing = make_entry("KEYMIS2", "Unlisted Cloud Paper", "2021", 2);
        e_cited_missing.csl_json["author"] = json!([{ "family": "Lee" }]);

        let f1 = ZoteroLiveBuilder::build_field_xml("cidB1", &[e_cited_ok], "(Smith, 2020)", false)
            .unwrap();
        let f2 =
            ZoteroLiveBuilder::build_field_xml("cidB2", &[e_cited_missing], "(Lee, 2021)", false)
                .unwrap();

        let bibl_instr = wordx_span::escape_xml_text(
            r#" ADDIN ZOTERO_BIBL {"uncited":[["http://zotero.org/users/100/items/UNCIT9"]],"omitted":[["http://zotero.org/users/100/items/KEYMIS2"]],"custom":[{"id":99}]} CSL_BIBLIOGRAPHY "#,
        );
        let bibl_field = format!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve">{bibl_instr}</w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>Smith A. (2020). Adaptive Mesh Dynamics.</w:t></w:r><w:r><w:br/></w:r><w:r><w:t>Orphan Z. (2018). Never Cited Anywhere.</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r>"#
        );

        let doc = wrap_doc(&format!(
            "<w:body><w:p>{f1} {f2}</w:p><w:p>{bibl_field}</w:p></w:body>"
        ));
        let (custom, _) = ensure_zotero_prefs(None, None, "sess_bibl").unwrap();
        let custom_bib = custom
            .replace(r#"hasBibliography="0""#, r#"hasBibliography="1""#)
            .replace(
                "hasBibliography=&quot;0&quot;",
                "hasBibliography=&quot;1&quot;",
            );

        let rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom_bib),
            None,
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();

        assert!(!rep.is_clean);
        assert!(
            rep.findings
                .iter()
                .any(|f| f.code == "ZOTERO_BIBL_MISSING_CITED"
                    && f.item_key.as_deref() == Some("KEYMIS2"))
        );
        assert!(
            rep.findings
                .iter()
                .any(|f| f.code == "ZOTERO_BIBL_UNCITED_ENTRY"
                    && f.item_key.as_deref() == Some("UNCIT9"))
        );
        assert!(rep.findings.iter().any(|f| {
            f.code == "ZOTERO_BIBL_UNCITED_ENTRY"
                && f.current_value
                    .as_deref()
                    .is_some_and(|v| v.contains("Orphan Z."))
        }));
        assert_eq!(
            rep.findings
                .iter()
                .filter(|f| f.code == "ZOTERO_BIBL_LOCK_OVERRIDE")
                .count(),
            2
        );

        // Case B: Plain rendered 参考文献 / References section with numeric & footnote citations
        let doc_plain = wrap_doc(concat!(
            r#"<w:body>"#,
            r#"<w:p><w:r><w:t>As reported earlier [1] and recently [2], trends persist.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>参考文献</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>[1] Wang L. (2020). Monsoon Shift.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>[3] Zhou Q. (2017). Orphan Entry.</w:t></w:r></w:p>"#,
            r#"</w:body>"#
        ));
        let rep_plain = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc_plain)],
            None,
            None,
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(
            rep_plain
                .findings
                .iter()
                .any(|f| f.code == "REFERENCES_MISSING_CITED"
                    && f.current_value.as_deref() == Some("[2]"))
        );
        assert!(rep_plain.findings.iter().any(|f| {
            f.code == "REFERENCES_UNCITED_ENTRY"
                && f.current_value
                    .as_deref()
                    .is_some_and(|v| v.contains("Zhou Q."))
        }));
    }

    #[test]
    fn audit_extracts_all_entries_from_multi_para_zotero_bibl() {
        // Edge-case check on raw multi-paragraph fragment:
        // opens mid-paragraph-1, has <w:pPr><w:tabs><w:tab.../></w:tabs></w:pPr>,
        // <w:p/> empty paragraph, <w:tab/> in run, <w:del>, and trailing run before end.
        let fragment = concat!(
            r#"<w:r><w:t>[1]</w:t><w:tab/><w:t>Alpha A. (2020). First Study.</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/><w:tabs><w:tab w:val="left" w:pos="420"/></w:tabs></w:pPr><w:r><w:t>[2] Beta B. (2021). Second Study.</w:t></w:r></w:p>"#,
            r#"<w:p/>"#,
            r#"<w:p><w:r><w:t>[3] Gamma G. (2022). Third Study.</w:t></w:r><w:del w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:delText>Removed</w:delText></w:r></w:del></w:p>"#,
            r#"<w:p><w:r><w:t>[4] Delta D. (2023). Fourth Study.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>[5] Epsilon E. (2024). Fifth Study.</w:t></w:r>"#,
        );
        let parsed = extract_rendered_bibl_lines(fragment);
        assert_eq!(parsed.len(), 5, "parsed lines: {parsed:?}");
        assert_eq!(parsed[0], "[1] Alpha A. (2020). First Study.");
        assert_eq!(parsed[4], "[5] Epsilon E. (2024). Fifth Study.");

        // Full audit with 6 cited entries and a native multi-paragraph 6-entry ZOTERO_BIBL
        let authors = ["Alpha", "Beta", "Gamma", "Delta", "Epsilon", "Zeta"];
        let mut entries = Vec::new();
        let mut fields_xml = String::new();
        let mut bibl_paragraphs = String::new();

        for (idx, family) in authors.iter().enumerate() {
            let num = idx + 1;
            let key = format!("MPKEY{num:02}");
            let title = format!("Synthetic Multi Paragraph Study {num}");
            let year = format!("{}", 2019 + idx);
            let mut entry = make_entry(&key, &title, &year, num as i64);
            entry.first_author = (*family).to_string();
            entry.csl_json["author"] = json!([{ "family": family, "given": "Alex" }]);
            entry.csl_json["language"] = json!("en");

            let fld = ZoteroLiveBuilder::build_field_xml(
                &format!("cidMP{num}"),
                &[entry.clone()],
                &format!("[{num}]"),
                false,
            )
            .unwrap();
            fields_xml.push_str(&fld);
            entries.push(entry);

            let line_text = format!("[{num}] {family} A. ({year}). {title}.");
            if idx == 0 {
                let bibl_instr = wordx_span::escape_xml_text(
                    r#" ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY "#,
                );
                bibl_paragraphs.push_str(&format!(
                    concat!(
                        r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr>"#,
                        r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                        r#"<w:r><w:instrText xml:space="preserve">{bibl_instr}</w:instrText></w:r>"#,
                        r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                        r#"<w:r><w:t>{line_text}</w:t></w:r></w:p>"#,
                    ),
                    bibl_instr = bibl_instr,
                    line_text = line_text,
                ));
            } else if idx + 1 < authors.len() {
                bibl_paragraphs.push_str(&format!(
                    r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>{line_text}</w:t></w:r></w:p>"#
                ));
            } else {
                bibl_paragraphs.push_str(&format!(
                    r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>{line_text}</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#
                ));
            }
        }

        let doc = wrap_doc(&format!(
            "<w:body><w:p>{fields_xml}</w:p>{bibl_paragraphs}</w:body>"
        ));
        let (custom, _) = ensure_zotero_prefs(
            None,
            Some("http://www.zotero.org/styles/nature"),
            "sess_mp_bib",
        )
        .unwrap();
        let custom_bib = custom
            .replace(r#"hasBibliography="0""#, r#"hasBibliography="1""#)
            .replace(
                "hasBibliography=&quot;0&quot;",
                "hasBibliography=&quot;1&quot;",
            );

        let rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom_bib),
            Some(&entries),
            Some(&entries),
            CitationAuditOptions::default(),
        )
        .unwrap();

        assert!(
            rep.is_clean,
            "expected clean audit, got: {:?}",
            rep.findings
        );
        assert!(!rep.findings.iter().any(
            |f| f.code == "ZOTERO_BIBL_MISSING_CITED" || f.code == "ZOTERO_BIBL_UNCITED_ENTRY"
        ));
    }

    #[test]
    fn end_to_end_sync_with_bib_expands_single_para_and_passes_audit_cleanly() {
        let specs = [
            ("E2E01", "Alpha", "Ocean Heat Transport", "2020"),
            ("E2E02", "Beta", "Atmospheric Boundary Layer", "2021"),
            ("E2E03", "Gamma", "Tropical Convection Variability", "2022"),
            ("E2E04", "Delta", "Polar Vortex Coupling", "2023"),
            ("E2E05", "Epsilon", "Monsoon Precipitation Trends", "2024"),
        ];

        let mut entries = Vec::new();
        let mut fields_xml = String::new();
        for (idx, (key, family, title, year)) in specs.iter().enumerate() {
            let mut entry = make_entry(key, title, year, (idx + 1) as i64);
            entry.first_author = (*family).to_string();
            entry.csl_json["author"] = json!([{ "family": family, "given": "Sam" }]);
            entry.csl_json["container-title"] = json!("Journal of Synthetic Science");
            entry.csl_json["volume"] = json!("15");
            entry.csl_json["issue"] = json!("2");
            entry.csl_json["page"] = json!("100-115");
            entry.csl_json["language"] = json!("en");

            let fld = ZoteroLiveBuilder::build_field_xml(
                &format!("cidE2E{}", idx + 1),
                &[entry.clone()],
                "?",
                false,
            )
            .unwrap();
            fields_xml.push_str(&fld);
            entries.push(entry);
        }

        let bibl = crate::backend::build_zotero_bib_field_xml(&wordx_span::RunStyle::default());
        let raw_doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p>{fields_xml}</w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/><w:ind w:hanging="420"/></w:pPr>{bibl}</w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            fields_xml = fields_xml,
            bibl = bibl,
        );

        let (synced_parts, sync_rep) =
            crate::bib_sync::sync_zotero_citation_previews_in_parts_with_options(
                &[("word/document.xml", &raw_doc)],
                crate::bib_sync::PreviewCiteStyle::Gbt7714Numeric,
                crate::bib_sync::SyncPreviewOptions {
                    with_bib: true,
                    bilingual: false,
                    ..Default::default()
                },
            )
            .unwrap();
        let synced_doc = synced_parts
            .into_iter()
            .next()
            .map(|(_, xml)| xml)
            .unwrap_or_else(|| raw_doc.clone());
        assert_eq!(sync_rep.bib_entries_updated, 5);
        assert!(!synced_doc.contains("<w:br/>"));
        let idx = DocumentIndex::parse(&synced_doc).unwrap();
        assert_eq!(idx.paragraphs.len(), 6);

        let (custom, _) = ensure_zotero_prefs(
            None,
            Some("http://www.zotero.org/styles/china-national-standard-gb-t-7714-2015-numeric"),
            "sess_e2e_bib",
        )
        .unwrap();
        let custom_bib = custom
            .replace(r#"hasBibliography="0""#, r#"hasBibliography="1""#)
            .replace(
                "hasBibliography=&quot;0&quot;",
                "hasBibliography=&quot;1&quot;",
            );

        let audit_rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &synced_doc)],
            Some(&custom_bib),
            Some(&entries),
            Some(&entries),
            CitationAuditOptions::default(),
        )
        .unwrap();

        assert!(
            audit_rep.is_clean,
            "expected clean end-to-end audit, got: {:?}",
            audit_rep.findings
        );
        assert_eq!(audit_rep.total_citations, 5);
        assert_eq!(audit_rep.total_bibliographies, 1);
    }

    #[test]
    fn plain_prose_author_year_ignores_cjk_year_ranges_and_keeps_valid_citations() {
        let prose_ranges = concat!(
            "历史阶段（例如1965–1989年为冷期）与现代观测（自1980–2020年）对比显示变化显著，",
            "基准期（1980-2020）和扩展期（约1990~2010年；截至2022年；从1970至2000年；",
            "于2015年采样；比如1985年；譬如1995年；即2020年；在2018年观测；主要在2020）均无虚假引用。",
            "有效引文包括（张三，2020）、（于洋，2020）、（张自强，2021）以及 (Smith, 2021)。"
        );
        let parsed = extract_parenthetical_author_year(prose_ranges);
        assert_eq!(
            parsed,
            vec![
                ("张三".to_string(), "2020".to_string()),
                ("于洋".to_string(), "2020".to_string()),
                ("张自强".to_string(), "2021".to_string()),
                ("Smith".to_string(), "2021".to_string()),
            ],
            "parsed={parsed:?}"
        );

        let doc = wrap_doc(&format!(
            concat!(
                r#"<w:body>"#,
                r#"<w:p><w:r><w:t>{prose}</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>参考文献</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>张三. 2020. 合成气候研究[J]. 气象学报, 78(1): 1-10.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>于洋. 2020. 区域水文模拟[J]. 科学通报, 65(2): 20-30.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>张自强. 2021. 大气边界层分析[J]. 物理学报, 70(3): 40-50.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Smith A. (2021). Synthetic Ocean Analysis. Nature, 590: 1-8.</w:t></w:r></w:p>"#,
                r#"</w:body>"#
            ),
            prose = prose_ranges
        ));
        let rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            None,
            None,
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(
            !rep.findings
                .iter()
                .any(|f| f.code == "REFERENCES_MISSING_CITED"
                    || f.code == "REFERENCES_UNCITED_ENTRY"),
            "unexpected findings: {:?}",
            rep.findings
        );
    }

    #[test]
    fn bilingual_two_para_zotero_bibl_merges_parallel_english_lines_without_uncited_fp() {
        let mut e1 = make_entry("BIKEY01", "区域水文变化分析", "2024", 1);
        e1.csl_json["author"] =
            json!([{ "family": "张", "given": "三" }, { "family": "李", "given": "四" }]);
        e1.csl_json["language"] = json!("zh-CN");

        let mut e2 = make_entry("BIKEY02", "Coupled Atmospheric Dynamics", "2023", 2);
        e2.csl_json["author"] = json!([{ "family": "Author A", "given": "Alex" }]);
        e2.csl_json["language"] = json!("en");

        let f1 = ZoteroLiveBuilder::build_field_xml("cidBi1", &[e1.clone()], "[1]", true).unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml("cidBi2", &[e2.clone()], "[2]", true).unwrap();

        let bibl_instr = wordx_span::escape_xml_text(
            r#" ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY "#,
        );
        let bibl_paras = format!(
            concat!(
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve">{bibl_instr}</w:instrText></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                r#"<w:r><w:t>[1] 张三, 李四. 区域水文变化分析[J]. 气象学报, 2024, 82(1): 10-20.</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>Zhang S, Li S. Regional hydrological change analysis[J]. Acta Meteorologica Sinica, 2024, 82(1): 10-20.</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>[2] Author A. Coupled Atmospheric Dynamics[J]. Journal of Synthetic Science, 2023, 15(2): 30-45.</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            ),
            bibl_instr = bibl_instr,
        );

        let doc = wrap_doc(&format!(
            "<w:body><w:p><w:r><w:t>正文引用</w:t></w:r>{f1}{f2}</w:p><w:p><w:r><w:t>参考文献：</w:t></w:r></w:p>{bibl_paras}</w:body>"
        ));
        let (custom, _) = ensure_zotero_prefs(
            None,
            Some("http://www.zotero.org/styles/china-national-standard-gb-t-7714-2015-numeric"),
            "sess_bi276",
        )
        .unwrap();
        let custom_bib = custom
            .replace(r#"hasBibliography="0""#, r#"hasBibliography="1""#)
            .replace(
                "hasBibliography=&quot;0&quot;",
                "hasBibliography=&quot;1&quot;",
            );

        let rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom_bib),
            Some(&[e1, e2]),
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(
            rep.is_clean,
            "expected clean bilingual 2-para ZOTERO_BIBL audit, got: {:?}",
            rep.findings
        );
    }

    #[test]
    fn ignores_post_bibliography_english_back_matter_for_zotero_bibl_and_plain_refs() {
        // Case A: ADDIN ZOTERO_BIBL inside 参考文献： followed by English Title/Authors/Affiliations/Abstract/Key words
        let mut e1 = make_entry("BMKEY01", "气候变化合成模型", "2024", 1);
        e1.csl_json["author"] = json!([{ "family": "张", "given": "三" }]);
        e1.csl_json["language"] = json!("zh-CN");
        let f1 = ZoteroLiveBuilder::build_field_xml("cidBm1", &[e1.clone()], "[1]", true).unwrap();

        let bibl_instr = wordx_span::escape_xml_text(
            r#" ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY "#,
        );
        let doc_zotero = wrap_doc(&format!(
            concat!(
                r#"<w:body>"#,
                r#"<w:p><w:r><w:t>正文结论</w:t></w:r>{f1}</w:p>"#,
                r#"<w:p><w:r><w:t>参考文献：</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText xml:space="preserve">{bibl_instr}</w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:t>[1] 张三. 气候变化合成模型[J]. 气象学报, 2024, 82(1): 1-10.</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Impact of Climate Variability on Regional Ecosystems</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>ZHANG San</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,2</w:t></w:r><w:r><w:t>, LI Si</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2*</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>(1. School of Earth Sciences, Example University, Beijing 100000, China; 2. Institute of Example, Beijing 100000, China)</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Abstract: This study evaluates synthetic climate variability across regions.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Key words: climate variability; ecosystem; synthetic model</w:t></w:r></w:p>"#,
                r#"</w:body>"#
            ),
            f1 = f1,
            bibl_instr = bibl_instr,
        ));
        let (custom, _) = ensure_zotero_prefs(
            None,
            Some("http://www.zotero.org/styles/china-national-standard-gb-t-7714-2015-numeric"),
            "sess_bm276",
        )
        .unwrap();
        let custom_bib = custom
            .replace(r#"hasBibliography="0""#, r#"hasBibliography="1""#)
            .replace(
                "hasBibliography=&quot;0&quot;",
                "hasBibliography=&quot;1&quot;",
            );

        let rep_z = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc_zotero)],
            Some(&custom_bib),
            Some(&[e1]),
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(
            rep_z.is_clean,
            "expected clean audit with post-ZOTERO_BIBL English back matter, got findings={:?}, naked={:?}",
            rep_z.findings, rep_z.naked_superscripts
        );

        // Case B: Plain-text References without ZOTERO_BIBL followed by English back matter & 致谢
        let doc_plain = wrap_doc(concat!(
            r#"<w:body>"#,
            r#"<w:p><w:r><w:t>As shown in prior analysis [1], trends are robust.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>参考文献：</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>[1] 张三. 气候变化合成模型[J]. 气象学报, 2024, 82(1): 1-10.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Zhang S. Synthetic climate change model[J]. Acta Meteorologica Sinica, 2024, 82(1): 1-10.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>[2] 李四. 未引用文献测试[J]. 科学通报, 2023, 68(2): 20-30.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Impact of Climate Variability on Regional Ecosystems</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>ZHANG San1, LI Si2*</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>(1. School of Earth Sciences, Example University, Beijing 100000, China)</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Abstract: This study evaluates synthetic climate variability.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Keywords: climate variability; ecosystem</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>致谢：感谢合成基金项目支持。</w:t></w:r></w:p>"#,
            r#"</w:body>"#
        ));
        let rep_p = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc_plain)],
            None,
            None,
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        let uncited: Vec<&AuditFinding> = rep_p
            .findings
            .iter()
            .filter(|f| f.code == "REFERENCES_UNCITED_ENTRY")
            .collect();
        // ONLY genuine uncited entry [2] should be flagged; none of English Title/Authors/Affiliations/Abstract/Keywords/致谢!
        assert_eq!(uncited.len(), 1, "uncited findings: {uncited:?}");
        assert!(
            uncited[0]
                .current_value
                .as_deref()
                .is_some_and(|v| v.contains("[2]"))
        );
    }

    #[test]
    fn excludes_cjk_and_backmatter_author_bylines_while_flagging_real_naked_cites() {
        let doc = wrap_doc(concat!(
            r#"<w:body>"#,
            // Front matter title + Chinese author byline (comma-separated, no *) + affiliation
            r#"<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>区域气候变化合成研究</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>张三</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,2</w:t></w:r><w:r><w:t>，李四</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r><w:r><w:t>，王五</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>（1. 某某大学地球科学学院，北京 100000；2. 某某研究所，上海 200000）</w:t></w:r></w:p>"#,
            // Space-separated Chinese byline
            r#"<w:p><w:r><w:t>张 三</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t xml:space="preserve">  李 四</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2*</w:t></w:r></w:p>"#,
            // Body section marker
            r#"<w:p><w:r><w:t>摘要：本文采用合成数据评估气候变化。</w:t></w:r></w:p>"#,
            // Real naked citations in body prose (MUST be flagged!)
            r#"<w:p><w:r><w:t>Previous results</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>[1]</w:t></w:r><w:r><w:t xml:space="preserve"> and earlier study</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,2</w:t></w:r><w:r><w:t> confirm this.</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>结果表明该模型精度显著提高</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>3,4</w:t></w:r><w:r><w:t>。</w:t></w:r></w:p>"#,
            // Post-bibliography English back-matter author byline (with and without *) + affiliation block
            r#"<w:p><w:r><w:t>Impact of Climate Variability on Regional Ecosystems</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>ZHANG San</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,2</w:t></w:r><w:r><w:t>, LI Si</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2†</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Author A</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t>, Author B</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>(1. School of Earth Sciences, Example University, Beijing 100000, China; 2. Institute of Example, Beijing 100000, China)</w:t></w:r></w:p>"#,
            r#"</w:body>"#
        ));

        let idx = DocumentIndex::parse(&doc).unwrap();
        let findings = scan_superscript_findings_in_part("word/document.xml", &doc, &idx);
        let naked: Vec<&str> = findings
            .iter()
            .filter(|f| f.kind == SuperscriptIssueKind::NakedCitation)
            .map(|f| f.text.as_str())
            .collect();
        assert_eq!(naked, vec!["[1]", "1,2", "3,4"], "findings={findings:?}");
    }

    #[test]
    fn check_db_uri_drift_flags_metadata_and_author_divergence_only_on_live_uris() {
        // 1. Live user URI with language + original-* missing from DB
        let mut emb_lang_orig = make_entry("DRFT1", "区域气候评估", "2024", 1);
        emb_lang_orig.uri = "http://zotero.org/users/99999/items/DRFT1".to_string();
        emb_lang_orig.csl_json["language"] = json!("zh-CN");
        emb_lang_orig.csl_json["note"] = json!("original-title: Regional Climate Assessment");
        emb_lang_orig.csl_json["author"] = json!([{ "family": "Zhao", "given": "C Y" }]);

        // 2. Live group URI with author surname casing divergence ("Zhao" vs "ZHAO")
        let mut emb_case = make_entry("DRFT2", "Hydrological Trends", "2023", 2);
        emb_case.uri = "http://zotero.org/groups/88888/items/DRFT2".to_string();
        emb_case.csl_json["language"] = json!("en");
        emb_case.csl_json["author"] = json!([{ "family": "Zhao", "given": "Chunyan" }]);

        // 3. Detached local/0 URI MUST NOT emit ZOTERO_DB_URI_DRIFT even when diverging
        let mut emb_detached = make_entry("DETC3", "Detached Local Study", "2022", 3);
        emb_detached.uri = "http://zotero.org/users/local/0/items/DETC3".to_string();
        emb_detached.csl_json["language"] = json!("zh-CN");
        emb_detached.csl_json["note"] = json!("original-title: Detached Parallel");
        emb_detached.csl_json["author"] = json!([
            { "family": "Zhang", "given": "San" },
            { "family": "Li", "given": "Si" }
        ]);

        let f1 =
            ZoteroLiveBuilder::build_field_xml("cidDr1", &[emb_lang_orig], "[1]", true).unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml("cidDr2", &[emb_case], "[2]", true).unwrap();
        let f3 =
            ZoteroLiveBuilder::build_field_xml("cidDr3", &[emb_detached], "[3]", true).unwrap();
        let doc = wrap_doc(&format!("<w:body><w:p>{f1}{f2}{f3}</w:p></w:body>"));

        let mut db_1 = make_entry("DRFT1", "区域气候评估", "2024", 1);
        db_1.uri = "http://zotero.org/users/99999/items/DRFT1".to_string();
        db_1.csl_json["author"] = json!([{ "family": "Zhao", "given": "C Y" }]);

        let mut db_2 = make_entry("DRFT2", "Hydrological Trends", "2023", 2);
        db_2.uri = "http://zotero.org/groups/88888/items/DRFT2".to_string();
        db_2.csl_json["language"] = json!("en");
        db_2.csl_json["author"] = json!([{ "family": "ZHAO", "given": "Chunyan" }]);

        let mut db_3 = make_entry("DETC3", "Detached Local Study", "2022", 3);
        db_3.uri = "http://zotero.org/users/99999/items/DETC3".to_string();
        db_3.csl_json["author"] = json!([{ "family": "ZHANG", "given": "San" }]);

        let (custom, _) = ensure_zotero_prefs(None, None, "sess_drift_audit").unwrap();
        let lib = vec![db_1, db_2, db_3];

        // Default audit (check_db_uri_drift = false) emits ZERO ZOTERO_DB_URI_DRIFT
        let rep_default = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            Some(&lib),
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(
            !rep_default
                .findings
                .iter()
                .any(|f| f.code == "ZOTERO_DB_URI_DRIFT")
        );

        // With check_db_uri_drift = true, emits ZOTERO_DB_URI_DRIFT for DRFT1 & DRFT2, NOT DETC3
        let rep_drift = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            Some(&lib),
            None,
            CitationAuditOptions {
                check_db_uri_drift: true,
            },
        )
        .unwrap();
        let drift_keys: Vec<&str> = rep_drift
            .findings
            .iter()
            .filter(|f| f.code == "ZOTERO_DB_URI_DRIFT")
            .filter_map(|f| f.item_key.as_deref())
            .collect();
        assert_eq!(
            drift_keys,
            vec!["DRFT1", "DRFT2"],
            "findings={:?}",
            rep_drift.findings
        );
        let drft1 = rep_drift
            .findings
            .iter()
            .find(|f| f.code == "ZOTERO_DB_URI_DRIFT" && f.item_key.as_deref() == Some("DRFT1"))
            .unwrap();
        assert!(drft1.message.contains("language"));
        assert!(drft1.message.contains("original-title"));
        assert_eq!(
            drft1.suggested_value.as_deref(),
            Some("http://zotero.org/users/local/0/items/DRFT1")
        );
        let drft2 = rep_drift
            .findings
            .iter()
            .find(|f| f.code == "ZOTERO_DB_URI_DRIFT" && f.item_key.as_deref() == Some("DRFT2"))
            .unwrap();
        assert!(drft2.message.contains("casing"));
        assert_eq!(
            drft2.suggested_value.as_deref(),
            Some("http://zotero.org/users/local/0/items/DRFT2")
        );
    }

    #[test]
    fn bilingual_crosscheck_handles_pangu_spaces_site_suffixes_prefixes_and_cjk_variants() {
        // 1. CJK-Latin pangu space difference: "冬季Model环流研究" vs "冬季 Model 环流研究"
        let mut e_pangu = make_entry("PANGU01", "冬季Model环流研究", "2024", 1);
        e_pangu.csl_json["author"] = json!([{ "family": "张", "given": "三" }]);
        e_pangu.csl_json["language"] = json!("zh-CN");

        // 2. Scraped repository suffix " | Archive" + truncated long subtitle (>= 24 normalized chars)
        let mut e_suffix = make_entry(
            "SUFF02",
            "Global Atmospheric Circulation Variability: Multi-Model Synthesis | Archive",
            "2023",
            2,
        );
        e_suffix.csl_json["author"] = json!([{ "family": "Smith", "given": "Alice" }]);
        e_suffix.csl_json["language"] = json!("en");

        // 3. CJK author + year with minor title variant (1-2 chars changed)
        let mut e_variant = make_entry("CVAR03", "东亚冬季风环流异常特征研究", "2022", 3);
        e_variant.csl_json["author"] = json!([{ "family": "李", "given": "四" }]);
        e_variant.csl_json["language"] = json!("zh-CN");

        // 4. CJK author + year + non-colliding leading citation number [4] with translated title
        let mut e_num = make_entry("CNUM04", "青藏高原积雪对夏季降水的影响", "2021", 4);
        e_num.csl_json["author"] = json!([{ "family": "王", "given": "五" }]);
        e_num.csl_json["language"] = json!("zh-CN");

        let f1 = ZoteroLiveBuilder::build_field_xml("cid297_1", &[e_pangu.clone()], "[1]", true)
            .unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml("cid297_2", &[e_suffix.clone()], "[2]", true)
            .unwrap();
        let f3 = ZoteroLiveBuilder::build_field_xml("cid297_3", &[e_variant.clone()], "[3]", true)
            .unwrap();
        let f4 =
            ZoteroLiveBuilder::build_field_xml("cid297_4", &[e_num.clone()], "[4]", true).unwrap();

        let bibl_instr = wordx_span::escape_xml_text(
            r#" ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY "#,
        );
        let bibl_paras = format!(
            concat!(
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve">{bibl_instr}</w:instrText></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                r#"<w:r><w:t>[1] 张三. 冬季 Model 环流研究[J]. 气象学报, 2024, 82(1): 1-10.</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>[2] Smith A. (2023). Global Atmospheric Circulation Variability. J. Clim., 36: 100-115.</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>[3] 李四. 东亚冬季风环流异常特征分析[J]. 大气科学, 2022, 46(2): 20-30.</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>[4] 王五. Tibetan Plateau Snow Cover and Summer Rainfall[J]. Science Bulletin, 2021, 66: 50-60.</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            ),
            bibl_instr = bibl_instr,
        );

        let doc = wrap_doc(&format!(
            "<w:body><w:p>{f1}{f2}{f3}{f4}</w:p>{bibl_paras}</w:body>"
        ));
        let (custom, _) = ensure_zotero_prefs(
            None,
            Some("http://www.zotero.org/styles/china-national-standard-gb-t-7714-2015-numeric"),
            "sess_297_clean",
        )
        .unwrap();
        let custom_bib = custom
            .replace(r#"hasBibliography="0""#, r#"hasBibliography="1""#)
            .replace(
                "hasBibliography=&quot;0&quot;",
                "hasBibliography=&quot;1&quot;",
            );

        let lib = vec![e_pangu, e_suffix, e_variant, e_num];
        let rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom_bib),
            Some(&lib),
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(
            rep.is_clean,
            "expected clean bilingual crosscheck, got: {:?}",
            rep.findings
        );

        // Negative control: same CJK author + year, completely different title and mismatched leading number
        // MUST still emit paired ZOTERO_BIBL_MISSING_CITED + ZOTERO_BIBL_UNCITED_ENTRY!
        let mut e_diff_cited = make_entry("CDIFF01", "北极海冰变化与欧亚冬季气温异常", "2024", 10);
        e_diff_cited.csl_json["author"] = json!([{ "family": "张", "given": "三" }]);
        e_diff_cited.csl_json["language"] = json!("zh-CN");
        let f_diff =
            ZoteroLiveBuilder::build_field_xml("cid297_diff", &[e_diff_cited.clone()], "[1]", true)
                .unwrap();
        let bibl_diff = format!(
            concat!(
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve">{bibl_instr}</w:instrText></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                r#"<w:r><w:t>[2] 张三. 南海热带气旋路径预报研究[J]. 气象学报, 2024, 82(3): 30-40.</w:t></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            ),
            bibl_instr = bibl_instr,
        );
        let doc_diff = wrap_doc(&format!("<w:body><w:p>{f_diff}</w:p>{bibl_diff}</w:body>"));
        let rep_diff = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc_diff)],
            Some(&custom_bib),
            Some(&[e_diff_cited]),
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(
            rep_diff
                .findings
                .iter()
                .any(|f| f.code == "ZOTERO_BIBL_MISSING_CITED"
                    && f.item_key.as_deref() == Some("CDIFF01")),
            "expected missing cited finding, got: {:?}",
            rep_diff.findings
        );
        assert!(
            rep_diff
                .findings
                .iter()
                .any(|f| f.code == "ZOTERO_BIBL_UNCITED_ENTRY"),
            "expected uncited entry finding, got: {:?}",
            rep_diff.findings
        );
    }

    #[test]
    fn script_agnostic_matching_and_structural_caption_credits() {
        // 1. Arbitrary Traditional<->Simplified CJK article via Year + Pages + LCS (>=0.40) without any lookup table
        let mut e_trad_journal = make_entry("TRAD01", "臺灣海峽氣象變遷模擬研究", "2020", 1);
        e_trad_journal.csl_json["author"] = json!([{ "family": "張", "given": "三" }]);
        e_trad_journal.csl_json["container-title"] = json!("大氣科學學報");
        e_trad_journal.csl_json["page"] = json!("281-294");
        e_trad_journal.csl_json["language"] = json!("zh-CN");

        // 2. Traditional book without pages or DOI: Layer 4 Year + LCS (>=0.55) + publisher LCS (>=0.50)
        let mut e_trad_book = make_entry("TRAD02", "大氣環流的若干基本問題", "1958", 2);
        e_trad_book.csl_json["type"] = json!("book");
        e_trad_book.csl_json["author"] = json!([{ "family": "陳", "given": "華" }]);
        e_trad_book.csl_json["publisher"] = json!("科學出版社");
        e_trad_book.csl_json["language"] = json!("zh-CN");

        // 3. Exact DOI anchor (Layer 1) even with translated title
        let mut e_doi = make_entry("TRAD03", "Synthetic Translated Monsoon Title", "2021", 3);
        e_doi.csl_json["author"] = json!([{ "family": "Zhao", "given": "Ming" }]);
        e_doi.csl_json["DOI"] = json!("https://doi.org/10.1000/synthetic.2021.77");
        e_doi.csl_json["language"] = json!("en");

        let f1 =
            ZoteroLiveBuilder::build_field_xml("cidTrad1", &[e_trad_journal.clone()], "[1]", true)
                .unwrap();
        let f2 =
            ZoteroLiveBuilder::build_field_xml("cidTrad2", &[e_trad_book.clone()], "[2]", true)
                .unwrap();
        let f3 =
            ZoteroLiveBuilder::build_field_xml("cidTrad3", &[e_doi.clone()], "[3]", true).unwrap();

        let bibl_instr = wordx_span::escape_xml_text(
            r#" ADDIN ZOTERO_BIBL {"uncited":[],"omitted":[],"custom":[]} CSL_BIBLIOGRAPHY "#,
        );
        let bibl = format!(
            concat!(
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve">{bibl_instr}</w:instrText></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                r#"<w:r><w:t>[1] 张三. 台湾海峡气象变迁模拟研究[J]. 大气科学学报, 2020, 44(2): 281-294.</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>[2] 陈华. 大气环流的若干基本问题[M]. 北京: 科学出版社, 1958.</w:t></w:r></w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:r><w:t>[3] Zhao M. (2021). Completely Different Rendered Language Title. doi:10.1000/synthetic.2021.77.</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            ),
            bibl_instr = bibl_instr,
        );

        let doc = wrap_doc(&format!(
            "<w:body><w:p><w:r><w:t>经典研究</w:t></w:r>{f1}{f2}{f3}</w:p>{bibl}</w:body>"
        ));
        let (custom, _) = ensure_zotero_prefs(
            None,
            Some("http://www.zotero.org/styles/china-national-standard-gb-t-7714-2015-numeric"),
            "sess_297_trad",
        )
        .unwrap();
        let custom_bib = custom
            .replace(r#"hasBibliography="0""#, r#"hasBibliography="1""#)
            .replace(
                "hasBibliography=&quot;0&quot;",
                "hasBibliography=&quot;1&quot;",
            );

        let rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom_bib),
            Some(&[e_trad_journal, e_trad_book, e_doi]),
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(
            !rep.findings.iter().any(|f| {
                f.code == "ZOTERO_BIBL_MISSING_CITED" || f.code == "ZOTERO_BIBL_UNCITED_ENTRY"
            }),
            "unexpected cross-check findings: {:?}",
            rep.findings
        );

        // Negative test: two distinct 1955 papers with different titles/pages must NOT false-match
        let mut e_1955_a = make_entry("NEG55A", "东亚夏季风环流年际变化特征", "1955", 10);
        e_1955_a.csl_json["author"] = json!([{ "family": "张", "given": "三" }]);
        e_1955_a.csl_json["page"] = json!("10-20");
        e_1955_a.csl_json["language"] = json!("zh-CN");
        let f_1955 =
            ZoteroLiveBuilder::build_field_xml("cidNeg55", &[e_1955_a.clone()], "[1]", true)
                .unwrap();
        let bibl_1955 = format!(
            concat!(
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr>"#,
                r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
                r#"<w:r><w:instrText xml:space="preserve">{bibl_instr}</w:instrText></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
                r#"<w:r><w:t>[2] 李四. 北极海冰变化与欧亚冬季气温异常[J]. 气象学报, 1955, 25(3): 110-125.</w:t></w:r>"#,
                r#"<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
            ),
            bibl_instr = bibl_instr,
        );
        let doc_1955 = wrap_doc(&format!("<w:body><w:p>{f_1955}</w:p>{bibl_1955}</w:body>"));
        let rep_1955 = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc_1955)],
            Some(&custom_bib),
            Some(&[e_1955_a]),
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(
            rep_1955
                .findings
                .iter()
                .any(|f| f.code == "ZOTERO_BIBL_MISSING_CITED"
                    && f.item_key.as_deref() == Some("NEG55A")),
            "expected missing cited finding for distinct 1955 paper, got: {:?}",
            rep_1955.findings
        );
        assert!(
            rep_1955
                .findings
                .iter()
                .any(|f| f.code == "ZOTERO_BIBL_UNCITED_ENTRY"),
            "expected uncited entry finding for distinct 1955 paper, got: {:?}",
            rep_1955.findings
        );

        // Structural caption-credit extraction on unseen phrases
        assert_eq!(
            extract_parenthetical_author_year("（数据来源于 Smith et al. 2020）"),
            vec![("Smith".to_string(), "2020".to_string())]
        );
        assert_eq!(
            extract_parenthetical_author_year("（图件重绘自 Jones & Lee, 2019）"),
            vec![("Jones".to_string(), "2019".to_string())]
        );
        assert_eq!(
            extract_parenthetical_author_year("(adapted from Brown et al., 2018)"),
            vec![("Brown".to_string(), "2018".to_string())]
        );
        assert_eq!(
            extract_parenthetical_author_year("(Modified after Chen et al. 2021)"),
            vec![("Chen".to_string(), "2021".to_string())]
        );
        assert_eq!(
            extract_parenthetical_author_year("（引自张三等，2020）"),
            vec![("张三".to_string(), "2020".to_string())]
        );
        assert_eq!(
            extract_parenthetical_author_year("（来源：王五等 2021）"),
            vec![("王五".to_string(), "2021".to_string())]
        );

        // Negative cases must yield empty
        assert!(extract_parenthetical_author_year("(in January 2020)").is_empty());
        assert!(extract_parenthetical_author_year("(from 1979 to 2020)").is_empty());
        assert!(extract_parenthetical_author_year("(参见2010年数据)").is_empty());
    }

    #[test]
    fn flags_long_signed_superscripts_and_post_math_leaks_after_units() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math"><w:body>"#,
            // p0: superscript prose starting with '−' must NOT be exempted
            r#"<w:p><w:r><w:t xml:space="preserve">Value </w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2 and extra prose leaked here.</w:t></w:r></w:p>"#,
            // p1: unit token "W" followed by <m:oMath> then superscript prose or naked citation must NOT be exempted
            r#"<w:p><w:r><w:t>Flux W</w:t></w:r><m:oMath><m:r><m:t>x</m:t></m:r></m:oMath><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>this prose leaked</w:t></w:r></w:p>"#,
            // p2: unit token "W" followed by <m:oMath> then numeric superscript "2" is separated by math barrier -> NakedCitation
            r#"<w:p><w:r><w:t>Power W</w:t></w:r><m:oMath><m:r><m:t>y</m:t></m:r></m:oMath><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p>"#,
            // p3: unit token "m" followed by <w:drawing/> then short superscript "−2 and prose" -> SuperscriptLeak
            r#"<w:p><w:r><w:t>Area m</w:t></w:r><w:r><w:drawing/></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2 and prose</w:t></w:r></w:p>"#,
            // p4: valid compact unit/exponents remain unflagged
            r#"<w:p><w:r><w:t xml:space="preserve">Valid 5 m s</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−1</w:t></w:r><w:r><w:t xml:space="preserve"> at 10</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r><w:r><w:t xml:space="preserve"> W m</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>−2</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let findings = scan_superscript_findings_in_part("word/document.xml", doc, &idx);

        let leaks: Vec<(Option<usize>, &str)> = findings
            .iter()
            .filter(|f| f.kind == SuperscriptIssueKind::SuperscriptLeak)
            .map(|f| (f.para_idx, f.text.as_str()))
            .collect();
        assert_eq!(
            leaks,
            vec![
                (Some(0), "−2 and extra prose leaked here."),
                (Some(1), "this prose leaked"),
                (Some(3), "−2 and prose"),
            ],
            "{findings:?}"
        );

        let naked: Vec<(Option<usize>, &str)> = findings
            .iter()
            .filter(|f| f.kind == SuperscriptIssueKind::NakedCitation)
            .map(|f| (f.para_idx, f.text.as_str()))
            .collect();
        assert_eq!(naked, vec![(Some(2), "2")], "{findings:?}");
    }

    #[test]
    fn crosscheck_strips_csl_inline_html_and_preserves_non_dropping_particle() {
        let entry = BibEntry {
            key: "CHEM1".to_string(),
            uri: "http://zotero.org/users/999/items/CHEM1".to_string(),
            title: "Rising CO<sub>2</sub> emissions".to_string(),
            first_author: "van Beethoven".to_string(),
            year: "2020".to_string(),
            csl_json: json!({
                "id": "CHEM1",
                "type": "article-journal",
                "title": "Rising CO<sub>2</sub> emissions",
                "author": [{
                    "family": "Beethoven",
                    "given": "Ludwig",
                    "non-dropping-particle": "van"
                }],
                "container-title": "Nature",
                "issued": { "date-parts": [[2020]] }
            }),
        };
        let f1 = ZoteroLiveBuilder::build_field_xml(
            "cidChem1",
            &[entry],
            "(van Beethoven, 2020)",
            false,
        )
        .unwrap();
        let doc = format!(
            concat!(
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">Observed </w:t></w:r>{f1}<w:r><w:t>.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>References</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>van Beethoven, L. (2020). Rising CO</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="subscript"/></w:rPr><w:t>2</w:t></w:r><w:r><w:t> emissions. Nature.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#
            ),
            f1 = f1,
        );
        let rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            None,
            None,
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert!(
            !rep.findings.iter().any(|f| matches!(
                f.code.as_str(),
                "ZOTERO_BIBL_MISSING_CITED"
                    | "ZOTERO_BIBL_UNCITED_ENTRY"
                    | "REFERENCES_MISSING_CITED"
                    | "REFERENCES_UNCITED_ENTRY"
            )),
            "unexpected crosscheck findings: {:?}",
            rep.findings
        );
    }

    #[test]
    fn endnote_flags_unsplit_cjk_creators_and_strips_html_in_missing_cited() {
        let en1 = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;张三&lt;/Author&gt;&lt;Year&gt;2024&lt;/Year&gt;&lt;RecNum&gt;12&lt;/RecNum&gt;&lt;record&gt;&lt;rec-number&gt;12&lt;/rec-number&gt;&lt;contributors&gt;&lt;authors&gt;&lt;author&gt;张三&lt;/author&gt;&lt;author&gt;李 四&lt;/author&gt;&lt;author&gt;World Health Organization,&lt;/author&gt;&lt;/authors&gt;&lt;/contributors&gt;&lt;titles&gt;&lt;title&gt;Second &amp;lt;sup&amp;gt;2&amp;lt;/sup&amp;gt; paper (p &amp;lt; 0.01)&lt;/title&gt;&lt;/titles&gt;&lt;dates&gt;&lt;year&gt;2024&lt;/year&gt;&lt;/dates&gt;&lt;/record&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>(张三, 2024)</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );
        let doc = wrap_doc(&format!(
            concat!(
                r#"<w:body>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">See </w:t></w:r>{en1}<w:r><w:t>.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>References</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t>Other, A. (2020). Unrelated study. Journal.</w:t></w:r></w:p>"#,
                r#"</w:body>"#,
            ),
            en1 = en1,
        ));

        let rep = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            None,
            None,
            None,
            CitationAuditOptions::default(),
        )
        .unwrap();
        assert_eq!(rep.cjk_unsplit_creators.len(), 1);
        assert_eq!(rep.cjk_unsplit_creators[0].family, "张三");

        let missing = rep
            .findings
            .iter()
            .find(|f| f.code == "REFERENCES_MISSING_CITED")
            .unwrap();
        assert_eq!(missing.title.as_deref(), Some("Second 2 paper (p < 0.01)"));
        assert!(missing.message.contains("Second 2 paper (p < 0.01)"));
        assert!(!missing.message.contains("<sup>"));
    }

    #[test]
    fn unclosed_begin_field_does_not_suppress_downstream_superscript_findings() {
        let doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            // p0: balanced field (suppressed) + unclosed begin field (W002)
            r#"<w:p><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Lee&lt;/Author&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r><w:r><w:fldChar w:fldCharType="separate"/></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:fldChar w:fldCharType="end"/></w:r><w:r><w:fldChar w:fldCharType="begin"/></w:r><w:r><w:instrText> BROKEN_UNCLOSED </w:instrText></w:r></w:p>"#,
            // p1: genuine naked superscript citation "99"
            r#"<w:p><w:r><w:t>Downstream result</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>99</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p>"#,
            // p2: genuine leaked prose superscript
            r#"<w:p><w:r><w:t xml:space="preserve">Also </w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>leaked prose fragment</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let idx = DocumentIndex::parse(doc).unwrap();
        let findings = scan_superscript_findings_in_part("word/document.xml", doc, &idx);
        let naked: Vec<(Option<usize>, &str)> = findings
            .iter()
            .filter(|f| f.kind == SuperscriptIssueKind::NakedCitation)
            .map(|f| (f.para_idx, f.text.as_str()))
            .collect();
        let leaks: Vec<(Option<usize>, &str)> = findings
            .iter()
            .filter(|f| f.kind == SuperscriptIssueKind::SuperscriptLeak)
            .map(|f| (f.para_idx, f.text.as_str()))
            .collect();
        assert_eq!(naked, vec![(Some(1), "99")], "{findings:?}");
        assert_eq!(
            leaks,
            vec![(Some(2), "leaked prose fragment")],
            "{findings:?}"
        );
    }

    #[test]
    fn nature_style_no_abstract_and_non_wordlist_affiliations() {
        let doc = wrap_doc(concat!(
            r#"<w:body>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Title"/></w:pPr><w:r><w:t>Tropical overturning response to radiative forcing</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:t>Alice Chen</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1,*</w:t></w:r><w:r><w:t>, Bob Lee</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r><w:r><w:t>, San Zhang</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>3</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t>NOAA Geophysical Fluid Dynamics Laboratory, Princeton, NJ, USA</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r><w:r><w:t>European Centre for Medium-Range Weather Forecasts, Reading, UK</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>3</w:t></w:r><w:r><w:t>China Meteorological Administration, Beijing, China</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>*</w:t></w:r><w:r><w:t>Correspondence: alice@example.org</w:t></w:r></w:p>"#,
            // Bold Nature-style opening summary prose (NO "Abstract" / "Introduction" heading!) with naked citation "12"
            r#"<w:p><w:r><w:rPr><w:b/></w:rPr><w:t>Equatorial subsidence weakens under greenhouse forcing across coupled models</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/><w:b/></w:rPr><w:t>12</w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>.</w:t></w:r></w:p>"#,
            // Body paragraph directly after, with naked citation range "3–5"
            r#"<w:p><w:r><w:t>Observational reanalyses confirm this shift</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>3–5</w:t></w:r><w:r><w:t>.</w:t></w:r></w:p>"#,
            r#"</w:body>"#,
        ));

        let idx = DocumentIndex::parse(&doc).unwrap();
        let findings = scan_superscript_findings_in_part("word/document.xml", &doc, &idx);
        let naked: Vec<(Option<usize>, &str)> = findings
            .iter()
            .filter(|f| f.kind == SuperscriptIssueKind::NakedCitation)
            .map(|f| (f.para_idx, f.text.as_str()))
            .collect();
        assert_eq!(
            naked,
            vec![(Some(6), "12"), (Some(7), "3–5")],
            "{findings:?}"
        );
    }

    #[test]
    fn numbered_body_line_with_trailing_naked_citation_is_flagged() {
        let doc = wrap_doc(concat!(
            r#"<w:body>"#,
            r#"<w:p><w:r><w:t>Alice Chen</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t>, Bob Lee</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>2</w:t></w:r></w:p>"#,
            r#"<w:p><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r><w:r><w:t>NOAA Geophysical Fluid Dynamics Laboratory, Princeton, NJ, USA</w:t></w:r></w:p>"#,
            // Numbered body point WITHOUT trailing period, carrying trailing naked citation "12"
            r#"<w:p><w:r><w:t>1. Tropospheric warming accelerates</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>12</w:t></w:r></w:p>"#,
            r#"</w:body>"#,
        ));

        let idx = DocumentIndex::parse(&doc).unwrap();
        let findings = scan_superscript_findings_in_part("word/document.xml", &doc, &idx);
        let naked: Vec<(Option<usize>, &str)> = findings
            .iter()
            .filter(|f| f.kind == SuperscriptIssueKind::NakedCitation)
            .map(|f| (f.para_idx, f.text.as_str()))
            .collect();
        assert_eq!(naked, vec![(Some(2), "12")], "{findings:?}");
    }

    #[test]
    fn structured_heading_byline_bibl_and_sdt_revision_helpers() {
        // 1. is_body_heading_para must ignore pPrChange, rPrChange, mc:Fallback, del, txbxContent, and outlineLvl=9.
        assert!(!is_body_heading_para(
            None,
            Some(
                r#"<w:p><w:pPr><w:pPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:pPrChange></w:pPr><w:r><w:t>Body</w:t></w:r></w:p>"#
            )
        ));
        assert!(!is_body_heading_para(
            None,
            Some(
                r#"<w:p><w:pPr><mc:AlternateContent><mc:Choice Requires="w14"/><mc:Fallback><w:outlineLvl w:val="0"/></mc:Fallback></mc:AlternateContent></w:pPr></w:p>"#
            )
        ));
        assert!(!is_body_heading_para(
            None,
            Some(r#"<w:p><w:pPr><w:outlineLvl w:val="9"/></w:pPr></w:p>"#)
        ));
        assert!(!is_body_heading_para(
            None,
            Some(r#"<w:p><w:pPr><w:outlineLvl w:val="&#x39;"/></w:pPr></w:p>"#)
        ));
        assert!(!is_body_heading_para(
            None,
            Some(
                r#"<w:p><w:r><w:drawing><wps:txbx><w:txbxContent><w:p><w:pPr><w:outlineLvl w:val="0"/></w:pPr></w:p></w:txbxContent></wps:txbx></w:drawing></w:r></w:p>"#
            )
        ));
        assert!(is_body_heading_para(
            None,
            Some(r#"<w:p><w:pPr><w:outlineLvl w:val="&#x30;"/></w:pPr></w:p>"#)
        ));

        // 2. is_post_ref_byline_or_affiliation must ignore pPrChange, rPrChange, mc:Fallback, del, moveFrom, txbxContent.
        assert!(!is_post_ref_byline_or_affiliation(
            "Smith J",
            r#"<w:p><w:r><w:rPr><w:rPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:rPr><w:vertAlign w:val="superscript"/></w:rPr></w:rPrChange></w:rPr><w:t>Smith J</w:t></w:r></w:p>"#
        ));
        assert!(!is_post_ref_byline_or_affiliation(
            "Smith J",
            r#"<w:p><mc:AlternateContent><mc:Choice Requires="w14"/><mc:Fallback><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:t>1</w:t></w:r></mc:Fallback></mc:AlternateContent><w:r><w:t>Smith J</w:t></w:r></w:p>"#
        ));
        assert!(!is_post_ref_byline_or_affiliation(
            "Smith J",
            r#"<w:p><w:del w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:rPr><w:vertAlign w:val="superscript"/></w:rPr><w:delText>1</w:delText></w:r></w:del><w:r><w:t>Smith J</w:t></w:r></w:p>"#
        ));
        assert!(!is_post_ref_byline_or_affiliation(
            "Smith J",
            r#"<w:p><w:pPr><w:pPrChange w:id="3" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr><w:rPr><w:vertAlign w:val="superscript"/></w:rPr></w:pPr></w:pPrChange></w:pPr><w:r><w:t>Smith J</w:t></w:r></w:p>"#
        ));
        assert!(is_post_ref_byline_or_affiliation(
            "Smith J",
            r#"<w:p><w:r><w:t>Smith J</w:t></w:r><w:r><w:rPr><w:vertAlign w:val="&#x73;uperscript"/></w:rPr><w:t>1</w:t></w:r></w:p>"#
        ));

        // 3. extract_rendered_bibl_lines & extract_paragraph_text_outside_fields skip <w:moveFrom> & <w:txbxContent>.
        let bibl_frag = concat!(
            r#"<w:r><w:t>[1] Alpha A. (2020).</w:t></w:r>"#,
            r#"<w:moveFrom w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t>OLD</w:t></w:r></w:moveFrom>"#,
            r#"<w:r><w:drawing><wps:txbx><w:txbxContent><w:p><w:r><w:t>Box Line</w:t></w:r></w:p></w:txbxContent></wps:txbx></w:drawing></w:r>"#,
        );
        assert_eq!(
            extract_rendered_bibl_lines(bibl_frag),
            vec!["[1] Alpha A. (2020).".to_string()]
        );

        let para_frag = concat!(
            r#"<w:p><w:r><w:t>Body</w:t></w:r>"#,
            r#"<w:moveFrom w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:r><w:t> Moved</w:t></w:r></w:moveFrom>"#,
            r#"<w:r><w:drawing><wps:txbx><w:txbxContent><w:p><w:r><w:t> Box</w:t></w:r></w:p></w:txbxContent></wps:txbx></w:drawing></w:r></w:p>"#,
        );
        assert_eq!(
            extract_paragraph_text_outside_fields(para_frag, 0, &[]),
            "Body"
        );

        // 4. collect_sdt_enclosing_revisions detects <w:moveFrom> and <w:moveTo>.
        let move_doc = concat!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:moveFrom w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:sdt><w:sdtPr><w:tag w:val="MENDELEY_CITATION_v3_a"/></w:sdtPr><w:sdtContent><w:r><w:t>(A)</w:t></w:r></w:sdtContent></w:sdt></w:moveFrom></w:p>"#,
            r#"<w:p><w:moveTo w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:sdt><w:sdtPr><w:tag w:val="MENDELEY_CITATION_v3_b"/></w:sdtPr><w:sdtContent><w:r><w:t>(B)</w:t></w:r></w:sdtContent></w:sdt></w:moveTo></w:p>"#,
            r#"</w:body></w:document>"#,
        );
        let move_idx = DocumentIndex::parse(move_doc).unwrap();
        assert_eq!(
            collect_sdt_enclosing_revisions(move_doc, &move_idx.sdt_citation_spans),
            vec![true, true]
        );
    }

    fn naive_extract_paragraph_text_outside_fields(
        para_xml: &str,
        para_start: usize,
        field_spans: &[ByteSpan],
    ) -> String {
        let mut out = String::new();
        let mut reader = Reader::from_str(para_xml);
        reader.config_mut().trim_text(false);
        let mut in_wt = false;
        let mut fallback_depth = 0usize;
        let mut del_depth = 0usize;
        let mut txbx_depth = 0usize;
        loop {
            let pos = reader.buffer_position() as usize;
            let abs_pos = para_start + pos;
            match reader.read_event() {
                Ok(Event::Eof) | Err(_) => break,
                Ok(Event::Start(ref e)) => match e.name().as_ref() {
                    "mc:Fallback" => fallback_depth += 1,
                    "w:txbxContent" if fallback_depth == 0 => txbx_depth += 1,
                    "w:del" | "w:moveFrom" if fallback_depth == 0 && txbx_depth == 0 => {
                        del_depth += 1
                    }
                    "w:t" if fallback_depth == 0 && txbx_depth == 0 && del_depth == 0 => {
                        if !field_spans
                            .iter()
                            .any(|sp| sp.start <= abs_pos && abs_pos < sp.end)
                        {
                            in_wt = true;
                        }
                    }
                    _ => {}
                },
                Ok(Event::Text(ref e))
                    if in_wt && fallback_depth == 0 && del_depth == 0 && txbx_depth == 0 =>
                {
                    out.push_str(&e.xml10_content());
                }
                Ok(Event::End(ref e)) => match e.name().as_ref() {
                    "mc:Fallback" => fallback_depth = fallback_depth.saturating_sub(1),
                    "w:txbxContent" if fallback_depth == 0 => {
                        txbx_depth = txbx_depth.saturating_sub(1)
                    }
                    "w:t" if fallback_depth == 0 && txbx_depth == 0 => in_wt = false,
                    "w:del" | "w:moveFrom" if fallback_depth == 0 && txbx_depth == 0 => {
                        del_depth = del_depth.saturating_sub(1)
                    }
                    _ => {}
                },
                _ => {}
            }
        }
        out
    }

    #[test]
    fn crosscheck_and_span_cursor_match_naive_reference_behavior() {
        let loc = |p: usize| CitationLocation {
            part: "word/document.xml".to_string(),
            para_idx: Some(p),
            field_index: Some(p),
            citation_id: Some(format!("cit{p}")),
        };

        let mut tracker = BibCrossCheckTracker::default();
        tracker.has_rendered_zotero_bibl = true;
        tracker.has_rendered_references = true;

        let cited_cases = vec![
            // 1. DOI match (Layer 1)
            CitedCrossCheckItem {
                identity: "doi-item".to_string(),
                item_key: Some("KDOI".to_string()),
                title: Some("Unrelated Title In Zotero".to_string()),
                authors: vec!["Nobody".to_string()],
                year: Some("2018".to_string()),
                doi: Some("10.1038/s41586-020-2649-2".to_string()),
                pages: None,
                container_title: None,
                numeric_indices: BTreeSet::from([1]),
                first_location: loc(0),
            },
            // 2. Exact title match (Layer 2) with duplicate rendered entries
            CitedCrossCheckItem {
                identity: "exact-title".to_string(),
                item_key: Some("KEXACT".to_string()),
                title: Some("Adaptive Mesh Refinement for Atmospheric Convection".to_string()),
                authors: vec!["Keller".to_string()],
                year: Some("2021".to_string()),
                doi: None,
                pages: None,
                container_title: None,
                numeric_indices: BTreeSet::from([2]),
                first_location: loc(1),
            },
            // 3. Truncated prefix match (Layer 2 prefix)
            CitedCrossCheckItem {
                identity: "prefix-title".to_string(),
                item_key: Some("KPREF".to_string()),
                title: Some(
                    "Longitudinal Study of Urban Microclimate Thermal Gradients Across Coastal Megacities"
                        .to_string(),
                ),
                authors: vec!["Martinez".to_string()],
                year: Some("2022".to_string()),
                doi: None,
                pages: None,
                container_title: None,
                numeric_indices: BTreeSet::from([3]),
                first_location: loc(2),
            },
            // 4. Year + pages + container match (Layer 3)
            CitedCrossCheckItem {
                identity: "year-pages".to_string(),
                item_key: Some("KPAGES".to_string()),
                title: Some("Completely Renamed Manuscript Title".to_string()),
                authors: vec!["DifferentAuthor".to_string()],
                year: Some("2019".to_string()),
                doi: None,
                pages: Some("412-429".to_string()),
                container_title: Some("Journal of Fluid Mechanics".to_string()),
                numeric_indices: BTreeSet::new(),
                first_location: loc(3),
            },
            // 5. CJK author + title match (Layer 5 non-ASCII author guard)
            CitedCrossCheckItem {
                identity: "cjk-item".to_string(),
                item_key: Some("KCJK".to_string()),
                title: Some("深度强化学习在复杂网络调度中的应用研究".to_string()),
                authors: vec!["张伟".to_string()],
                year: Some("2023".to_string()),
                doi: None,
                pages: None,
                container_title: None,
                numeric_indices: BTreeSet::from([5]),
                first_location: loc(4),
            },
            // 6. Metadata-less numeric citation
            CitedCrossCheckItem {
                identity: "num-only".to_string(),
                item_key: None,
                title: None,
                authors: Vec::new(),
                year: None,
                doi: None,
                pages: None,
                container_title: None,
                numeric_indices: BTreeSet::from([6]),
                first_location: loc(5),
            },
            // 7. Missing cited item (must emit REFERENCES_MISSING_CITED)
            CitedCrossCheckItem {
                identity: "missing-item".to_string(),
                item_key: Some("KMISS".to_string()),
                title: Some("Nonexistent Reference That Never Appears".to_string()),
                authors: vec!["Phantom".to_string()],
                year: Some("2024".to_string()),
                doi: None,
                pages: Some("901-910".to_string()),
                container_title: Some("Phantom Review".to_string()),
                numeric_indices: BTreeSet::new(),
                first_location: loc(6),
            },
        ];

        for item in &cited_cases {
            tracker
                .cited_items
                .insert(item.identity.clone(), item.clone());
        }
        tracker.plain_numeric_indices.insert(7, loc(7));

        let rendered_entries = vec![
            RenderedRefEntry {
                source_is_zotero_bibl: true,
                part: "word/document.xml".to_string(),
                para_idx: Some(10),
                field_index: Some(1),
                text: "[1] Harris, B. (2020). Array programming with NumPy. Nature, 585, 357-362. https://doi.org/10.1038/s41586-020-2649-2".to_string(),
                leading_num: Some(1),
            },
            // Duplicate rendered entry across ZOTERO_BIBL and plain References
            RenderedRefEntry {
                source_is_zotero_bibl: true,
                part: "word/document.xml".to_string(),
                para_idx: Some(11),
                field_index: Some(1),
                text: "[2] Keller, M. (2021). Adaptive Mesh Refinement for Atmospheric Convection. Weather Rev.".to_string(),
                leading_num: Some(2),
            },
            RenderedRefEntry {
                source_is_zotero_bibl: false,
                part: "word/document.xml".to_string(),
                para_idx: Some(12),
                field_index: None,
                text: "[2] Keller, M. (2021). Adaptive Mesh Refinement for Atmospheric Convection. Weather Rev.".to_string(),
                leading_num: Some(2),
            },
            RenderedRefEntry {
                source_is_zotero_bibl: false,
                part: "word/document.xml".to_string(),
                para_idx: Some(13),
                field_index: None,
                text: "[3] Martinez, L. (2022). Longitudinal Study of Urban Microclimate Thermal Gradients... Clim. Dyn.".to_string(),
                leading_num: Some(3),
            },
            RenderedRefEntry {
                source_is_zotero_bibl: false,
                part: "word/document.xml".to_string(),
                para_idx: Some(14),
                field_index: None,
                text: "[4] Chen, Q. (2019). Vortex Dynamics in Stratified Shear. Journal of Fluid Mechanics, 870, 412-429.".to_string(),
                leading_num: Some(4),
            },
            RenderedRefEntry {
                source_is_zotero_bibl: false,
                part: "word/document.xml".to_string(),
                para_idx: Some(15),
                field_index: None,
                text: "[5] 张伟. 深度强化学习在复杂网络调度中的应用研究[J]. 计算机学报, 2023, 46(2): 1-15.".to_string(),
                leading_num: Some(5),
            },
            RenderedRefEntry {
                source_is_zotero_bibl: false,
                part: "word/document.xml".to_string(),
                para_idx: Some(16),
                field_index: None,
                text: "[6] Metadata-less numeric entry (2020).".to_string(),
                leading_num: Some(6),
            },
            RenderedRefEntry {
                source_is_zotero_bibl: false,
                part: "word/document.xml".to_string(),
                para_idx: Some(17),
                field_index: None,
                text: "[7] Plain numeric citation entry (2020).".to_string(),
                leading_num: Some(7),
            },
            // Uncited entry (must emit REFERENCES_UNCITED_ENTRY)
            RenderedRefEntry {
                source_is_zotero_bibl: false,
                part: "word/document.xml".to_string(),
                para_idx: Some(18),
                field_index: None,
                text: "[8] Uncited, Z. (2017). Completely Uncited Monograph. Academic Press.".to_string(),
                leading_num: Some(8),
            },
        ];
        tracker.rendered_entries = rendered_entries.clone();

        // Naive pair-by-pair check using cited_matches_prepared over all (C, R) pairs
        let colliding_nums = HashSet::new();
        let prepared_rendered: Vec<PreparedRenderedEntry<'_>> = rendered_entries
            .iter()
            .map(PreparedRenderedEntry::new)
            .collect();
        let mut naive_matched = vec![false; rendered_entries.len()];
        let mut naive_missing = Vec::new();
        for item in tracker.cited_items.values() {
            let prep_c = PreparedCitedItem::new(item);
            let mut found = false;
            for (idx, pr) in prepared_rendered.iter().enumerate() {
                if cited_matches_prepared(&prep_c, pr, &colliding_nums) {
                    naive_matched[idx] = true;
                    found = true;
                }
            }
            if !found {
                naive_missing.push(item.identity.clone());
            }
        }
        for &num in tracker.plain_numeric_indices.keys() {
            for (idx, r) in rendered_entries.iter().enumerate() {
                if r.leading_num == Some(num) {
                    naive_matched[idx] = true;
                }
            }
        }
        let naive_uncited_count = naive_matched.iter().filter(|&&m| !m).count();

        let findings = tracker.into_findings(&HashSet::new(), &HashSet::new());
        let opt_missing: Vec<&AuditFinding> = findings
            .iter()
            .filter(|f| f.code == "REFERENCES_MISSING_CITED")
            .collect();
        let opt_uncited: Vec<&AuditFinding> = findings
            .iter()
            .filter(|f| {
                f.code == "REFERENCES_UNCITED_ENTRY" || f.code == "ZOTERO_BIBL_UNCITED_ENTRY"
            })
            .collect();

        assert_eq!(naive_missing, vec!["missing-item".to_string()]);
        assert_eq!(opt_missing.len(), naive_missing.len());
        assert_eq!(naive_uncited_count, 1);
        assert_eq!(opt_uncited.len(), naive_uncited_count);

        // Overlapping, nested, unsorted, and adjacent SDT/field spans equivalence
        let para_xml = concat!(
            "<w:p>",
            "<w:r><w:t>Before </w:t></w:r>",
            "<w:sdt><w:sdtContent><w:r><w:t>NestedField</w:t></w:r></w:sdtContent></w:sdt>",
            "<w:r><w:t>Middle </w:t></w:r>",
            "<w:r><w:t>OverlapA</w:t></w:r>",
            "<w:r><w:t>OverlapB</w:t></w:r>",
            "<w:r><w:t>After</w:t></w:r>",
            "</w:p>"
        );
        let base_offset = 1000usize;
        let sdt_start = base_offset + para_xml.find("<w:sdt>").unwrap();
        let sdt_end = base_offset + para_xml.find("</w:sdt>").unwrap() + "</w:sdt>".len();
        let inner_start = base_offset + para_xml.find("NestedField").unwrap() - 5;
        let inner_end = inner_start + 20;
        let ov_a_start = base_offset + para_xml.find("<w:r><w:t>OverlapA").unwrap();
        let ov_a_end = ov_a_start + "<w:r><w:t>OverlapA</w:t></w:r>".len();
        let ov_b_start = ov_a_end - 4;
        let ov_b_end = base_offset
            + para_xml.find("OverlapB</w:t></w:r>").unwrap()
            + "OverlapB</w:t></w:r>".len();

        // Deliberately unsorted, nested, overlapping, adjacent, and out-of-range spans
        let raw_spans = vec![
            ByteSpan {
                start: ov_b_start,
                end: ov_b_end,
            },
            ByteSpan {
                start: inner_start,
                end: inner_end,
            },
            ByteSpan {
                start: 200,
                end: 350,
            },
            ByteSpan {
                start: sdt_start,
                end: sdt_end,
            },
            ByteSpan {
                start: ov_a_start,
                end: ov_a_end,
            },
            ByteSpan {
                start: base_offset + para_xml.len() + 50,
                end: base_offset + para_xml.len() + 90,
            },
            ByteSpan {
                start: sdt_start,
                end: sdt_start,
            }, // empty span
        ];
        let merged_spans = merge_sorted_field_spans(&raw_spans);
        let naive_text =
            naive_extract_paragraph_text_outside_fields(para_xml, base_offset, &raw_spans);
        let opt_text = extract_paragraph_text_outside_fields(para_xml, base_offset, &merged_spans);
        assert_eq!(opt_text, naive_text);
        assert_eq!(opt_text, "Before Middle After");
    }

    #[test]
    fn ordered_char_lcs_ratio_not_called_when_year_in_r_is_false() {
        let cited = CitedCrossCheckItem {
            identity: "lazy-lcs-item".to_string(),
            item_key: Some("KLAZY".to_string()),
            title: Some("Quantum Entanglement in Photonic Waveguides".to_string()),
            authors: vec!["Hawking".to_string()],
            year: Some("2024".to_string()),
            doi: Some("10.1000/nonexistent".to_string()),
            pages: Some("101-120".to_string()),
            container_title: Some("Physical Review Letters".to_string()),
            numeric_indices: BTreeSet::from([1]),
            first_location: CitationLocation {
                part: "word/document.xml".to_string(),
                para_idx: Some(0),
                field_index: Some(0),
                citation_id: Some("citLazy".to_string()),
            },
        };
        let non_matching_rendered = vec![
            RenderedRefEntry {
                source_is_zotero_bibl: false,
                part: "word/document.xml".to_string(),
                para_idx: Some(1),
                field_index: None,
                text: "[2] Smith, J. (2019). Classical Thermodynamics of Ideal Gases. Physical Review Letters, 101-120.".to_string(),
                leading_num: Some(2),
            },
            RenderedRefEntry {
                source_is_zotero_bibl: false,
                part: "word/document.xml".to_string(),
                para_idx: Some(2),
                field_index: None,
                text: "[3] Doe, A. Undated Technical Note on Classical Mechanics.".to_string(),
                leading_num: Some(3),
            },
        ];

        let prepared_cited = PreparedCitedItem::new(&cited);
        let colliding_nums = HashSet::new();
        TEST_LCS_CALL_COUNT.with(|c| c.set(0));
        for r in &non_matching_rendered {
            let prep_r = PreparedRenderedEntry::new(r);
            assert!(!cited_matches_prepared(
                &prepared_cited,
                &prep_r,
                &colliding_nums
            ));
        }
        let calls_when_year_absent = TEST_LCS_CALL_COUNT.with(|c| c.get());
        assert_eq!(
            calls_when_year_absent, 0,
            "ordered_char_lcs_ratio must not be called when year_in_r is false"
        );

        // Sanity check: when year_in_r IS true and Layer 4 runs, the counter increments.
        let same_year_non_match = RenderedRefEntry {
            source_is_zotero_bibl: false,
            part: "word/document.xml".to_string(),
            para_idx: Some(3),
            field_index: None,
            text: "[4] Brown, T. (2024). Unrelated Acoustic Resonance Study. Nature Physics."
                .to_string(),
            leading_num: Some(4),
        };
        let prep_same_year = PreparedRenderedEntry::new(&same_year_non_match);
        assert!(!cited_matches_prepared(
            &prepared_cited,
            &prep_same_year,
            &colliding_nums
        ));
        assert!(
            TEST_LCS_CALL_COUNT.with(|c| c.get()) > 0,
            "expected ordered_char_lcs_ratio to run when year_in_r is true in Layer 4"
        );
    }

    fn build_synthetic_manuscript_xml(ref_count: usize) -> String {
        let mut body = String::with_capacity(ref_count * 1200);
        body.push_str("<w:body>");
        for i in 1..=ref_count {
            let year = 1995 + (i % 30);
            let key = format!("SYN{:05}", i);
            let author = format!("Researcher{:04}", i);
            let title = format!(
                "Study{i:04} Multiscale Dynamics in Synthetic Benchmark Model Number {i:04}"
            );
            let journal = format!("Journal of Applied Computational Science Series {}", i % 17);
            let pages = format!("{}-{}", 100 + (i % 400), 115 + (i % 400));
            let entry = BibEntry {
                key: key.clone(),
                uri: format!("http://zotero.org/users/100/items/{key}"),
                title: title.clone(),
                first_author: author.clone(),
                year: year.to_string(),
                csl_json: json!({
                    "id": i as i64,
                    "type": "article-journal",
                    "title": title,
                    "container-title": journal,
                    "page": pages,
                    "author": [{"family": author, "given": "Alex"}],
                    "issued": { "date-parts": [[year as i64]] }
                }),
            };
            let cit_id = format!("citSYN{i:05}");
            let field_xml =
                ZoteroLiveBuilder::build_field_xml(&cit_id, &[entry], &format!("[{i}]"), false)
                    .unwrap();
            body.push_str(&format!(
                "<w:p><w:r><w:t>Previous work examined multiscale behavior in study {i} </w:t></w:r>{field_xml}<w:r><w:t> under controlled conditions.</w:t></w:r></w:p>"
            ));
        }

        body.push_str("<w:p><w:r><w:t>References</w:t></w:r></w:p>");
        for i in 1..=ref_count {
            let year = 1995 + (i % 30);
            let author = format!("Researcher{:04}", i);
            let title = format!(
                "Study{i:04} Multiscale Dynamics in Synthetic Benchmark Model Number {i:04}"
            );
            let journal = format!("Journal of Applied Computational Science Series {}", i % 17);
            let pages = format!("{}-{}", 100 + (i % 400), 115 + (i % 400));
            let ref_text = format!("[{i}] {author}, A. ({year}). {title}. {journal}, {pages}.");
            body.push_str(&format!(
                "<w:p><w:r><w:t>{}</w:t></w:r></w:p>",
                wordx_span::escape_xml_text(&ref_text)
            ));
        }
        body.push_str("</w:body>");
        wrap_doc(&body)
    }

    #[test]
    fn benchmark_audit_scaling_100_and_500_references() {
        let doc_100 = build_synthetic_manuscript_xml(100);
        let doc_500 = build_synthetic_manuscript_xml(500);
        let opts = CitationAuditOptions::default();

        let reset_counters = || {
            NORMALIZE_CROSSCHECK_CALLS.with(|c| c.set(0));
            MATCHES_LAYERS_3_TO_5_CALLS.with(|c| c.set(0));
            FIELD_SPAN_CURSOR_STEPS.with(|c| c.set(0));
        };
        let read_counters = || {
            (
                NORMALIZE_CROSSCHECK_CALLS.with(std::cell::Cell::get),
                MATCHES_LAYERS_3_TO_5_CALLS.with(std::cell::Cell::get),
                FIELD_SPAN_CURSOR_STEPS.with(std::cell::Cell::get),
            )
        };

        reset_counters();
        let t0 = std::time::Instant::now();
        let rep_100 = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc_100)],
            None,
            None,
            None,
            opts,
        )
        .unwrap();
        let elapsed_100 = t0.elapsed();
        let (norm_100, layers_3_to_5_100, cursor_steps_100) = read_counters();

        reset_counters();
        let t1 = std::time::Instant::now();
        let rep_500 = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc_500)],
            None,
            None,
            None,
            opts,
        )
        .unwrap();
        let elapsed_500 = t1.elapsed();
        let (norm_500, layers_3_to_5_500, cursor_steps_500) = read_counters();

        assert_eq!(rep_100.total_citations, 100);
        assert_eq!(rep_500.total_citations, 500);
        assert!(
            rep_100
                .findings
                .iter()
                .all(|f| f.code != "REFERENCES_MISSING_CITED"
                    && f.code != "REFERENCES_UNCITED_ENTRY"),
            "unexpected 100-ref cross-check findings: {:?}",
            rep_100.findings
        );
        assert!(
            rep_500
                .findings
                .iter()
                .all(|f| f.code != "REFERENCES_MISSING_CITED"
                    && f.code != "REFERENCES_UNCITED_ENTRY"),
            "unexpected 500-ref cross-check findings: {:?}",
            rep_500.findings
        );
        let ratio = elapsed_500.as_secs_f64() / elapsed_100.as_secs_f64().max(1e-6);
        eprintln!(
            "audit_citations_in_parts_with_options benchmark: 100 refs = {:?} (norm={norm_100}, layers3_5={layers_3_to_5_100}, cursor_steps={cursor_steps_100}), 500 refs = {:?} (norm={norm_500}, layers3_5={layers_3_to_5_500}, cursor_steps={cursor_steps_500}), 500/100 ratio = {:.2}x",
            elapsed_100, elapsed_500, ratio
        );
        assert_eq!(
            norm_100, 100,
            "expected each of 100 references to be normalized once"
        );
        assert_eq!(
            norm_500, 500,
            "expected each of 500 references to be normalized once"
        );
        assert_eq!(
            layers_3_to_5_100, 0,
            "expected Phase 1 matching to avoid fallback layers 3-5 for 100 references"
        );
        assert_eq!(
            layers_3_to_5_500, 0,
            "expected Phase 1 matching to avoid fallback layers 3-5 for 500 references"
        );
        assert!(
            cursor_steps_100 > 0 && cursor_steps_100 <= 100,
            "expected bounded monotonic cursor steps for 100 references, got {cursor_steps_100}"
        );
        assert_eq!(
            cursor_steps_500,
            cursor_steps_100 * 5,
            "expected field-span cursor steps to scale linearly between 100 and 500 references"
        );
    }
}
