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
use crate::detect::{CitationKind, classify_instr, extract_zotero_json_slice};
use crate::validate::validate_citations;
use crate::zotero_db::normalize_doi_value;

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
    pub track_changes_hazards: Vec<AuditTrackHazard>,
    pub preference_issues: Vec<AuditPrefIssue>,
    pub missing_items: Vec<MissingCitedItem>,
    pub stale_items: Vec<StaleCitedItem>,
    pub uncited_items: Vec<UncitedLibraryItem>,
    pub issue_count: usize,
    pub is_clean: bool,
}

impl CiteAuditReport {
    /// Count of structural/integrity/metadata issues excluding `uncited_items`.
    pub fn integrity_issue_count(&self) -> usize {
        self.orphan_fld_chars.len()
            + self.field_errors.len()
            + self.duplicate_citation_ids.len()
            + self.track_changes_hazards.len()
            + self.preference_issues.len()
            + self.missing_items.len()
            + self.stale_items.len()
    }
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
                        if let Some(k) = extract_item_key_from_uri(u) {
                            if seen_keys.insert(k.to_string()) {
                                keys.push(k.to_string());
                            }
                        }
                    }
                }
                if let Some(id_str) = item
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if seen_keys.insert(id_str.to_string()) {
                        keys.push(id_str.to_string());
                    }
                }
                if let Some(item_data) = item.get("itemData") {
                    if let Some(ck) = item_data
                        .get("citation-key")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if seen_keys.insert(ck.to_string()) {
                            keys.push(ck.to_string());
                        }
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

/// Audits citations across all document/note/header/footer XML parts, optional
/// `docProps/custom.xml`, optional reference `library_entries` (for missing/stale checks),
/// and optional `uncited_scope_entries` (collection or `.bib`/`.ris` entries for uncited checks).
pub fn audit_citations_in_parts(
    parts: &[(&str, &str)],
    custom_xml: Option<&str>,
    library_entries: Option<&[BibEntry]>,
    uncited_scope_entries: Option<&[BibEntry]>,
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

    for &(part_name, xml) in parts {
        parts_scanned.push(part_name.to_string());
        let index = DocumentIndex::parse(xml)?;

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

            if is_bibliography_kind(kind) {
                total_bibliographies += 1;
            } else {
                total_citations += 1;
            }

            if kind == CitationKind::ZoteroItem {
                zotero_items_count += 1;
            } else if kind == CitationKind::ZoteroBibl {
                zotero_bibs_count += 1;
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
                inspect_zotero_citation_items(
                    val,
                    &location,
                    library_entries.is_some(),
                    &lib_by_uri,
                    &lib_by_key,
                    &mut unique_cited_identities,
                    &mut cited_keys,
                    &mut cited_uris,
                    &mut missing_map,
                    &mut stale_map,
                );
            }

            let slice = field.full_span.slice(xml);
            let touches_internal_rev = contains_revision_tag(slice);
            if field.in_revision || touches_internal_rev {
                let manager = kind.manager_name();
                let reason = revision_overlap_reason(manager, field.in_revision, touches_internal_rev);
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
            let has_revs = index.revision_stats.ins_count + index.revision_stats.del_count > 0;
            let enclosing_revs = if has_revs {
                collect_sdt_enclosing_revisions(xml, &index.sdt_citation_spans)
            } else {
                vec![false; index.sdt_citation_spans.len()]
            };

            for (sdt_span, in_enclosing_rev) in
                index.sdt_citation_spans.iter().zip(enclosing_revs)
            {
                total_citations += 1;
                let slice = sdt_span.slice(xml);
                let touches_internal_rev = contains_revision_tag(slice);
                if in_enclosing_rev || touches_internal_rev {
                    let para_idx = index
                        .paragraphs
                        .iter()
                        .position(|p| p.span.start <= sdt_span.start && sdt_span.end <= p.span.end);
                    let kind = CitationKind::MendeleySdt;
                    let manager = kind.manager_name();
                    let reason = revision_overlap_reason(manager, in_enclosing_rev, touches_internal_rev);
                    track_changes_hazards.push(AuditTrackHazard {
                        part: part_name.to_string(),
                        kind,
                        manager: manager.to_string(),
                        field_index: None,
                        para_idx,
                        citation_id: None,
                        reason,
                        snippet: extract_plain_w_t(slice).chars().take(80).collect(),
                    });
                }
            }
        }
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

    let (prefs_present, style_id, preference_issues) =
        audit_zotero_preferences(custom_xml, zotero_items_count, zotero_bibs_count);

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

    let missing_items: Vec<MissingCitedItem> = missing_map.into_values().collect();
    let stale_items: Vec<StaleCitedItem> = stale_map.into_values().collect();

    let issue_count = orphan_fld_chars.len()
        + field_errors.len()
        + duplicate_citation_ids.len()
        + track_changes_hazards.len()
        + preference_issues.len()
        + missing_items.len()
        + stale_items.len()
        + uncited_items.len();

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
        track_changes_hazards,
        preference_issues,
        missing_items,
        stale_items,
        uncited_items,
        issue_count,
        is_clean: issue_count == 0,
    })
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

fn audit_zotero_preferences(
    custom_xml: Option<&str>,
    zotero_items_count: usize,
    zotero_bibs_count: usize,
) -> (bool, Option<String>, Vec<AuditPrefIssue>) {
    let mut issues = Vec::new();
    let has_zotero_fields = zotero_items_count + zotero_bibs_count > 0;
    let has_bib_field = zotero_bibs_count > 0;

    match read_zotero_prefs(custom_xml) {
        Err(e) => {
            issues.push(AuditPrefIssue {
                kind: "corrupt_zotero_prefs".to_string(),
                message: format!("Failed to parse ZOTERO_PREF_* metadata: {e}"),
            });
            (false, None, issues)
        }
        Ok(None) => {
            if has_zotero_fields {
                issues.push(AuditPrefIssue {
                    kind: "missing_zotero_prefs".to_string(),
                    message: "Document contains live Zotero fields but docProps/custom.xml has no ZOTERO_PREF_* settings".to_string(),
                });
            }
            (false, None, issues)
        }
        Ok(Some(prefs)) => {
            let style_id = prefs
                .style_id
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

            (true, style_id, issues)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn inspect_zotero_citation_items(
    val: &Value,
    location: &CitationLocation,
    library_checked: bool,
    lib_by_uri: &HashMap<&str, &BibEntry>,
    lib_by_key: &HashMap<&str, &BibEntry>,
    unique_cited_identities: &mut HashSet<String>,
    cited_keys: &mut HashSet<String>,
    cited_uris: &mut HashSet<String>,
    missing_map: &mut BTreeMap<String, MissingCitedItem>,
    stale_map: &mut BTreeMap<String, StaleCitedItem>,
) {
    let Some(items) = val.get("citationItems").and_then(|v| v.as_array()) else {
        return;
    };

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

        let identity = if !primary_key.is_empty() {
            primary_key.to_string()
        } else if !primary_uri.is_empty() {
            primary_uri.to_string()
        } else {
            continue;
        };
        unique_cited_identities.insert(identity.clone());

        if !library_checked {
            continue;
        }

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
        let embedded_title = item_data
            .and_then(|d| d.get("title"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let embedded_year = item_data.and_then(extract_csl_year);

        match matched {
            None => {
                let entry = missing_map.entry(identity).or_insert_with(|| MissingCitedItem {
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
                    let stale = stale_map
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
        if let Some(s) = first_part.as_str() {
            if let Some(y) = extract_4digit_year(s) {
                return Some(y);
            }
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
    let mut seen: BTreeSet<usize> = BTreeSet::new();

    loop {
        let pos = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                match e.name().as_ref() {
                    b"w:ins" => ins_depth += 1,
                    b"w:del" => del_depth += 1,
                    b"w:sdt" => {
                        if let Some(&idx) = start_to_idx.get(&pos) {
                            out[idx] = ins_depth > 0 || del_depth > 0;
                            seen.insert(idx);
                            if seen.len() == sdt_spans.len() {
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if e.name().as_ref() == b"w:sdt" {
                    if let Some(&idx) = start_to_idx.get(&pos) {
                        out[idx] = ins_depth > 0 || del_depth > 0;
                        seen.insert(idx);
                        if seen.len() == sdt_spans.len() {
                            break;
                        }
                    }
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                b"w:ins" => ins_depth = ins_depth.saturating_sub(1),
                b"w:del" => del_depth = del_depth.saturating_sub(1),
                _ => {}
            },
            _ => {}
        }
    }
    out
}

fn extract_plain_w_t(fragment: &str) -> String {
    let mut out = String::new();
    let mut reader = Reader::from_str(fragment);
    let mut in_t = false;
    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) if e.name().as_ref() == b"w:t" => {
                in_t = true;
            }
            Ok(Event::End(ref e)) if e.name().as_ref() == b"w:t" => {
                in_t = false;
            }
            Ok(Event::Text(ref e)) if in_t => {
                if let Ok(t) = e.unescape() {
                    out.push_str(&t);
                }
            }
            _ => {}
        }
    }
    out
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
        let e1 = make_entry("KEY00001", "Hadley Cell Dynamics", "2020", 1);
        let f1 = ZoteroLiveBuilder::build_field_xml("citA1111", &[e1.clone()], "(1)", false).unwrap();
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
        let rep = audit_citations_in_parts(
            &[("word/document.xml", &doc)],
            Some(&custom),
            Some(&lib),
            Some(&lib),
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

        let f_doc = ZoteroLiveBuilder::build_field_xml("dupID123", &[old_e1], "(1)", false).unwrap();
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
            .replace("hasBibliography=&quot;0&quot;", "hasBibliography=&quot;1&quot;");

        let lib = vec![lib_e1, uncited_e];
        let rep = audit_citations_in_parts(
            &[
                ("word/document.xml", &doc),
                ("word/footnotes.xml", &footnotes),
            ],
            Some(&custom_bad),
            Some(&lib),
            Some(&lib),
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
}
