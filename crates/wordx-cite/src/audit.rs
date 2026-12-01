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
use crate::zotero_db::{is_unsplit_cjk_personal_name, normalize_doi_value};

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
    pub issue_count: usize,
    pub is_clean: bool,
}

impl CiteAuditReport {
    /// Count of structural/integrity/metadata issues excluding `uncited_items`.
    pub fn integrity_issue_count(&self) -> usize {
        self.orphan_fld_chars.len()
            + self.field_errors.len()
            + self.duplicate_citation_ids.len()
            + self.duplicate_bibliography_works.len()
            + self.track_changes_hazards.len()
            + self.preference_issues.len()
            + self.missing_items.len()
            + self.stale_items.len()
            + self.naked_superscripts.len()
            + self.cjk_unsplit_creators.len()
            + self.placeholder_pdf_titles.len()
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
    let mut naked_superscripts: Vec<NakedSuperscriptItem> = Vec::new();
    let mut dup_work_tracker = DuplicateWorkTracker::default();
    let mut hygiene_tracker = MetadataHygieneTracker::default();

    for &(part_name, xml) in parts {
        parts_scanned.push(part_name.to_string());
        let index = DocumentIndex::parse(xml)?;

        for finding in scan_superscript_findings_in_part(part_name, xml, &index) {
            if finding.kind == SuperscriptIssueKind::NakedCitation {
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
                    &mut dup_work_tracker,
                    &mut hygiene_tracker,
                );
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
            let has_revs = index.revision_stats.ins_count + index.revision_stats.del_count > 0;
            let enclosing_revs = if has_revs {
                collect_sdt_enclosing_revisions(xml, &index.sdt_citation_spans)
            } else {
                vec![false; index.sdt_citation_spans.len()]
            };

            for (sdt_span, in_enclosing_rev) in index.sdt_citation_spans.iter().zip(enclosing_revs)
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
        + placeholder_pdf_titles.len();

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
        issue_count,
        is_clean: issue_count == 0,
    })
}

const SUPERSCRIPT_UNIT_TOKENS: &[&str] = &[
    "m", "cm", "mm", "km", "dm", "um", "nm", "s", "ms", "min", "h", "hr", "d", "day", "yr", "K",
    "Pa", "hPa", "kPa", "MPa", "bar", "kg", "g", "mg", "W", "kW", "MW", "J", "kJ", "N", "mol",
    "Hz", "kHz", "MHz", "GHz", "V", "A", "L", "mL", "%", "°",
];

const BODY_SECTION_PREFIXES: &[&str] = &[
    "abstract",
    "summary",
    "introduction",
    "background",
    "methods",
    "materials and methods",
    "results",
    "discussion",
    "conclusions",
    "references",
    "acknowledg",
    "摘要",
    "引言",
    "前言",
    "正文",
    "方法",
    "结果",
    "讨论",
    "参考文献",
];

const AFFILIATION_KEYWORDS: &[&str] = &[
    "university",
    "department",
    "institute",
    "laboratory",
    "college",
    "school of",
    "academy of",
    "center for",
    "centre for",
    "faculty of",
    "correspondence",
    "corresponding author",
    "affiliation",
    "大学",
    "学院",
    "研究所",
    "实验室",
    "通讯作者",
    "邮箱",
];

#[derive(Debug, Clone)]
struct RunPiece {
    text: String,
    is_superscript: bool,
}

fn is_affiliation_paragraph(para_idx: usize, para_text: &str, seen_body_section: bool) -> bool {
    let lower = para_text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    if lower.contains('@') {
        return true;
    }
    if para_idx < 30 && !seen_body_section {
        return AFFILIATION_KEYWORDS.iter().any(|kw| lower.contains(kw));
    }
    false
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

fn is_author_list_paragraph(
    para_idx: usize,
    para_text: &str,
    runs: &[RunPiece],
    seen_body_section: bool,
) -> bool {
    if seen_body_section || para_idx >= 15 || ends_with_prose_sentence(para_text) {
        return false;
    }
    let has_short_sup = runs.iter().any(|r| {
        let trimmed = r.text.trim();
        r.is_superscript && !trimmed.is_empty() && trimmed.chars().count() <= 8
    });
    if !has_short_sup {
        return false;
    }
    if runs
        .iter()
        .any(|r| r.is_superscript && r.text.chars().any(|c| matches!(c, '*' | '†' | '‡' | '§')))
    {
        return true;
    }
    let mut name_like_sup = false;
    let mut prefix = String::new();
    for r in runs {
        if r.is_superscript {
            let trimmed_pre = prefix.trim_end();
            let last_tok = trimmed_pre
                .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ')'))
                .next_back()
                .unwrap_or("");
            if last_tok
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
            {
                name_like_sup = true;
            }
        }
        prefix.push_str(&r.text);
    }
    name_like_sup && (para_text.contains(',') || para_text.contains(" and "))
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

fn is_unit_or_exponent_context(sup: &str, preceding_raw: &str) -> bool {
    if sup.starts_with(['−', '-', '+', '°']) {
        return true;
    }
    if sup
        .chars()
        .any(|c| matches!(c, '*' | '†' | '‡' | '§' | '#'))
    {
        return true;
    }
    if is_ordinal_superscript(sup, preceding_raw) {
        return true;
    }
    if let Some(last_ch) = preceding_raw.chars().last() {
        if matches!(last_ch, '^' | '−' | '-' | '×' | '°') {
            return true;
        }
        if !last_ch.is_whitespace() {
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

/// Scans an OOXML text part (`word/document.xml`, `footnotes.xml`, `endnotes.xml`) in a single pass
/// for non-field `<w:vertAlign w:val="superscript"/>` runs indicating hardcoded citations (`NakedCitation`)
/// or accidental superscript formatting leakage (`SuperscriptLeak`).
pub fn scan_superscript_findings_in_part(
    part_name: &str,
    xml: &str,
    _index: &DocumentIndex,
) -> Vec<SuperscriptFinding> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut findings = Vec::new();
    let mut next_para_idx = 0usize;
    let mut para_stack: Vec<(usize, Option<String>, Vec<RunPiece>)> = Vec::new();
    let mut seen_body_section = false;

    let mut fallback_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut math_depth = 0usize;
    let mut del_depth = 0usize;
    let mut fld_simple_depth = 0usize;
    let mut fld_char_depth = 0usize;

    let mut in_run = false;
    let mut run_is_sup = false;
    let mut run_has_note_ref = false;
    let mut run_text = String::new();
    let mut in_wt = false;

    let mut flush_paragraph = |p_idx: usize, para_id: Option<String>, raw_runs: Vec<RunPiece>| {
        let mut coalesced: Vec<RunPiece> = Vec::with_capacity(raw_runs.len());
        for piece in raw_runs {
            if piece.text.is_empty() {
                continue;
            }
            if let Some(last) = coalesced.last_mut() {
                if last.is_superscript == piece.is_superscript {
                    last.text.push_str(&piece.text);
                    continue;
                }
            }
            coalesced.push(piece);
        }

        let para_text: String = coalesced.iter().map(|r| r.text.as_str()).collect();
        let trimmed_para = para_text.trim();
        let para_lower = trimmed_para.to_ascii_lowercase();
        if part_name == "word/document.xml"
            && BODY_SECTION_PREFIXES
                .iter()
                .any(|pfx| para_lower.starts_with(pfx))
        {
            seen_body_section = true;
        }

        if coalesced.iter().all(|r| !r.is_superscript) {
            return;
        }
        if is_affiliation_paragraph(p_idx, trimmed_para, seen_body_section)
            || is_author_list_paragraph(p_idx, trimmed_para, &coalesced, seen_body_section)
        {
            return;
        }

        let mut preceding = String::new();
        for piece in &coalesced {
            if piece.is_superscript {
                let sup_trim = piece.text.trim();
                if !sup_trim.is_empty() && !is_unit_or_exponent_context(sup_trim, &preceding) {
                    if is_missing_citation_placeholder(sup_trim) {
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
                    } else if is_naked_numeric_citation(sup_trim) {
                        findings.push(SuperscriptFinding {
                            kind: SuperscriptIssueKind::NakedCitation,
                            part: part_name.to_string(),
                            para_idx: Some(p_idx),
                            para_id: para_id.clone(),
                            text: sup_trim.to_string(),
                            snippet: make_para_snippet(trimmed_para, sup_trim),
                            reason: "naked hardcoded superscript citation outside dynamic field"
                                .to_string(),
                        });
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
    };

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:p" => {
                        let p_idx = next_para_idx;
                        next_para_idx += 1;
                        let mut p_id = None;
                        for attr in e.attributes().flatten() {
                            if attr.key.local_name().as_ref() == b"paraId" {
                                if let Ok(v) = std::str::from_utf8(&attr.value) {
                                    let t = v.trim();
                                    if !t.is_empty() {
                                        p_id = Some(t.to_string());
                                    }
                                }
                            }
                        }
                        para_stack.push((p_idx, p_id, Vec::new()));
                    }
                    b"w:pPr" if !para_stack.is_empty() => ppr_depth += 1,
                    b"m:oMath" | b"m:oMathPara" => math_depth += 1,
                    b"w:del" if ppr_depth == 0 => del_depth += 1,
                    b"w:fldSimple" => fld_simple_depth += 1,
                    b"w:r" if ppr_depth == 0 && del_depth == 0 => {
                        in_run = true;
                        run_is_sup = false;
                        run_has_note_ref = false;
                        run_text.clear();
                    }
                    b"w:vertAlign" if in_run && math_depth == 0 => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"w:val" {
                                if let Ok(v) = std::str::from_utf8(&attr.value) {
                                    if v.trim().eq_ignore_ascii_case("superscript") {
                                        run_is_sup = true;
                                    }
                                }
                            }
                        }
                    }
                    b"w:footnoteReference" | b"w:endnoteReference" if in_run => {
                        run_has_note_ref = true;
                    }
                    b"w:fldChar" if in_run => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"w:fldCharType" {
                                if let Ok(v) = std::str::from_utf8(&attr.value) {
                                    match v.trim() {
                                        "begin" => fld_char_depth += 1,
                                        "end" => fld_char_depth = fld_char_depth.saturating_sub(1),
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    b"w:t" if in_run && ppr_depth == 0 && del_depth == 0 => {
                        in_wt = true;
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    b"w:p" => {
                        next_para_idx += 1;
                    }
                    b"w:vertAlign" if in_run && math_depth == 0 => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"w:val" {
                                if let Ok(v) = std::str::from_utf8(&attr.value) {
                                    if v.trim().eq_ignore_ascii_case("superscript") {
                                        run_is_sup = true;
                                    }
                                }
                            }
                        }
                    }
                    b"w:footnoteReference" | b"w:endnoteReference" if in_run => {
                        run_has_note_ref = true;
                    }
                    b"w:fldChar" if in_run => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"w:fldCharType" {
                                if let Ok(v) = std::str::from_utf8(&attr.value) {
                                    match v.trim() {
                                        "begin" => fld_char_depth += 1,
                                        "end" => fld_char_depth = fld_char_depth.saturating_sub(1),
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(ref e)) if in_wt && fallback_depth == 0 && del_depth == 0 => {
                if let Ok(t) = e.unescape() {
                    run_text.push_str(&t);
                }
            }
            Ok(Event::End(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == b"mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    b"w:t" => in_wt = false,
                    b"w:r" if in_run => {
                        if !run_text.is_empty() {
                            let is_sup = run_is_sup
                                && fld_char_depth == 0
                                && fld_simple_depth == 0
                                && math_depth == 0
                                && !run_has_note_ref;
                            if let Some((_, _, runs)) = para_stack.last_mut() {
                                runs.push(RunPiece {
                                    text: std::mem::take(&mut run_text),
                                    is_superscript: is_sup,
                                });
                            }
                        }
                        in_run = false;
                        run_is_sup = false;
                        run_has_note_ref = false;
                    }
                    b"w:fldSimple" => fld_simple_depth = fld_simple_depth.saturating_sub(1),
                    b"w:pPr" if !para_stack.is_empty() => ppr_depth = ppr_depth.saturating_sub(1),
                    b"m:oMath" | b"m:oMathPara" => math_depth = math_depth.saturating_sub(1),
                    b"w:del" if ppr_depth == 0 => del_depth = del_depth.saturating_sub(1),
                    b"w:p" => {
                        if let Some((p_idx, p_id, runs)) = para_stack.pop() {
                            flush_paragraph(p_idx, p_id, runs);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    findings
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
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = true;
    for ch in raw.chars() {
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
            if is_placeholder_pdf_title(title) {
                let entry = self
                    .pdf_titles
                    .entry((identity.to_string(), title.to_ascii_lowercase()))
                    .or_insert_with(|| PlaceholderPdfTitleWarning {
                        item_key: resolved_key.clone(),
                        uri: uri.to_string(),
                        title: title.clone(),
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
                if let Some(loc) = location {
                    if !entry.locations.contains(loc) {
                        entry.locations.push(loc.clone());
                    }
                }
            }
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
                    let entry = self
                        .cjk_creators
                        .entry((
                            identity.to_string(),
                            role.to_string(),
                            family.to_string(),
                        ))
                        .or_insert_with(|| CjkUnsplitCreatorWarning {
                            item_key: resolved_key.clone(),
                            uri: uri.to_string(),
                            role: role.to_string(),
                            family: family.to_string(),
                            title: resolved_title.clone(),
                            source: source.to_string(),
                            locations: Vec::new(),
                            reason: "unsplit 2-4 char CJK personal name stored in \"family\" without \"given\" or \"literal\""
                                .to_string(),
                        });
                    if entry.source != source {
                        entry.source = "cited_and_library".to_string();
                    }
                    if entry.uri.is_empty() && !uri.is_empty() {
                        entry.uri = uri.to_string();
                    }
                    if entry.title.is_none() && resolved_title.is_some() {
                        entry.title = resolved_title.clone();
                    }
                    if let Some(loc) = location {
                        if !entry.locations.contains(loc) {
                            entry.locations.push(loc.clone());
                        }
                    }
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
    dup_work_tracker: &mut DuplicateWorkTracker,
    hygiene_tracker: &mut MetadataHygieneTracker,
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
        }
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
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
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
            },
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

        let audit_rep =
            audit_citations_in_parts(&[("word/document.xml", doc)], None, None, None).unwrap();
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

        let rep = audit_citations_in_parts(
            &[("word/document.xml", &doc)],
            Some(&custom_bib),
            None,
            None,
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
        let rep = audit_citations_in_parts(
            &[("word/document.xml", &doc)],
            Some(&custom_bib),
            Some(&library),
            None,
        )
        .unwrap();

        assert!(!rep.is_clean);
        assert_eq!(rep.cjk_unsplit_creators.len(), 2);
        assert_eq!(rep.placeholder_pdf_titles.len(), 2);
        assert_eq!(rep.issue_count, 4);
        assert_eq!(rep.integrity_issue_count(), 4);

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
}
