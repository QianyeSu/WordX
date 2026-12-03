use std::collections::{BTreeSet, HashMap};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, RunBuilder, RunStyle, escape_xml_text,
    extract_para_style_template, verify_well_formed_xml,
};

use crate::CiteError;
use crate::backend::{
    BibEntry, CitationItemSpec, ResolvedCitationItem, resolved_item_to_citation_item,
};
use crate::detect::{CitationKind, classify_instr, extract_zotero_json_slice};
use crate::validate::validate_citations;
use crate::zotero_db::{normalize_doi_value, parse_zotero_extra};

/// Offline citation preview formatting mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewCiteStyle {
    NatureNumeric,
    AuthorYear,
    Gbt7714Numeric,
    Gbt7714AuthorYear,
    IeeeNumeric,
    Apa7,
}

/// Surname casing convention for GB/T 7714 bibliography author names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorCase {
    /// ALL-CAPS surnames (`ZHAO C Y`, default GB/T 7714-2015 convention).
    #[default]
    Upper,
    /// Title-case surnames (`Zhao C Y`, `Ouyang X Y`, `Smith-Jones A B`).
    Title,
}

/// Options controlling `sync_zotero_citation_previews_with_options` and
/// `sync_zotero_citation_previews_in_parts_with_options`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPreviewOptions {
    #[serde(default)]
    pub with_bib: bool,
    #[serde(default)]
    pub bilingual: bool,
    #[serde(default)]
    pub author_case: AuthorCase,
}

/// A single citation field updated during `sync_zotero_citation_previews`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPreviewItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    pub field_index: usize,
    pub citation_id: Option<String>,
    pub before: String,
    pub after: String,
}

/// Summary returned by `sync_zotero_citation_previews`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPreviewReport {
    pub style: PreviewCiteStyle,
    pub fields_scanned: usize,
    pub fields_updated: usize,
    pub unique_references: usize,
    #[serde(default)]
    pub bib_entries_updated: usize,
    pub changes: Vec<SyncPreviewItem>,
}

/// Summary returned by `mutate_zotero_citation_items`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutateCitationResult {
    pub field_index: usize,
    pub citation_id: Option<String>,
    pub item_keys: Vec<String>,
    pub display_text: String,
    pub updated_doc_xml: String,
}

/// Options controlling `merge_zotero_citation_fields` and `merge_zotero_citation_fields_in_parts`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CiteMergeOptions {
    #[serde(default)]
    pub field_ids: Vec<String>,
    #[serde(default)]
    pub adjacent: bool,
    #[serde(default)]
    pub style_mode: Option<PreviewCiteStyle>,
}

/// Summary of one merged citation group (target field + absorbed sibling fields).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CiteMergedGroup {
    pub part: String,
    pub para_idx: Option<usize>,
    pub target_field_index: usize,
    pub target_citation_id: Option<String>,
    pub absorbed_field_indices: Vec<usize>,
    pub absorbed_citation_ids: Vec<String>,
    pub item_count_before: usize,
    pub item_count_after: usize,
    pub duplicates_removed: usize,
    pub display_text: String,
}

/// Report returned by `merge_zotero_citation_fields` and `merge_zotero_citation_fields_in_parts`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CiteMergeReport {
    pub style: Option<PreviewCiteStyle>,
    pub groups_merged: usize,
    pub fields_absorbed: usize,
    pub duplicates_removed: usize,
    pub groups: Vec<CiteMergedGroup>,
    pub warnings: Vec<String>,
}

/// Warning emitted when Track Changes (`<w:ins>`/`<w:del>`) wraps or overlaps
/// a live Zotero citation/bibliography field.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoteroTrackChangeHazard {
    pub field_index: usize,
    pub para_idx: Option<usize>,
    pub citation_id: Option<String>,
    pub reason: String,
    pub snippet: String,
}

/// Detects live Zotero fields (`ADDIN ZOTERO_ITEM` / `ADDIN ZOTERO_BIBL`) wrapped
/// inside or touched by Track Changes (`<w:ins>` / `<w:del>`), which risks field
/// corruption on Zotero Refresh in Microsoft Word.
pub fn detect_zotero_track_changes_hazards(
    doc_xml: &str,
    index: &DocumentIndex,
) -> Vec<ZoteroTrackChangeHazard> {
    let mut hazards = Vec::new();
    for field in &index.fields {
        let kind = classify_instr(&field.instr_text);
        if !matches!(kind, CitationKind::ZoteroItem | CitationKind::ZoteroBibl) {
            continue;
        }
        let citation_id = if kind == CitationKind::ZoteroItem {
            extract_zotero_json_slice(&field.instr_text)
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|v| {
                    v.get("citationID")
                        .and_then(|c| c.as_str())
                        .map(|s| s.to_string())
                })
        } else {
            None
        };

        let slice = field.full_span.slice(doc_xml);
        let touches_internal_rev = contains_revision_tag(slice);
        if field.in_revision || touches_internal_rev {
            let reason = if field.in_revision && touches_internal_rev {
                "Zotero field is wrapped inside and also overlaps <w:ins>/<w:del> revision markup"
            } else if field.in_revision {
                "Zotero field starts or resides inside <w:ins>/<w:del> revision markup"
            } else {
                "Track Changes (<w:ins>/<w:del>) overlaps inside Zotero field boundaries"
            };
            hazards.push(ZoteroTrackChangeHazard {
                field_index: field.index,
                para_idx: field.para_idx,
                citation_id,
                reason: reason.to_string(),
                snippet: field.display_text.chars().take(80).collect(),
            });
        }
    }
    hazards
}

pub(crate) fn contains_revision_tag(xml_fragment: &str) -> bool {
    let mut reader = Reader::from_str(xml_fragment);
    loop {
        match reader.read_event() {
            Ok(Event::Start(ref e)) | Ok(Event::Empty(ref e)) => {
                if matches!(e.name().as_ref(), "w:ins" | "w:del") {
                    return true;
                }
            }
            Ok(Event::End(ref e)) => {
                if matches!(e.name().as_ref(), "w:ins" | "w:del") {
                    return true;
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    false
}

/// Appends or removes cited entries inside an existing `ADDIN ZOTERO_ITEM CSL_CITATION`
/// field (addressed by `field_index` string or `citationID`), updating chunked
/// `<w:instrText>` and the visible display run via `PatchSet`.
pub fn mutate_zotero_citation_items(
    doc_xml: &str,
    field_index_or_cid: &str,
    append_entries: &[BibEntry],
    remove_keys: &[String],
    style: &RunStyle,
) -> Result<MutateCitationResult, CiteError> {
    let append_items: Vec<ResolvedCitationItem> = append_entries
        .iter()
        .map(|e| ResolvedCitationItem {
            entry: e.clone(),
            spec: CitationItemSpec {
                key: e.key.clone(),
                ..Default::default()
            },
        })
        .collect();
    mutate_zotero_citation_items_with_specs(
        doc_xml,
        field_index_or_cid,
        &append_items,
        remove_keys,
        &[],
        style,
    )
}

/// Appends, removes, or updates per-item CSL attributes (`locator`, `label`, `prefix`, `suffix`,
/// `suppress-author`) inside an existing `ADDIN ZOTERO_ITEM CSL_CITATION` field while preserving
/// existing attributes on untouched entries.
pub fn mutate_zotero_citation_items_with_specs(
    doc_xml: &str,
    field_index_or_cid: &str,
    append_items: &[ResolvedCitationItem],
    remove_keys: &[String],
    update_specs: &[CitationItemSpec],
    style: &RunStyle,
) -> Result<MutateCitationResult, CiteError> {
    let index = DocumentIndex::parse(doc_xml)?;
    let target_num = field_index_or_cid.trim().parse::<usize>().ok();

    let mut target_field = None;
    for field in &index.fields {
        if classify_instr(&field.instr_text) != CitationKind::ZoteroItem {
            continue;
        }
        if target_num == Some(field.index) {
            target_field = Some(field);
            break;
        }
        if let Some(json_str) = extract_zotero_json_slice(&field.instr_text) {
            if let Ok(val) = serde_json::from_str::<Value>(json_str) {
                if val.get("citationID").and_then(|v| v.as_str()) == Some(field_index_or_cid) {
                    target_field = Some(field);
                    break;
                }
            }
        }
    }

    let field = target_field.ok_or_else(|| {
        CiteError::BibParse(format!(
            "Zotero citation field '{field_index_or_cid}' not found"
        ))
    })?;
    if !field.balanced {
        return Err(CiteError::UnbalancedField(field.index));
    }
    if field.in_revision || contains_revision_tag(field.full_span.slice(doc_xml)) {
        return Err(CiteError::BibParse(format!(
            "Zotero citation field {} overlaps Track Changes (<w:ins>/<w:del>); resolve or unwrap Track Changes before mutating",
            field.index
        )));
    }

    let json_str = extract_zotero_json_slice(&field.instr_text).ok_or_else(|| {
        CiteError::BibParse(format!(
            "Zotero field {} missing CSL_CITATION JSON payload",
            field.index
        ))
    })?;
    let mut payload: Value = serde_json::from_str(json_str)?;

    let mut items = payload
        .get("citationItems")
        .and_then(|v| v.as_array())
        .cloned()
        .ok_or_else(|| {
            CiteError::BibParse(format!(
                "Zotero field {} missing 'citationItems' array",
                field.index
            ))
        })?;

    if !remove_keys.is_empty() {
        items.retain(|item| !citation_item_matches_any_key(item, remove_keys));
    }

    for resolved in append_items {
        if let Some(existing) = items
            .iter_mut()
            .find(|item| citation_item_matches_entry(item, &resolved.entry))
        {
            if spec_has_any_attr(&resolved.spec) {
                apply_spec_to_citation_item(existing, &resolved.spec);
            }
        } else {
            items.push(resolved_item_to_citation_item(resolved, items.len() + 1));
        }
    }

    for spec in update_specs {
        if spec.key.trim().is_empty() {
            if items.len() == 1 {
                apply_spec_to_citation_item(&mut items[0], spec);
            } else {
                return Err(CiteError::BibParse(
                    "specify item key in --update-attrs or --append-keys when updating a multi-item citation field".into(),
                ));
            }
        } else {
            let key_list = [spec.key.trim().to_string()];
            let mut matched_any = false;
            for item in &mut items {
                if citation_item_matches_any_key(item, &key_list) {
                    apply_spec_to_citation_item(item, spec);
                    matched_any = true;
                }
            }
            if !matched_any {
                return Err(CiteError::ItemKeyNotFound(spec.key.clone()));
            }
        }
    }

    if items.is_empty() {
        return Err(CiteError::EmptyEntries);
    }

    let is_superscript = payload
        .get("properties")
        .and_then(|p| p.get("formattedCitation"))
        .and_then(|v| v.as_str())
        .is_some_and(|s| s.contains(r"\super"))
        || field
            .full_span
            .slice(doc_xml)
            .contains(r#"w:val="superscript""#);

    if let Some(obj) = payload.as_object_mut() {
        obj.insert("citationItems".to_string(), Value::Array(items.clone()));
    }

    let display_text = if is_superscript {
        let mut ref_order = HashMap::new();
        let mut next_num = 1usize;
        for f in &index.fields {
            if classify_instr(&f.instr_text) != CitationKind::ZoteroItem {
                continue;
            }
            if f.index == field.index {
                for item in &items {
                    let key = canonical_item_key(item);
                    ref_order.entry(key).or_insert_with(|| {
                        let n = next_num;
                        next_num += 1;
                        n
                    });
                }
            } else if let Some(js) = extract_zotero_json_slice(&f.instr_text) {
                if let Ok(v) = serde_json::from_str::<Value>(js) {
                    if let Some(arr) = v.get("citationItems").and_then(|x| x.as_array()) {
                        for item in arr {
                            let key = canonical_item_key(item);
                            ref_order.entry(key).or_insert_with(|| {
                                let n = next_num;
                                next_num += 1;
                                n
                            });
                        }
                    }
                }
            }
        }
        let nums: BTreeSet<usize> = items
            .iter()
            .filter_map(|item| ref_order.get(&canonical_item_key(item)).copied())
            .collect();
        format_nature_numbers(&nums)
    } else {
        format_author_year_items(&items)
    };

    update_payload_properties(&mut payload, &display_text, is_superscript);

    let rebuilt = build_field_xml_from_payload(&payload, &display_text, is_superscript, style)?;
    let mut patches = PatchSet::new();
    patches.replace(field.full_span, rebuilt);
    let updated_doc_xml = patches.apply(doc_xml)?;
    verify_well_formed_xml(&updated_doc_xml)?;

    let citation_id = payload
        .get("citationID")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let item_keys = extract_item_keys(&items);

    Ok(MutateCitationResult {
        field_index: field.index,
        citation_id,
        item_keys,
        display_text,
        updated_doc_xml,
    })
}

fn copy_missing_item_attrs(target: &mut Value, source: &Value) {
    let (Some(t_obj), Some(s_obj)) = (target.as_object_mut(), source.as_object()) else {
        return;
    };
    for key in ["locator", "label", "prefix", "suffix", "suppress-author"] {
        if !t_obj.contains_key(key) {
            if let Some(val) = s_obj.get(key) {
                t_obj.insert(key.to_string(), val.clone());
            }
        }
    }
}

fn citation_item_dedup_keys(item: &Value) -> Vec<String> {
    let mut keys = Vec::new();
    if let Some(uris) = item.get("uris").and_then(|v| v.as_array()) {
        for u in uris.iter().filter_map(|v| v.as_str()).map(str::trim) {
            if !u.is_empty() {
                keys.push(format!("uri:{u}"));
            }
        }
    }
    if let Some(id_val) = item.get("id") {
        let s = match id_val {
            Value::String(st) => st.trim().to_string(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        if !s.is_empty() {
            keys.push(format!("item_id:{s}"));
        }
    }
    if let Some(item_data) = item.get("itemData") {
        if let Some(id_val) = item_data.get("id") {
            let s = match id_val {
                Value::String(st) => st.trim().to_string(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            };
            if !s.is_empty() {
                keys.push(format!("item_id:{s}"));
            }
        }
        if let Some(ck) = item_data
            .get("citation-key")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            keys.push(format!("ck:{ck}"));
        }
        if let Some(raw_doi) = item_data.get("DOI").and_then(|v| v.as_str()) {
            let norm = normalize_doi_value(raw_doi);
            if !norm.is_empty() {
                keys.push(format!("doi:{norm}"));
            }
        }
    }
    if keys.is_empty() {
        keys.push(format!("fallback:{}", canonical_item_key(item)));
    }
    keys
}

fn deduplicate_merged_citation_items(all_items: Vec<Value>) -> (Vec<Value>, usize) {
    let mut merged: Vec<Value> = Vec::new();
    let mut key_to_idx: HashMap<String, usize> = HashMap::new();
    let mut duplicates_removed = 0usize;

    for item in all_items {
        let keys = citation_item_dedup_keys(&item);
        if let Some(&existing_idx) = keys.iter().find_map(|k| key_to_idx.get(k)) {
            duplicates_removed += 1;
            copy_missing_item_attrs(&mut merged[existing_idx], &item);
            for k in keys {
                key_to_idx.entry(k).or_insert(existing_idx);
            }
        } else {
            let idx = merged.len();
            merged.push(item);
            for k in keys {
                key_to_idx.entry(k).or_insert(idx);
            }
        }
    }

    (merged, duplicates_removed)
}

fn is_mergeable_separator_gap(gap_xml: &str) -> bool {
    if gap_xml.is_empty() {
        return true;
    }
    let mut reader = Reader::from_str(gap_xml);
    reader.config_mut().trim_text(false);
    let mut depth = 0isize;
    let mut in_r = false;
    let mut rpr_depth = 0usize;
    let mut in_wt = false;
    let mut gap_text = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                depth += 1;
                let name = e.name();
                if rpr_depth > 0 {
                    rpr_depth += 1;
                } else {
                    match name.as_ref() {
                        "w:r" if depth == 1 && !in_r => in_r = true,
                        "w:rPr" if in_r && depth == 2 => rpr_depth = 1,
                        "w:t" if in_r && depth == 2 => in_wt = true,
                        _ => return false,
                    }
                }
            }
            Ok(Event::Empty(ref e)) => {
                let name = e.name();
                if rpr_depth > 0 {
                    // Any formatting tag inside <w:rPr> is benign.
                } else {
                    match name.as_ref() {
                        "w:r" | "w:proofErr" if depth == 0 => {}
                        "w:rPr" | "w:t" if in_r && depth == 1 => {}
                        _ => return false,
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
                if rpr_depth > 0 {
                    rpr_depth -= 1;
                } else if e.name().as_ref() == "w:t" {
                    in_wt = false;
                } else if e.name().as_ref() == "w:r" && depth == 0 {
                    in_r = false;
                }
            }
            Ok(Event::Text(ref e)) => {
                let unescaped = e.xml10_content();
                if in_wt {
                    gap_text.push_str(&unescaped);
                } else if !unescaped.trim().is_empty() {
                    return false;
                }
            }
            Ok(Event::GeneralRef(ref e)) => {
                let Ok(unescaped) = wordx_span::decode_general_ref(e) else {
                    return false;
                };
                if in_wt {
                    gap_text.push_str(&unescaped);
                } else if !unescaped.trim().is_empty() {
                    return false;
                }
            }
            Ok(_) => {}
            Err(_) => return false,
        }
    }

    if depth != 0 {
        return false;
    }
    let trimmed = gap_text.trim();
    gap_text
        .chars()
        .all(|c| c == ' ' || matches!(c, ',' | ';' | '\u{2013}' | '-'))
        && (trimmed.is_empty() || matches!(trimmed, "," | ";" | "\u{2013}" | "-"))
}

struct MergeTargetField {
    field: wordx_span::FieldSpan,
    payload: Value,
    items: Vec<Value>,
    citation_id: Option<String>,
}

fn parse_zotero_merge_field(
    xml: &str,
    field: &wordx_span::FieldSpan,
) -> Result<MergeTargetField, CiteError> {
    if !field.balanced {
        return Err(CiteError::UnbalancedField(field.index));
    }
    let json_str = extract_zotero_json_slice(&field.instr_text).ok_or_else(|| {
        CiteError::BibParse(format!(
            "Zotero field {} missing CSL_CITATION JSON payload",
            field.index
        ))
    })?;
    let payload: Value = serde_json::from_str(json_str)?;
    let items = payload
        .get("citationItems")
        .and_then(|v| v.as_array())
        .cloned()
        .ok_or_else(|| {
            CiteError::BibParse(format!(
                "Zotero field {} missing 'citationItems' array",
                field.index
            ))
        })?;
    let citation_id = payload
        .get("citationID")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let _ = xml;
    Ok(MergeTargetField {
        field: field.clone(),
        payload,
        items,
        citation_id,
    })
}

fn field_matches_selector(field: &MergeTargetField, raw: &str) -> bool {
    let trimmed = raw.trim();
    if let Ok(idx) = trimmed.parse::<usize>() {
        if idx == field.field.index {
            return true;
        }
    }
    field.citation_id.as_deref() == Some(trimmed)
}

/// Merges adjacent or explicitly specified Zotero `ADDIN ZOTERO_ITEM CSL_CITATION` fields
/// within a single `word/document.xml` string.
pub fn merge_zotero_citation_fields(
    doc_xml: &str,
    opts: &CiteMergeOptions,
) -> Result<(String, CiteMergeReport), CiteError> {
    let (mut updated_parts, report) =
        merge_zotero_citation_fields_in_parts(&[("word/document.xml", doc_xml)], opts)?;
    let updated_doc = updated_parts
        .pop()
        .map(|(_, xml)| xml)
        .unwrap_or_else(|| doc_xml.to_string());
    Ok((updated_doc, report))
}

/// Merges adjacent or explicitly specified Zotero `ADDIN ZOTERO_ITEM CSL_CITATION` fields
/// across multiple OOXML parts (`word/document.xml`, `word/footnotes.xml`, `word/endnotes.xml`),
/// deduplicating identical works, preserving per-item CSL attributes, removing trivial
/// separator runs, and refreshing previews/properties via `sync_zotero_citation_previews_in_parts_with_opts`.
pub fn merge_zotero_citation_fields_in_parts(
    parts: &[(&str, &str)],
    opts: &CiteMergeOptions,
) -> Result<(Vec<(String, String)>, CiteMergeReport), CiteError> {
    let cleaned_ids: Vec<String> = opts
        .field_ids
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    if cleaned_ids.is_empty() && !opts.adjacent {
        return Err(CiteError::BibParse(
            "specify either field_ids or adjacent=true for citation merge".to_string(),
        ));
    }
    if !cleaned_ids.is_empty() && opts.adjacent {
        return Err(CiteError::BibParse(
            "specify either field_ids or adjacent=true, not both".to_string(),
        ));
    }

    let style_mode = opts.style_mode.unwrap_or(PreviewCiteStyle::NatureNumeric);

    struct ParsedPart {
        name: String,
        xml: String,
        index: DocumentIndex,
        zotero_fields: Vec<MergeTargetField>,
    }

    let mut parsed_parts: Vec<ParsedPart> = Vec::with_capacity(parts.len());
    for &(name, xml) in parts {
        let index = DocumentIndex::parse(xml)?;
        let mut zotero_fields = Vec::new();
        for f in &index.fields {
            if classify_instr(&f.instr_text) == CitationKind::ZoteroItem {
                zotero_fields.push(parse_zotero_merge_field(xml, f)?);
            }
        }
        parsed_parts.push(ParsedPart {
            name: name.to_string(),
            xml: xml.to_string(),
            index,
            zotero_fields,
        });
    }

    // Collect merge groups per part: Vec<Vec<usize>> where usize is index into parsed_parts[part_idx].zotero_fields
    let mut part_groups: Vec<Vec<Vec<usize>>> = vec![Vec::new(); parsed_parts.len()];
    let mut warnings: Vec<String> = Vec::new();

    if !cleaned_ids.is_empty() {
        if cleaned_ids.len() < 2 {
            return Err(CiteError::BibParse(
                "at least 2 citation field IDs or indices are required to merge".to_string(),
            ));
        }

        // Prefer a single part where all selectors resolve.
        let mut chosen_part: Option<(usize, Vec<usize>)> = None;
        for (p_idx, part) in parsed_parts.iter().enumerate() {
            let mut matched = Vec::with_capacity(cleaned_ids.len());
            let mut all_ok = true;
            for sel in &cleaned_ids {
                if let Some(pos) = part
                    .zotero_fields
                    .iter()
                    .position(|zf| field_matches_selector(zf, sel))
                {
                    matched.push(pos);
                } else {
                    all_ok = false;
                    break;
                }
            }
            if all_ok {
                chosen_part = Some((p_idx, matched));
                break;
            }
        }

        let (part_idx, raw_positions) = match chosen_part {
            Some(found) => found,
            None => {
                // Produce a clear diagnostic explaining why resolution failed.
                let mut found_parts: BTreeSet<usize> = BTreeSet::new();
                for sel in &cleaned_ids {
                    let mut hit_zotero_part = None;
                    let mut hit_non_zotero = false;
                    for (p_idx, part) in parsed_parts.iter().enumerate() {
                        if let Some(_) = part
                            .zotero_fields
                            .iter()
                            .position(|zf| field_matches_selector(zf, sel))
                        {
                            hit_zotero_part = Some(p_idx);
                            break;
                        }
                        if let Ok(num) = sel.parse::<usize>() {
                            if part.index.fields.iter().any(|f| {
                                f.index == num
                                    && classify_instr(&f.instr_text) != CitationKind::ZoteroItem
                            }) {
                                hit_non_zotero = true;
                            }
                        }
                    }
                    if let Some(p_idx) = hit_zotero_part {
                        found_parts.insert(p_idx);
                    } else if hit_non_zotero {
                        return Err(CiteError::BibParse(format!(
                            "field '{sel}' is not a live Zotero CSL citation field"
                        )));
                    } else {
                        return Err(CiteError::BibParse(format!(
                            "Zotero citation field '{sel}' not found"
                        )));
                    }
                }
                if found_parts.len() > 1 {
                    return Err(CiteError::BibParse(
                        "citation fields to merge span multiple document parts and must share a single paragraph".to_string(),
                    ));
                }
                return Err(CiteError::BibParse(
                    "unable to resolve all specified citation fields in the same part".to_string(),
                ));
            }
        };

        let part = &parsed_parts[part_idx];
        let mut unique_positions: Vec<usize> = raw_positions
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if unique_positions.len() < 2 {
            return Err(CiteError::BibParse(
                "specify at least 2 distinct Zotero citation fields to merge".to_string(),
            ));
        }

        // Validate same single paragraph & sort in document byte order.
        unique_positions.sort_by_key(|&pos| part.zotero_fields[pos].field.full_span.start);
        let first_para = part.zotero_fields[unique_positions[0]].field.para_idx;
        if first_para.is_none() {
            return Err(CiteError::BibParse(
                "citation fields to merge must reside inside a paragraph".to_string(),
            ));
        }
        for &pos in &unique_positions {
            let f = &part.zotero_fields[pos].field;
            if f.para_idx != first_para || f.end_para_idx != first_para {
                return Err(CiteError::BibParse(
                    "citation fields to merge must belong to the same paragraph".to_string(),
                ));
            }
        }

        // Reject if any field in the selection has Track Changes conflict with an unselected sibling or encloses different revision depth.
        for pair in unique_positions.windows(2) {
            let prev = &part.zotero_fields[pair[0]].field;
            let next = &part.zotero_fields[pair[1]].field;
            let gap_xml = &part.xml[prev.full_span.end..next.full_span.start];
            if !is_mergeable_separator_gap(gap_xml) {
                warnings.push(format!(
                    "non-separator text between fields {} and {} in {} was preserved",
                    prev.index, next.index, part.name
                ));
            }
        }
        part_groups[part_idx].push(unique_positions);
    } else {
        // Adjacent scan across all parts, grouped by paragraph in document order.
        for (p_idx, part) in parsed_parts.iter().enumerate() {
            let mut by_para: std::collections::BTreeMap<usize, Vec<usize>> =
                std::collections::BTreeMap::new();
            for (zf_idx, zf) in part.zotero_fields.iter().enumerate() {
                if let (Some(p), Some(ep)) = (zf.field.para_idx, zf.field.end_para_idx) {
                    if p == ep && !zf.field.in_revision {
                        by_para.entry(p).or_default().push(zf_idx);
                    }
                }
            }
            for (_para, mut indices) in by_para {
                indices.sort_by_key(|&i| part.zotero_fields[i].field.full_span.start);
                let mut i = 0usize;
                while i < indices.len() {
                    let mut run = vec![indices[i]];
                    let mut j = i + 1;
                    while j < indices.len() {
                        let prev_f = &part.zotero_fields[*run.last().unwrap()].field;
                        let next_f = &part.zotero_fields[indices[j]].field;
                        // Ensure no non-Zotero field sits between prev_f and next_f.
                        let interleaved_other_field = part.index.fields.iter().any(|f| {
                            f.full_span.start >= prev_f.full_span.end
                                && f.full_span.end <= next_f.full_span.start
                        });
                        if interleaved_other_field {
                            break;
                        }
                        let gap_xml = &part.xml[prev_f.full_span.end..next_f.full_span.start];
                        if is_mergeable_separator_gap(gap_xml) {
                            run.push(indices[j]);
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    if run.len() >= 2 {
                        part_groups[p_idx].push(run);
                    }
                    i = j;
                }
            }
        }
    }

    let total_groups: usize = part_groups.iter().map(Vec::len).sum();
    if total_groups == 0 {
        return Ok((
            Vec::new(),
            CiteMergeReport {
                style: Some(style_mode),
                groups_merged: 0,
                fields_absorbed: 0,
                duplicates_removed: 0,
                groups: Vec::new(),
                warnings,
            },
        ));
    }

    struct PendingGroupMeta {
        part_name: String,
        para_idx: Option<usize>,
        target_field_index: usize,
        target_citation_id: Option<String>,
        absorbed_field_indices: Vec<usize>,
        absorbed_citation_ids: Vec<String>,
        item_count_before: usize,
        item_count_after: usize,
        duplicates_removed: usize,
    }

    let mut pending_meta: Vec<PendingGroupMeta> = Vec::new();
    let mut patched_parts: HashMap<String, String> = HashMap::new();
    let mut total_absorbed = 0usize;
    let mut total_dups = 0usize;

    for (p_idx, groups) in part_groups.iter().enumerate() {
        if groups.is_empty() {
            continue;
        }
        let part = &parsed_parts[p_idx];
        let mut patches = PatchSet::new();

        for group in groups {
            let first = &part.zotero_fields[group[0]];
            let mut combined_items = Vec::new();
            for &pos in group {
                combined_items.extend(part.zotero_fields[pos].items.iter().cloned());
            }
            let item_count_before = combined_items.len();
            let (deduped_items, dups_removed) = deduplicate_merged_citation_items(combined_items);
            let item_count_after = deduped_items.len();

            let mut new_payload = first.payload.clone();
            if let Some(obj) = new_payload.as_object_mut() {
                obj.entry("schema".to_string()).or_insert_with(|| {
                    json!("https://github.com/citation-style-language/schema/raw/master/csl-citation.json")
                });
                obj.insert("citationItems".to_string(), Value::Array(deduped_items));
            }

            let is_superscript = matches!(
                style_mode,
                PreviewCiteStyle::NatureNumeric | PreviewCiteStyle::Gbt7714Numeric
            ) || new_payload
                .get("properties")
                .and_then(|p| p.get("formattedCitation"))
                .and_then(|v| v.as_str())
                .is_some_and(|s| s.contains(r"\super"))
                || first
                    .field
                    .full_span
                    .slice(&part.xml)
                    .contains(r#"w:val="superscript""#);

            update_payload_properties(&mut new_payload, &first.field.display_text, is_superscript);
            let run_style = extract_field_run_style(first.field.full_span.slice(&part.xml));
            let rebuilt = build_field_xml_from_payload(
                &new_payload,
                &first.field.display_text,
                is_superscript,
                &run_style,
            )?;
            patches.replace(first.field.full_span, rebuilt);

            let mut absorbed_field_indices = Vec::new();
            let mut absorbed_citation_ids = Vec::new();
            for pair in group.windows(2) {
                let prev = &part.zotero_fields[pair[0]];
                let next = &part.zotero_fields[pair[1]];
                absorbed_field_indices.push(next.field.index);
                if let Some(ref cid) = next.citation_id {
                    absorbed_citation_ids.push(cid.clone());
                }
                let gap_xml = &part.xml[prev.field.full_span.end..next.field.full_span.start];
                let del_start = if is_mergeable_separator_gap(gap_xml) {
                    prev.field.full_span.end
                } else {
                    next.field.full_span.start
                };
                patches.delete(ByteSpan {
                    start: del_start,
                    end: next.field.full_span.end,
                });
            }

            total_absorbed += absorbed_field_indices.len();
            total_dups += dups_removed;
            pending_meta.push(PendingGroupMeta {
                part_name: part.name.clone(),
                para_idx: first.field.para_idx,
                target_field_index: first.field.index,
                target_citation_id: first.citation_id.clone(),
                absorbed_field_indices,
                absorbed_citation_ids,
                item_count_before,
                item_count_after,
                duplicates_removed: dups_removed,
            });
        }

        let patched_xml = patches.apply(&part.xml)?;
        verify_well_formed_xml(&patched_xml)?;
        patched_parts.insert(part.name.clone(), patched_xml);
    }

    // Recompute display text and properties across all parts using the chosen style_mode.
    let combined_refs: Vec<(&str, &str)> = parsed_parts
        .iter()
        .map(|p| {
            let xml_ref = patched_parts
                .get(&p.name)
                .map(String::as_str)
                .unwrap_or(p.xml.as_str());
            (p.name.as_str(), xml_ref)
        })
        .collect();
    let (synced_updates, _sync_rep) =
        sync_zotero_citation_previews_in_parts_with_opts(&combined_refs, style_mode, false)?;
    for (part_name, updated_xml) in synced_updates {
        patched_parts.insert(part_name, updated_xml);
    }

    // Validate all modified parts and resolve post-sync field_index / display_text.
    let mut final_indices: HashMap<String, DocumentIndex> = HashMap::new();
    let mut updated_parts = Vec::new();
    for p in &parsed_parts {
        if let Some(final_xml) = patched_parts.get(&p.name) {
            verify_well_formed_xml(final_xml)?;
            let idx = DocumentIndex::parse(final_xml)?;
            let val = validate_citations(final_xml, &idx);
            if !val.is_ok() {
                return Err(CiteError::BibParse(format!(
                    "post-merge citation validation failed in {}: {}",
                    p.name, val.errors[0].message
                )));
            }
            final_indices.insert(p.name.clone(), idx);
            updated_parts.push((p.name.clone(), final_xml.clone()));
        }
    }

    let groups_out: Vec<CiteMergedGroup> = pending_meta
        .into_iter()
        .map(|m| {
            let display_text = final_indices
                .get(&m.part_name)
                .and_then(|idx| {
                    idx.fields.iter().find(|f| {
                        if let Some(ref target_cid) = m.target_citation_id {
                            extract_zotero_json_slice(&f.instr_text)
                                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                                .and_then(|v| {
                                    v.get("citationID")
                                        .and_then(|c| c.as_str())
                                        .map(|s| s == target_cid)
                                })
                                .unwrap_or(false)
                        } else {
                            f.index == m.target_field_index
                        }
                    })
                })
                .map(|f| f.display_text.clone())
                .unwrap_or_default();

            CiteMergedGroup {
                part: m.part_name,
                para_idx: m.para_idx,
                target_field_index: m.target_field_index,
                target_citation_id: m.target_citation_id,
                absorbed_field_indices: m.absorbed_field_indices,
                absorbed_citation_ids: m.absorbed_citation_ids,
                item_count_before: m.item_count_before,
                item_count_after: m.item_count_after,
                duplicates_removed: m.duplicates_removed,
                display_text,
            }
        })
        .collect();

    let groups_merged = groups_out.len();
    Ok((
        updated_parts,
        CiteMergeReport {
            style: Some(style_mode),
            groups_merged,
            fields_absorbed: total_absorbed,
            duplicates_removed: total_dups,
            groups: groups_out,
            warnings,
        },
    ))
}

/// Scans every `ADDIN ZOTERO_ITEM` field in document order and updates its visible
/// display run and JSON `plainCitation`/`formattedCitation` offline via `PatchSet`.
pub fn sync_zotero_citation_previews(
    doc_xml: &str,
    style_mode: PreviewCiteStyle,
) -> Result<(String, SyncPreviewReport), CiteError> {
    sync_zotero_citation_previews_with_opts(doc_xml, style_mode, false)
}

/// Same as `sync_zotero_citation_previews`, with optional `ADDIN ZOTERO_BIBL` preview refresh.
pub fn sync_zotero_citation_previews_with_opts(
    doc_xml: &str,
    style_mode: PreviewCiteStyle,
    with_bib: bool,
) -> Result<(String, SyncPreviewReport), CiteError> {
    sync_zotero_citation_previews_with_options(
        doc_xml,
        style_mode,
        SyncPreviewOptions {
            with_bib,
            bilingual: false,
            author_case: AuthorCase::default(),
        },
    )
}

/// Recomputes `ZOTERO_ITEM` (and optionally `ADDIN ZOTERO_BIBL`) previews with full options
/// including bilingual GB/T 7714 translation rendering.
pub fn sync_zotero_citation_previews_with_options(
    doc_xml: &str,
    style_mode: PreviewCiteStyle,
    opts: SyncPreviewOptions,
) -> Result<(String, SyncPreviewReport), CiteError> {
    let (mut updated_parts, mut report) = sync_zotero_citation_previews_in_parts_with_options(
        &[("word/document.xml", doc_xml)],
        style_mode,
        opts,
    )?;
    for c in &mut report.changes {
        c.part = None;
    }
    let updated_doc = updated_parts
        .pop()
        .map(|(_, xml)| xml)
        .unwrap_or_else(|| doc_xml.to_string());
    Ok((updated_doc, report))
}

/// Recomputes `ZOTERO_ITEM CSL_CITATION` display previews consistently across
/// multiple OOXML parts (`word/document.xml`, `word/footnotes.xml`, `word/endnotes.xml`).
/// Returns modified `(part_name, updated_xml)` pairs along with the unified report.
pub fn sync_zotero_citation_previews_in_parts(
    parts: &[(&str, &str)],
    style_mode: PreviewCiteStyle,
) -> Result<(Vec<(String, String)>, SyncPreviewReport), CiteError> {
    sync_zotero_citation_previews_in_parts_with_opts(parts, style_mode, false)
}

struct UniqueRef {
    key: String,
    item: Value,
    first_num: usize,
}

/// Recomputes `ZOTERO_ITEM CSL_CITATION` display previews (and optionally
/// `ADDIN ZOTERO_BIBL` bibliography display text when `with_bib` is true)
/// consistently across multiple OOXML parts.
pub fn sync_zotero_citation_previews_in_parts_with_opts(
    parts: &[(&str, &str)],
    style_mode: PreviewCiteStyle,
    with_bib: bool,
) -> Result<(Vec<(String, String)>, SyncPreviewReport), CiteError> {
    sync_zotero_citation_previews_in_parts_with_options(
        parts,
        style_mode,
        SyncPreviewOptions {
            with_bib,
            bilingual: false,
            author_case: AuthorCase::default(),
        },
    )
}

/// Multi-part version of `sync_zotero_citation_previews_with_options`.
pub fn sync_zotero_citation_previews_in_parts_with_options(
    parts: &[(&str, &str)],
    style_mode: PreviewCiteStyle,
    opts: SyncPreviewOptions,
) -> Result<(Vec<(String, String)>, SyncPreviewReport), CiteError> {
    let with_bib = opts.with_bib;
    let bilingual = opts.bilingual;
    let author_case = opts.author_case;
    struct ParsedPartField {
        part_idx: usize,
        field: wordx_span::FieldSpan,
        payload: Value,
        items: Vec<Value>,
    }
    struct ParsedBibField {
        part_idx: usize,
        field: wordx_span::FieldSpan,
    }

    let mut parsed_fields = Vec::new();
    let mut bib_fields = Vec::new();
    let mut part_para_spans: Vec<Vec<ByteSpan>> = Vec::with_capacity(parts.len());
    let mut ref_to_num: HashMap<String, usize> = HashMap::new();
    let mut unique_refs: Vec<UniqueRef> = Vec::new();
    let mut next_num = 1usize;

    for (part_idx, &(part_name, xml)) in parts.iter().enumerate() {
        if part_name == "word/styles.xml" {
            part_para_spans.push(Vec::new());
            continue;
        }
        let index = DocumentIndex::parse(xml)?;
        part_para_spans.push(index.paragraphs.iter().map(|p| p.span).collect());
        for field in index.fields {
            match classify_instr(&field.instr_text) {
                CitationKind::ZoteroItem => {
                    if !field.balanced {
                        return Err(CiteError::UnbalancedField(field.index));
                    }
                    let json_str =
                        extract_zotero_json_slice(&field.instr_text).ok_or_else(|| {
                            CiteError::BibParse(format!(
                                "Zotero field {} missing CSL_CITATION JSON payload",
                                field.index
                            ))
                        })?;
                    let payload: Value = serde_json::from_str(json_str)?;
                    let items = payload
                        .get("citationItems")
                        .and_then(|v| v.as_array())
                        .cloned()
                        .ok_or_else(|| {
                            CiteError::BibParse(format!(
                                "Zotero field {} missing 'citationItems' array",
                                field.index
                            ))
                        })?;

                    for item in &items {
                        let key = canonical_item_key(item);
                        if !ref_to_num.contains_key(&key) {
                            let num = next_num;
                            next_num += 1;
                            ref_to_num.insert(key.clone(), num);
                            unique_refs.push(UniqueRef {
                                key,
                                item: item.clone(),
                                first_num: num,
                            });
                        }
                    }

                    parsed_fields.push(ParsedPartField {
                        part_idx,
                        field,
                        payload,
                        items,
                    });
                }
                CitationKind::ZoteroBibl if with_bib => {
                    if field.balanced {
                        bib_fields.push(ParsedBibField { part_idx, field });
                    }
                }
                _ => {}
            }
        }
    }

    let disambig = build_year_disambiguation(&unique_refs, style_mode);
    let fields_scanned = parsed_fields.len();
    let unique_references = ref_to_num.len();
    let mut part_patches: Vec<PatchSet> = (0..parts.len()).map(|_| PatchSet::new()).collect();
    let mut changes = Vec::new();

    for mut pf in parsed_fields {
        let part_name = parts[pf.part_idx].0;
        let part_xml = parts[pf.part_idx].1;
        let (new_label, superscript) = match style_mode {
            PreviewCiteStyle::NatureNumeric
            | PreviewCiteStyle::Gbt7714Numeric
            | PreviewCiteStyle::IeeeNumeric => {
                format_numeric_items(&pf.items, style_mode, &ref_to_num)
            }
            PreviewCiteStyle::AuthorYear
            | PreviewCiteStyle::Gbt7714AuthorYear
            | PreviewCiteStyle::Apa7 => (
                format_author_year_items_with_style(&pf.items, style_mode, &disambig),
                false,
            ),
        };

        let expected_formatted = if superscript {
            format!(r"\super {new_label}\nosupersub{{}}")
        } else {
            new_label.clone()
        };

        let cur_plain = pf
            .payload
            .get("properties")
            .and_then(|p| p.get("plainCitation"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let cur_formatted = pf
            .payload
            .get("properties")
            .and_then(|p| p.get("formattedCitation"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let cur_has_super = pf
            .field
            .full_span
            .slice(part_xml)
            .contains(r#"w:val="superscript""#);

        let needs_update = pf.field.display_text != new_label
            || cur_plain != new_label
            || cur_formatted != expected_formatted
            || cur_has_super != superscript;

        if needs_update {
            let field_slice = pf.field.full_span.slice(part_xml);
            if pf.field.in_revision || contains_revision_tag(field_slice) {
                continue;
            }
            let citation_id = pf
                .payload
                .get("citationID")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let run_style = extract_field_run_style(field_slice);
            update_payload_properties(&mut pf.payload, &new_label, superscript);
            let rebuilt =
                build_field_xml_from_payload(&pf.payload, &new_label, superscript, &run_style)?;
            part_patches[pf.part_idx].replace(pf.field.full_span, rebuilt);
            changes.push(SyncPreviewItem {
                part: Some(part_name.to_string()),
                field_index: pf.field.index,
                citation_id,
                before: pf.field.display_text.clone(),
                after: new_label,
            });
        }
    }

    let mut bib_entries_updated = 0usize;
    let doc_has_grid = parts.iter().any(|(_, xml)| xml.contains("<w:docGrid"));
    if with_bib && !bib_fields.is_empty() {
        let bib_lines = format_bibliography_entries(
            &unique_refs,
            style_mode,
            &disambig,
            bilingual,
            author_case,
        );
        for bf in bib_fields {
            let part_xml = parts[bf.part_idx].1;
            let field_slice = bf.field.full_span.slice(part_xml);
            if bf.field.in_revision || contains_revision_tag(field_slice) {
                continue;
            }

            let is_simple = field_slice.trim_start().starts_with("<w:fldSimple")
                || bf.field.separate_run_span.is_some_and(|sep| {
                    sep == bf.field.begin_run_span || bf.field.begin_run_span.end > sep.start
                });

            let (sep_end, end_start, same_para, max_grid_end) = if is_simple {
                (0usize, 0usize, true, bf.field.full_span.start)
            } else {
                let (Some(sep), Some(end)) = (bf.field.separate_run_span, bf.field.end_run_span)
                else {
                    continue;
                };
                if sep.end > end.start {
                    continue;
                }
                (
                    sep.end,
                    end.start,
                    bf.field.para_idx == bf.field.end_para_idx,
                    sep.end,
                )
            };

            let part_has_grid = doc_has_grid || part_xml.contains("<w:docGrid");
            let run_style = extract_field_run_style(field_slice);
            let rpr = RunBuilder::from_style("", &run_style).build_rpr_xml();
            let multi_para = bib_lines.len() > 1;

            if part_has_grid {
                if let Some(p_idx) = bf.field.para_idx
                    && let Some(&para_span) = part_para_spans[bf.part_idx].get(p_idx)
                {
                    patch_para_snap_to_grid_zero(
                        part_xml,
                        para_span,
                        max_grid_end,
                        &mut part_patches[bf.part_idx],
                    );
                }
            }

            let mut para_ppr = if multi_para || !same_para {
                extract_bib_para_ppr_template(
                    part_xml,
                    &part_para_spans[bf.part_idx],
                    bf.field.para_idx,
                    sep_end,
                    end_start,
                )
            } else {
                String::new()
            };
            if (multi_para || !same_para) && part_has_grid {
                para_ppr = ensure_ppr_snap_to_grid_zero(&para_ppr);
            }

            let replacement_xml = if bib_lines.is_empty() {
                if same_para {
                    RunBuilder::from_style(" ", &run_style).build_xml()
                } else {
                    format!("</w:p><w:p>{para_ppr}")
                }
            } else {
                let runs: Vec<String> = bib_lines
                    .iter()
                    .map(|line| {
                        format!(
                            "<w:r>{rpr}<w:t xml:space=\"preserve\">{}</w:t></w:r>",
                            escape_xml_text(line)
                        )
                    })
                    .collect();
                if multi_para {
                    let joiner = format!("</w:p><w:p>{para_ppr}");
                    runs.join(&joiner)
                } else {
                    runs.into_iter().next().unwrap_or_default()
                }
            };

            if is_simple {
                let instr_escaped = escape_xml_text(&bf.field.instr_text);
                let expanded_field = format!(
                    "<w:r>{rpr}<w:fldChar w:fldCharType=\"begin\"/></w:r><w:r>{rpr}<w:instrText xml:space=\"preserve\">{instr_escaped}</w:instrText></w:r><w:r>{rpr}<w:fldChar w:fldCharType=\"separate\"/></w:r>{replacement_xml}<w:r>{rpr}<w:fldChar w:fldCharType=\"end\"/></w:r>"
                );
                part_patches[bf.part_idx].replace(bf.field.full_span, expanded_field);
                bib_entries_updated += bib_lines.len();
            } else if sep_end <= end_start && &part_xml[sep_end..end_start] != replacement_xml {
                part_patches[bf.part_idx].replace(
                    ByteSpan {
                        start: sep_end,
                        end: end_start,
                    },
                    replacement_xml,
                );
                bib_entries_updated += bib_lines.len();
            }
        }
    }

    let fields_updated = changes.len();
    let mut updated_parts = Vec::new();
    for (idx, patches) in part_patches.into_iter().enumerate() {
        let mut part_out: Option<String> = None;
        if !patches.is_empty() {
            let applied = patches.apply(parts[idx].1)?;
            verify_well_formed_xml(&applied)?;
            part_out = Some(applied);
        }
        if with_bib && doc_has_grid && parts[idx].0 == "word/styles.xml" {
            let cur_xml = part_out.as_deref().unwrap_or(parts[idx].1);
            if let Some(updated_styles) = patch_bibliography_style_snap_to_grid(cur_xml) {
                verify_well_formed_xml(&updated_styles)?;
                part_out = Some(updated_styles);
            }
        }
        if let Some(updated) = part_out {
            updated_parts.push((parts[idx].0.to_string(), updated));
        }
    }

    Ok((
        updated_parts,
        SyncPreviewReport {
            style: style_mode,
            fields_scanned,
            fields_updated,
            unique_references,
            bib_entries_updated,
            changes,
        },
    ))
}

fn spec_has_any_attr(spec: &CitationItemSpec) -> bool {
    spec.locator.is_some()
        || spec.label.is_some()
        || spec.prefix.is_some()
        || spec.suffix.is_some()
        || spec.suppress_author
}

fn apply_spec_to_citation_item(item: &mut Value, spec: &CitationItemSpec) {
    let Some(obj) = item.as_object_mut() else {
        return;
    };
    if let Some(ref loc) = spec.locator {
        let trimmed = loc.trim();
        if trimmed.is_empty() {
            obj.remove("locator");
        } else {
            obj.insert("locator".to_string(), json!(trimmed));
            if spec.label.is_none() {
                obj.entry("label".to_string())
                    .or_insert_with(|| json!("page"));
            }
        }
    }
    if let Some(ref lbl) = spec.label {
        let trimmed = lbl.trim();
        if trimmed.is_empty() {
            obj.remove("label");
        } else {
            obj.insert("label".to_string(), json!(trimmed));
        }
    }
    if let Some(ref pfx) = spec.prefix {
        if pfx.trim().is_empty() {
            obj.remove("prefix");
        } else {
            obj.insert("prefix".to_string(), json!(pfx));
        }
    }
    if let Some(ref sfx) = spec.suffix {
        if sfx.trim().is_empty() {
            obj.remove("suffix");
        } else {
            obj.insert("suffix".to_string(), json!(sfx));
        }
    }
    if spec.suppress_author {
        obj.insert("suppress-author".to_string(), json!(true));
    }
}

fn uri_or_id_matches_key(candidate: &str, keys: &[String]) -> bool {
    let slash_tail = candidate.rsplit('/').next().unwrap_or("");
    let colon_tail = candidate.rsplit(':').next().unwrap_or("");
    keys.iter().any(|k| {
        k == candidate
            || (!slash_tail.is_empty() && k == slash_tail)
            || (!colon_tail.is_empty() && k == colon_tail)
    })
}

fn citation_item_matches_any_key(item: &Value, keys: &[String]) -> bool {
    if let Some(uris) = item.get("uris").and_then(|v| v.as_array()) {
        for uri in uris {
            if let Some(u) = uri.as_str() {
                if uri_or_id_matches_key(u, keys) {
                    return true;
                }
            }
        }
    }
    if let Some(id_val) = item.get("id") {
        let id_str = match id_val {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => String::new(),
        };
        if !id_str.is_empty() && uri_or_id_matches_key(&id_str, keys) {
            return true;
        }
    }
    if let Some(ck) = item
        .get("itemData")
        .and_then(|d| d.get("citation-key"))
        .and_then(|v| v.as_str())
    {
        if !ck.is_empty() && keys.iter().any(|k| k == ck) {
            return true;
        }
    }
    false
}

fn citation_item_matches_entry(item: &Value, entry: &BibEntry) -> bool {
    let mut keys = Vec::new();
    if !entry.key.is_empty() {
        keys.push(entry.key.clone());
    }
    if !entry.uri.is_empty() {
        keys.push(entry.uri.clone());
    }
    citation_item_matches_any_key(item, &keys)
}

fn extract_item_keys(items: &[Value]) -> Vec<String> {
    let mut keys = Vec::new();
    for item in items {
        if let Some(uris) = item.get("uris").and_then(|v| v.as_array()) {
            for uri in uris {
                if let Some(u) = uri.as_str() {
                    if let Some(k) = u.rsplit('/').next() {
                        if !k.is_empty() && !keys.iter().any(|existing| existing == k) {
                            keys.push(k.to_string());
                        }
                    }
                }
            }
        }
    }
    keys
}

fn canonical_item_key(item: &Value) -> String {
    if let Some(uris) = item.get("uris").and_then(|v| v.as_array()) {
        if let Some(first_uri) = uris
            .iter()
            .find_map(|u| u.as_str())
            .filter(|s| !s.is_empty())
        {
            return first_uri.to_string();
        }
    }
    if let Some(id_val) = item.get("id") {
        match id_val {
            Value::String(s) if !s.is_empty() => return format!("id:{s}"),
            Value::Number(n) => return format!("id:{n}"),
            _ => {}
        }
    }
    let author = extract_author_label(item);
    let year = extract_year_label(item);
    format!("meta:{author}:{year}")
}

fn group_contiguous_runs(nums: &BTreeSet<usize>) -> Vec<(usize, usize)> {
    let ordered: Vec<usize> = nums.iter().copied().collect();
    let mut runs = Vec::new();
    let mut i = 0usize;
    while i < ordered.len() {
        let start = ordered[i];
        let mut end = start;
        while i + 1 < ordered.len() && ordered[i + 1] == end + 1 {
            i += 1;
            end = ordered[i];
        }
        runs.push((start, end));
        i += 1;
    }
    runs
}

fn format_nature_numbers(nums: &BTreeSet<usize>) -> String {
    if nums.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    for (start, end) in group_contiguous_runs(nums) {
        let span_len = end - start + 1;
        if span_len >= 3 {
            parts.push(format!("{start}\u{2013}{end}"));
        } else if span_len == 2 {
            parts.push(start.to_string());
            parts.push(end.to_string());
        } else {
            parts.push(start.to_string());
        }
    }
    parts.join(",")
}

fn format_ieee_numbers(nums: &BTreeSet<usize>) -> String {
    if nums.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    for (start, end) in group_contiguous_runs(nums) {
        let span_len = end - start + 1;
        if span_len >= 3 {
            parts.push(format!("[{start}]\u{2013}[{end}]"));
        } else if span_len == 2 {
            parts.push(format!("[{start}]"));
            parts.push(format!("[{end}]"));
        } else {
            parts.push(format!("[{start}]"));
        }
    }
    parts.join(", ")
}

fn abbrev_locator_label(raw: &str) -> &str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "page" | "p" | "p." => "p.",
        "chapter" | "chap" | "chap." | "ch." => "chap.",
        "section" | "sec" | "sec." | "§" => "sec.",
        "figure" | "fig" | "fig." => "Fig.",
        "table" | "tab" | "tab." => "Table",
        "volume" | "vol" | "vol." => "vol.",
        "equation" | "eq" | "eq." => "Eq.",
        "line" | "l." => "l.",
        "note" | "n." => "n.",
        "paragraph" | "para" | "para." => "para.",
        "part" | "pt" | "pt." => "pt.",
        "appendix" | "app" | "app." => "app.",
        _ => raw.trim(),
    }
}

fn format_numeric_items(
    items: &[Value],
    style: PreviewCiteStyle,
    ref_to_num: &HashMap<String, usize>,
) -> (String, bool) {
    let superscript = !matches!(style, PreviewCiteStyle::IeeeNumeric);
    let has_annotations = items.iter().any(|item| {
        item.get("prefix")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty())
            || item
                .get("locator")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty())
            || item
                .get("suffix")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty())
    });

    if !has_annotations {
        let nums: BTreeSet<usize> = items
            .iter()
            .filter_map(|item| ref_to_num.get(&canonical_item_key(item)).copied())
            .collect();
        let label = match style {
            PreviewCiteStyle::NatureNumeric => format_nature_numbers(&nums),
            PreviewCiteStyle::Gbt7714Numeric => {
                let inner = format_nature_numbers(&nums);
                if inner.is_empty() {
                    String::new()
                } else {
                    format!("[{inner}]")
                }
            }
            PreviewCiteStyle::IeeeNumeric => format_ieee_numbers(&nums),
            _ => format_nature_numbers(&nums),
        };
        return (label, superscript);
    }

    let mut segments = Vec::with_capacity(items.len());
    for item in items {
        let Some(&num) = ref_to_num.get(&canonical_item_key(item)) else {
            continue;
        };
        let mut seg = String::new();
        if let Some(pfx) = item
            .get("prefix")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            seg.push_str(pfx.trim_start());
            if !pfx.ends_with(char::is_whitespace) {
                seg.push(' ');
            }
        }
        seg.push_str(&num.to_string());
        if let Some(loc) = item
            .get("locator")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let raw_label = item
                .get("label")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("page");
            seg.push_str(&format!(", {} {loc}", abbrev_locator_label(raw_label)));
        }
        if let Some(sfx) = item
            .get("suffix")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            let attach_direct = sfx.starts_with(|c: char| {
                c.is_whitespace() || matches!(c, ',' | ';' | '.' | ':' | '!' | '?')
            });
            if !attach_direct {
                seg.push(' ');
            }
            seg.push_str(sfx.trim_end());
        }
        segments.push(seg);
    }

    let label = match style {
        PreviewCiteStyle::NatureNumeric => segments.join("; "),
        PreviewCiteStyle::Gbt7714Numeric => {
            if segments.is_empty() {
                String::new()
            } else {
                format!("[{}]", segments.join("; "))
            }
        }
        PreviewCiteStyle::IeeeNumeric => segments
            .into_iter()
            .map(|s| format!("[{s}]"))
            .collect::<Vec<_>>()
            .join(", "),
        _ => segments.join("; "),
    };
    (label, superscript)
}

/// Formats CSL `citationItems[]` in author-year style:
/// `([prefix][Author, ]year[, <abbrev_label> locator][suffix]; ...)`.
pub fn format_author_year_items(items: &[Value]) -> String {
    format_author_year_items_with_style(
        items,
        PreviewCiteStyle::AuthorYear,
        &CiteDisambiguation::default(),
    )
}

fn format_author_year_items_with_style(
    items: &[Value],
    style: PreviewCiteStyle,
    disambig: &CiteDisambiguation,
) -> String {
    struct RenderedGroup {
        text: String,
        author_key: Option<String>,
        has_tail_blocking_collapse: bool,
    }

    let mut groups: Vec<RenderedGroup> = Vec::with_capacity(items.len());
    for item in items {
        let prefix = item
            .get("prefix")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty());
        let suppress_author = item
            .get("suppress-author")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let key = canonical_item_key(item);
        let year = disambig
            .years
            .get(&key)
            .cloned()
            .unwrap_or_else(|| extract_year_label(item));
        let locator_str = item
            .get("locator")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|loc| {
                let raw_label = item
                    .get("label")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("page");
                format!(", {} {loc}", abbrev_locator_label(raw_label))
            });
        let suffix_str = item
            .get("suffix")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty());

        let author = if suppress_author {
            None
        } else {
            Some(
                disambig
                    .author_labels
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| extract_author_label_for_style(item, style)),
            )
        };

        let mut tail = year;
        if let Some(ref loc_fmt) = locator_str {
            tail.push_str(loc_fmt);
        }
        if let Some(sfx) = suffix_str {
            let attach_direct = sfx.starts_with(|c: char| {
                c.is_whitespace() || matches!(c, ',' | ';' | '.' | ':' | '!' | '?')
            });
            if !attach_direct {
                tail.push(' ');
            }
            tail.push_str(sfx);
        }

        let has_tail = locator_str.is_some() || suffix_str.is_some();

        if prefix.is_none()
            && !suppress_author
            && let Some(ref cur_author) = author
            && let Some(prev) = groups.last_mut()
            && !prev.has_tail_blocking_collapse
            && prev.author_key.as_deref() == Some(cur_author.as_str())
        {
            prev.text.push_str(", ");
            prev.text.push_str(&tail);
            prev.has_tail_blocking_collapse = has_tail;
            continue;
        }

        let mut buf = String::new();
        if let Some(pfx) = prefix {
            buf.push_str(pfx);
            if !pfx.ends_with(char::is_whitespace) {
                buf.push(' ');
            }
        }
        if let Some(ref auth) = author {
            buf.push_str(&format!("{auth}, {tail}"));
        } else {
            buf.push_str(&tail);
        }

        groups.push(RenderedGroup {
            text: buf,
            author_key: author,
            has_tail_blocking_collapse: has_tail,
        });
    }

    let entries: Vec<&str> = groups.iter().map(|g| g.text.as_str()).collect();
    format!("({})", entries.join("; "))
}

fn contains_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c as u32,
            0x4E00..=0x9FFF
                | 0x3400..=0x4DBF
                | 0x20000..=0x2A6DF
                | 0xF900..=0xFAFF
                | 0x3040..=0x30FF
                | 0xAC00..=0xD7AF
        )
    })
}

#[derive(Clone)]
struct ParsedAuthor {
    family: String,
    given: String,
    is_cjk: bool,
}

impl ParsedAuthor {
    fn in_text_name(&self) -> String {
        if self.is_cjk && !self.given.is_empty() {
            format!("{}{}", self.family, self.given)
        } else {
            self.family.clone()
        }
    }
}

fn extract_parsed_authors(item: &Value) -> Vec<ParsedAuthor> {
    let data = item.get("itemData").unwrap_or(item);
    let Some(arr) = data
        .get("author")
        .or_else(|| data.get("editor"))
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|a| {
            let family = a
                .get("family")
                .and_then(|v| v.as_str())
                .or_else(|| a.get("literal").and_then(|v| v.as_str()))
                .or_else(|| a.get("name").and_then(|v| v.as_str()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())?;
            let given = a
                .get("given")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let is_cjk = contains_cjk(&family) || contains_cjk(&given);
            Some(ParsedAuthor {
                family,
                given,
                is_cjk,
            })
        })
        .collect()
}

fn extract_author_label(item: &Value) -> String {
    extract_author_label_for_style(item, PreviewCiteStyle::AuthorYear)
}

fn extract_author_label_for_style(item: &Value, style: PreviewCiteStyle) -> String {
    let authors = extract_parsed_authors(item);
    if authors.is_empty() {
        let data = item.get("itemData").unwrap_or(item);
        return data
            .get("container-title-short")
            .or_else(|| data.get("container-title"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Unknown")
            .to_string();
    }

    let names: Vec<String> = authors.iter().map(ParsedAuthor::in_text_name).collect();
    let is_cjk = authors.iter().any(|a| a.is_cjk);
    match style {
        PreviewCiteStyle::Gbt7714AuthorYear => match names.len() {
            1 => names[0].clone(),
            2 if is_cjk => format!("{}, {}", names[0], names[1]),
            2 => format!("{} & {}", names[0], names[1]),
            _ if is_cjk => format!("{} 等", names[0]),
            _ => format!("{} et al.", names[0]),
        },
        _ => match names.len() {
            1 => names[0].clone(),
            2 => format!("{} & {}", names[0], names[1]),
            _ => format!("{} et al.", names[0]),
        },
    }
}

fn extract_str_or_num(val: Option<&Value>) -> String {
    match val {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn extract_title(item: &Value) -> String {
    let data = item.get("itemData").unwrap_or(item);
    let raw = data
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Untitled");
    raw.trim_end_matches('.').to_string()
}

#[derive(Default)]
struct CiteDisambiguation {
    years: HashMap<String, String>,
    author_labels: HashMap<String, String>,
}

fn format_expanded_author_label(
    authors: &[ParsedAuthor],
    keep: usize,
    style: PreviewCiteStyle,
) -> String {
    let names: Vec<String> = authors.iter().map(ParsedAuthor::in_text_name).collect();
    let is_cjk = authors.iter().any(|a| a.is_cjk);
    let n = keep.min(names.len()).max(1);
    if n < names.len() {
        let joined = names[..n].join(", ");
        if is_cjk && matches!(style, PreviewCiteStyle::Gbt7714AuthorYear) {
            format!("{joined} 等")
        } else {
            format!("{joined}, et al.")
        }
    } else {
        match names.len() {
            0 => "Unknown".to_string(),
            1 => names[0].clone(),
            2 if is_cjk && matches!(style, PreviewCiteStyle::Gbt7714AuthorYear) => {
                format!("{}, {}", names[0], names[1])
            }
            2 => format!("{} & {}", names[0], names[1]),
            _ if is_cjk && matches!(style, PreviewCiteStyle::Gbt7714AuthorYear) => names.join(", "),
            _ => format!(
                "{}, & {}",
                names[..names.len() - 1].join(", "),
                names[names.len() - 1]
            ),
        }
    }
}

fn build_year_disambiguation(
    unique_refs: &[UniqueRef],
    style: PreviewCiteStyle,
) -> CiteDisambiguation {
    if !matches!(
        style,
        PreviewCiteStyle::Apa7 | PreviewCiteStyle::Gbt7714AuthorYear | PreviewCiteStyle::AuthorYear
    ) {
        return CiteDisambiguation::default();
    }

    let mut full_keys: Vec<Vec<String>> = Vec::with_capacity(unique_refs.len());
    let mut parsed_lists: Vec<Vec<ParsedAuthor>> = Vec::with_capacity(unique_refs.len());

    let mut exact_groups: HashMap<(Vec<String>, String), Vec<usize>> = HashMap::new();
    let mut display_groups: HashMap<(String, String), Vec<usize>> = HashMap::new();

    for (idx, u) in unique_refs.iter().enumerate() {
        let authors = extract_parsed_authors(&u.item);
        let base_label = extract_author_label_for_style(&u.item, style);
        let year = extract_year_label(&u.item);
        let full_key: Vec<String> = if authors.is_empty() {
            vec![base_label.to_ascii_lowercase()]
        } else {
            authors
                .iter()
                .map(|a| a.in_text_name().to_ascii_lowercase())
                .collect()
        };

        exact_groups
            .entry((full_key.clone(), year.clone()))
            .or_default()
            .push(idx);
        display_groups
            .entry((base_label, year))
            .or_default()
            .push(idx);

        full_keys.push(full_key);
        parsed_lists.push(authors);
    }

    let mut out = CiteDisambiguation::default();

    // Pass 1: Assign `a`/`b` year suffixes strictly when FULL author lists and year match.
    for ((_, base_year), mut indices) in exact_groups {
        if indices.len() < 2 {
            continue;
        }
        indices.sort_by(|&a, &b| {
            let ta = extract_title(&unique_refs[a].item).to_ascii_lowercase();
            let tb = extract_title(&unique_refs[b].item).to_ascii_lowercase();
            ta.cmp(&tb)
                .then_with(|| unique_refs[a].first_num.cmp(&unique_refs[b].first_num))
        });
        for (pos, idx) in indices.into_iter().enumerate() {
            let suffix = if pos < 26 {
                ((b'a' + pos as u8) as char).to_string()
            } else {
                format!("_{pos}")
            };
            let labeled = if base_year == "n.d." {
                format!("n.d.-{suffix}")
            } else {
                format!("{base_year}{suffix}")
            };
            out.years.insert(unique_refs[idx].key.clone(), labeled);
        }
    }

    // Pass 2: `disambiguate-add-names` when distinct teams collide on the same abbreviated label + year.
    for ((_, _), bucket) in display_groups {
        if bucket.len() < 2 {
            continue;
        }
        let has_distinct_teams = bucket
            .iter()
            .any(|&idx| full_keys[idx] != full_keys[bucket[0]]);
        if !has_distinct_teams {
            continue;
        }
        for &idx in &bucket {
            let authors = &parsed_lists[idx];
            if authors.len() < 3 {
                continue;
            }
            let fk = &full_keys[idx];
            let mut chosen_k = authors.len();
            for k in 2..=authors.len() {
                let collides = bucket.iter().any(|&other| {
                    let other_fk = &full_keys[other];
                    other_fk != fk
                        && ((k < authors.len() && other_fk.len() >= k && other_fk[..k] == fk[..k])
                            || (k == authors.len() && other_fk == fk))
                });
                if !collides {
                    chosen_k = k;
                    break;
                }
            }
            out.author_labels.insert(
                unique_refs[idx].key.clone(),
                format_expanded_author_label(authors, chosen_k, style),
            );
        }
    }

    out
}

fn format_initials(given: &str, with_dots: bool) -> String {
    let parts: Vec<String> = given
        .split(|c: char| c.is_whitespace() || c == '-')
        .filter(|s| !s.is_empty())
        .filter_map(|token| token.chars().next())
        .map(|ch| {
            let up = ch.to_ascii_uppercase();
            if with_dots {
                format!("{up}.")
            } else {
                up.to_string()
            }
        })
        .collect();
    parts.join(" ")
}

fn title_case_surname_segment(seg: &str) -> String {
    if seg.is_empty() {
        return String::new();
    }
    let has_upper = seg.chars().any(char::is_uppercase);
    let has_lower = seg.chars().any(char::is_lowercase);
    if has_upper && has_lower && seg.chars().next().is_some_and(char::is_uppercase) {
        return seg.to_string();
    }
    let mut out = String::with_capacity(seg.len());
    let mut chars = seg.chars();
    if let Some(first) = chars.next() {
        for uc in first.to_uppercase() {
            out.push(uc);
        }
        for ch in chars {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

fn format_surname_with_case(family: &str, author_case: AuthorCase) -> String {
    match author_case {
        AuthorCase::Upper => family.to_ascii_uppercase(),
        AuthorCase::Title => {
            let mut out = String::with_capacity(family.len());
            let mut seg_start = 0usize;
            for (idx, ch) in family.char_indices() {
                if matches!(ch, '-' | '\'' | '\u{2019}' | ' ') {
                    out.push_str(&title_case_surname_segment(&family[seg_start..idx]));
                    out.push(ch);
                    seg_start = idx + ch.len_utf8();
                }
            }
            out.push_str(&title_case_surname_segment(&family[seg_start..]));
            out
        }
    }
}

fn format_gbt_author(a: &ParsedAuthor, author_case: AuthorCase) -> String {
    if a.is_cjk {
        a.in_text_name()
    } else {
        let fam = format_surname_with_case(&a.family, author_case);
        if a.given.is_empty() {
            fam
        } else {
            format!("{fam} {}", format_initials(&a.given, false))
        }
    }
}

fn format_apa_author(a: &ParsedAuthor) -> String {
    if a.is_cjk || a.given.is_empty() {
        a.in_text_name()
    } else {
        format!("{}, {}", a.family, format_initials(&a.given, true))
    }
}

fn format_ieee_author(a: &ParsedAuthor) -> String {
    if a.is_cjk || a.given.is_empty() {
        a.in_text_name()
    } else {
        format!("{} {}", format_initials(&a.given, true), a.family)
    }
}

fn gbt_doc_type_marker(data: &Value) -> &'static str {
    match data
        .get("type")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "article-journal" | "article" | "article-magazine" | "article-newspaper" => "[J]",
        "book" | "chapter" => "[M]",
        "paper-conference" => "[C]",
        "thesis" => "[D]",
        "report" => "[R]",
        "standard" | "legislation" => "[S]",
        "patent" => "[P]",
        "webpage" | "post-weblog" | "software" | "dataset" => "[EB/OL]",
        _ => "[Z]",
    }
}

fn format_bib_authors(
    authors: &[ParsedAuthor],
    style: PreviewCiteStyle,
    author_case: AuthorCase,
) -> String {
    if authors.is_empty() {
        return "Unknown".to_string();
    }
    let is_cjk = authors.iter().any(|a| a.is_cjk);
    match style {
        PreviewCiteStyle::Gbt7714Numeric | PreviewCiteStyle::Gbt7714AuthorYear => {
            let shown: Vec<String> = authors
                .iter()
                .take(3)
                .map(|a| format_gbt_author(a, author_case))
                .collect();
            let mut s = shown.join(", ");
            if authors.len() > 3 {
                s.push_str(if is_cjk { ", 等" } else { ", et al." });
            }
            s
        }
        PreviewCiteStyle::IeeeNumeric => {
            if authors.len() > 6 {
                format!("{} et al.", format_ieee_author(&authors[0]))
            } else {
                let list: Vec<String> = authors.iter().map(format_ieee_author).collect();
                match list.len() {
                    1 => list[0].clone(),
                    2 => format!("{} and {}", list[0], list[1]),
                    _ => format!(
                        "{}, and {}",
                        list[..list.len() - 1].join(", "),
                        list[list.len() - 1]
                    ),
                }
            }
        }
        PreviewCiteStyle::NatureNumeric => {
            let list: Vec<String> = authors.iter().map(format_apa_author).collect();
            if list.len() > 5 {
                format!("{} et al.", list[0])
            } else if list.len() == 2 {
                format!("{} & {}", list[0], list[1])
            } else if list.len() > 2 {
                format!(
                    "{}, & {}",
                    list[..list.len() - 1].join(", "),
                    list[list.len() - 1]
                )
            } else {
                list[0].clone()
            }
        }
        PreviewCiteStyle::AuthorYear | PreviewCiteStyle::Apa7 => {
            let capped = authors.len().min(20);
            let list: Vec<String> = authors[..capped].iter().map(format_apa_author).collect();
            match list.len() {
                1 => list[0].clone(),
                2 => format!("{}, & {}", list[0], list[1]),
                _ => format!(
                    "{}, & {}",
                    list[..list.len() - 1].join(", "),
                    list[list.len() - 1]
                ),
            }
        }
    }
}

fn format_bibliography_entries(
    unique_refs: &[UniqueRef],
    style: PreviewCiteStyle,
    disambig: &CiteDisambiguation,
    bilingual: bool,
    author_case: AuthorCase,
) -> Vec<String> {
    let mut ordered: Vec<&UniqueRef> = unique_refs.iter().collect();
    if matches!(
        style,
        PreviewCiteStyle::AuthorYear | PreviewCiteStyle::Gbt7714AuthorYear | PreviewCiteStyle::Apa7
    ) {
        ordered.sort_by(|a, b| {
            let aa = disambig
                .author_labels
                .get(&a.key)
                .cloned()
                .unwrap_or_else(|| extract_author_label_for_style(&a.item, style))
                .to_ascii_lowercase();
            let ab = disambig
                .author_labels
                .get(&b.key)
                .cloned()
                .unwrap_or_else(|| extract_author_label_for_style(&b.item, style))
                .to_ascii_lowercase();
            let ya = disambig
                .years
                .get(&a.key)
                .cloned()
                .unwrap_or_else(|| extract_year_label(&a.item));
            let yb = disambig
                .years
                .get(&b.key)
                .cloned()
                .unwrap_or_else(|| extract_year_label(&b.item));
            let ta = extract_title(&a.item).to_ascii_lowercase();
            let tb = extract_title(&b.item).to_ascii_lowercase();
            aa.cmp(&ab)
                .then_with(|| ya.cmp(&yb))
                .then_with(|| ta.cmp(&tb))
                .then_with(|| a.first_num.cmp(&b.first_num))
        });
    } else {
        ordered.sort_by_key(|u| u.first_num);
    }

    ordered
        .into_iter()
        .map(|u| {
            let data = u.item.get("itemData").unwrap_or(&u.item);
            let authors = extract_parsed_authors(&u.item);
            let author_str = format_bib_authors(&authors, style, author_case);
            let title = extract_title(&u.item);
            let year = disambig
                .years
                .get(&u.key)
                .cloned()
                .unwrap_or_else(|| extract_year_label(&u.item));
            let container = extract_str_or_num(
                data.get("container-title")
                    .or_else(|| data.get("container-title-short"))
                    .or_else(|| data.get("publisher")),
            );
            let volume = extract_str_or_num(data.get("volume"));
            let issue = extract_str_or_num(data.get("issue"));
            let page = extract_str_or_num(data.get("page"));
            let marker = gbt_doc_type_marker(data);

            match style {
                PreviewCiteStyle::NatureNumeric => {
                    let mut out = format!("{}. {author_str}. {title}.", u.first_num);
                    if !container.is_empty() {
                        out.push_str(&format!(" {container}"));
                        if !volume.is_empty() {
                            out.push_str(&format!(" {volume}"));
                        }
                        if !page.is_empty() {
                            out.push_str(&format!(", {page}"));
                        }
                    }
                    out.push_str(&format!(" ({year})."));
                    out
                }
                PreviewCiteStyle::Gbt7714Numeric => {
                    let mut out = format!(
                        "[{}] {}",
                        u.first_num,
                        format_gbt_bib_body(
                            true,
                            &author_str,
                            &title,
                            marker,
                            &container,
                            &year,
                            &volume,
                            &issue,
                            &page,
                        )
                    );
                    if bilingual
                        && let Some(parallel) = format_bilingual_gbt_parallel(
                            data,
                            true,
                            &author_str,
                            &title,
                            &container,
                            marker,
                            &year,
                            &volume,
                            &issue,
                            &page,
                            author_case,
                        )
                    {
                        out.push_str(&format!(" {parallel}"));
                    }
                    out
                }
                PreviewCiteStyle::Gbt7714AuthorYear => {
                    let mut out = format_gbt_bib_body(
                        false,
                        &author_str,
                        &title,
                        marker,
                        &container,
                        &year,
                        &volume,
                        &issue,
                        &page,
                    );
                    if bilingual
                        && let Some(parallel) = format_bilingual_gbt_parallel(
                            data,
                            false,
                            &author_str,
                            &title,
                            &container,
                            marker,
                            &year,
                            &volume,
                            &issue,
                            &page,
                            author_case,
                        )
                    {
                        out.push_str(&format!(" {parallel}"));
                    }
                    out
                }
                PreviewCiteStyle::IeeeNumeric => {
                    let mut parts = vec![format!("[{}] {author_str}", u.first_num)];
                    if !container.is_empty() {
                        parts.push(format!("\"{title},\" {container}"));
                    } else {
                        parts.push(format!("\"{title},\""));
                    }
                    if !volume.is_empty() {
                        parts.push(format!("vol. {volume}"));
                    }
                    if !issue.is_empty() {
                        parts.push(format!("no. {issue}"));
                    }
                    if !page.is_empty() {
                        parts.push(format!("pp. {page}"));
                    }
                    parts.push(year);
                    format!("{}.", parts.join(", "))
                }
                PreviewCiteStyle::AuthorYear | PreviewCiteStyle::Apa7 => {
                    let mut out = format!("{author_str} ({year}). {title}.");
                    if !container.is_empty() {
                        out.push_str(&format!(" {container}"));
                        if !volume.is_empty() && !issue.is_empty() {
                            out.push_str(&format!(", {volume}({issue})"));
                        } else if !volume.is_empty() {
                            out.push_str(&format!(", {volume}"));
                        }
                        if !page.is_empty() {
                            out.push_str(&format!(", {page}"));
                        }
                        out.push('.');
                    }
                    out
                }
            }
        })
        .collect()
}

fn extract_year_label(item: &Value) -> String {
    let data = item.get("itemData").unwrap_or(item);
    if let Some(issued) = data.get("issued") {
        if let Some(dp) = issued
            .get("date-parts")
            .and_then(|v| v.as_array())
            .and_then(|outer| outer.first())
            .and_then(|inner| inner.as_array())
            .and_then(|parts| parts.first())
        {
            match dp {
                Value::Number(n) => return n.to_string(),
                Value::String(s) if !s.trim().is_empty() => return s.trim().to_string(),
                _ => {}
            }
        }
        if let Some(lit) = issued.get("literal").and_then(|v| v.as_str()) {
            let trimmed = lit.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    if let Some(y) = data.get("year") {
        match y {
            Value::Number(n) => return n.to_string(),
            Value::String(s) if !s.trim().is_empty() => return s.trim().to_string(),
            _ => {}
        }
    }
    "n.d.".to_string()
}

pub(crate) fn update_payload_properties(
    payload: &mut Value,
    display_text: &str,
    superscript: bool,
) {
    let formatted = if superscript {
        format!(r"\super {display_text}\nosupersub{{}}")
    } else {
        display_text.to_string()
    };
    if let Some(obj) = payload.as_object_mut() {
        let props = obj
            .entry("properties".to_string())
            .or_insert_with(|| json!({}));
        if let Some(p_obj) = props.as_object_mut() {
            p_obj.insert("plainCitation".to_string(), json!(display_text));
            p_obj.insert("formattedCitation".to_string(), json!(formatted));
        }
    }
}

pub(crate) fn build_field_xml_from_payload(
    payload: &Value,
    display_text: &str,
    superscript: bool,
    style: &RunStyle,
) -> Result<String, CiteError> {
    let json_str = serde_json::to_string(payload)?;
    let full_instr = format!(" ADDIN ZOTERO_ITEM CSL_CITATION {json_str} ");
    let field_rpr = RunBuilder::from_style("", style).build_rpr_xml();
    let display_run = RunBuilder::from_style(display_text, style)
        .superscript(superscript)
        .build_xml();

    let chars: Vec<char> = full_instr.chars().collect();
    let mut instr_runs = String::new();
    for chunk in chars.chunks(512) {
        let s: String = chunk.iter().collect();
        let escaped = escape_xml_text(&s);
        let space_attr = if s.starts_with(' ') || s.ends_with(' ') {
            r#" xml:space="preserve""#
        } else {
            ""
        };
        instr_runs.push_str(&format!(
            "<w:r>{field_rpr}<w:instrText{space_attr}>{escaped}</w:instrText></w:r>"
        ));
    }

    Ok(format!(
        "<w:r>{rpr}<w:fldChar w:fldCharType=\"begin\"/></w:r>\
         {instr_runs}\
         <w:r>{rpr}<w:fldChar w:fldCharType=\"separate\"/></w:r>\
         {display}\
         <w:r>{rpr}<w:fldChar w:fldCharType=\"end\"/></w:r>",
        rpr = field_rpr,
        instr_runs = instr_runs,
        display = display_run,
    ))
}

pub(crate) fn extract_field_run_style(field_xml: &str) -> RunStyle {
    let wrapped = format!("<w:p>{field_xml}</w:p>");
    let mut reader = Reader::from_str(&wrapped);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;

    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut ppr_depth = 0usize;

    let mut saw_separate = false;
    let mut saw_visible_display_run = false;

    let mut in_run = false;
    let mut in_rpr = false;
    let mut cur_style = RunStyle::default();
    let mut cur_has_rpr = false;
    let mut cur_found_any_font = false;
    let mut cur_saw_east_asia = false;
    let mut cur_found_size = false;
    let mut cur_is_super = false;
    let mut cur_has_fld_or_instr = false;
    let mut cur_has_wt = false;

    let mut display_after_sep_style: Option<RunStyle> = None;
    let mut any_visible_rpr_style: Option<RunStyle> = None;
    let mut fldchar_fallback_style: Option<RunStyle> = None;

    let finalize_cur_style = |mut st: RunStyle, found_font: bool, saw_ea: bool| -> RunStyle {
        if found_font && !saw_ea {
            st.east_asia_font = None;
        }
        st
    };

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
                match qn.as_ref() {
                    "w:pPr" => ppr_depth += 1,
                    "w:del" | "w:moveFrom" => del_depth += 1,
                    "w:r" if ppr_depth == 0 && del_depth == 0 => {
                        in_run = true;
                        in_rpr = false;
                        cur_style = RunStyle::default();
                        cur_has_rpr = false;
                        cur_found_any_font = false;
                        cur_saw_east_asia = false;
                        cur_found_size = false;
                        cur_is_super = false;
                        cur_has_fld_or_instr = false;
                        cur_has_wt = false;
                    }
                    "w:rPr" if in_run => in_rpr = true,
                    "w:rFonts" if in_run && in_rpr => {
                        parse_rfonts(
                            e,
                            &mut cur_style,
                            &mut cur_found_any_font,
                            &mut cur_saw_east_asia,
                        );
                        cur_has_rpr = true;
                    }
                    "w:sz" if in_run && in_rpr => {
                        parse_sz(e, &mut cur_style, &mut cur_found_size);
                        cur_has_rpr = true;
                    }
                    "w:color" if in_run && in_rpr => {
                        parse_color(e, &mut cur_style);
                        cur_has_rpr = true;
                    }
                    "w:vertAlign" if in_run && in_rpr => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "w:val" && attr.value.as_ref() == "superscript"
                            {
                                cur_is_super = true;
                            }
                        }
                    }
                    "w:fldChar" if in_run => {
                        cur_has_fld_or_instr = true;
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "w:fldCharType"
                                && attr.value.as_ref() == "separate"
                            {
                                saw_separate = true;
                            }
                        }
                    }
                    "w:instrText" if in_run => cur_has_fld_or_instr = true,
                    "w:t" if in_run => cur_has_wt = true,
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 || ppr_depth > 0 || del_depth > 0 || !in_run {
                    continue;
                }
                match e.name().as_ref() {
                    "w:rFonts" if in_rpr => {
                        parse_rfonts(
                            e,
                            &mut cur_style,
                            &mut cur_found_any_font,
                            &mut cur_saw_east_asia,
                        );
                        cur_has_rpr = true;
                    }
                    "w:sz" if in_rpr => {
                        parse_sz(e, &mut cur_style, &mut cur_found_size);
                        cur_has_rpr = true;
                    }
                    "w:color" if in_rpr => {
                        parse_color(e, &mut cur_style);
                        cur_has_rpr = true;
                    }
                    "w:vertAlign" if in_rpr => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "w:val" && attr.value.as_ref() == "superscript"
                            {
                                cur_is_super = true;
                            }
                        }
                    }
                    "w:fldChar" => {
                        cur_has_fld_or_instr = true;
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "w:fldCharType"
                                && attr.value.as_ref() == "separate"
                            {
                                saw_separate = true;
                            }
                        }
                    }
                    "w:instrText" => cur_has_fld_or_instr = true,
                    "w:t" => cur_has_wt = true,
                    _ => {}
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
                match qn.as_ref() {
                    "w:pPr" => ppr_depth = ppr_depth.saturating_sub(1),
                    "w:del" | "w:moveFrom" => del_depth = del_depth.saturating_sub(1),
                    "w:rPr" if in_run => in_rpr = false,
                    "w:r" if in_run => {
                        in_run = false;
                        in_rpr = false;
                        if !cur_has_fld_or_instr && cur_has_wt {
                            if saw_separate {
                                saw_visible_display_run = true;
                            }
                            if cur_has_rpr
                                && (cur_found_any_font
                                    || cur_found_size
                                    || cur_style.color.is_some())
                            {
                                let finalized = finalize_cur_style(
                                    cur_style.clone(),
                                    cur_found_any_font,
                                    cur_saw_east_asia,
                                );
                                if saw_separate {
                                    display_after_sep_style = Some(finalized);
                                    break;
                                } else if any_visible_rpr_style.is_none() {
                                    any_visible_rpr_style = Some(finalized);
                                }
                            }
                        } else if cur_has_fld_or_instr
                            && cur_has_rpr
                            && (cur_found_any_font || cur_found_size || cur_style.color.is_some())
                            && fldchar_fallback_style.is_none()
                            && !cur_is_super
                            && (!cur_found_size || cur_style.size_half_pt > 16)
                        {
                            fldchar_fallback_style = Some(finalize_cur_style(
                                cur_style.clone(),
                                cur_found_any_font,
                                cur_saw_east_asia,
                            ));
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    display_after_sep_style
        .or(any_visible_rpr_style)
        .or_else(|| {
            if !saw_visible_display_run || fldchar_fallback_style.is_some() {
                fldchar_fallback_style
            } else {
                None
            }
        })
        .unwrap_or_default()
}

fn extract_bib_para_ppr_template(
    part_xml: &str,
    para_spans: &[ByteSpan],
    bf_para_idx: Option<usize>,
    sep_end: usize,
    end_start: usize,
) -> String {
    if let Some(pi) = bf_para_idx
        && let Some(&span) = para_spans.get(pi)
    {
        let tmpl = extract_para_style_template(span.slice(part_xml));
        if !tmpl.p_pr_xml.is_empty() {
            return strip_sect_pr(&strip_ppr_change(&tmpl.p_pr_xml));
        }
    }
    if sep_end < end_start && end_start <= part_xml.len() {
        let inner = &part_xml[sep_end..end_start];
        if let Some(p_start) = inner.find("<w:p>").or_else(|| inner.find("<w:p "))
            && let Some(p_rel_end) = inner[p_start..].find("</w:p>")
        {
            let para_slice = &inner[p_start..p_start + p_rel_end + "</w:p>".len()];
            let tmpl = extract_para_style_template(para_slice);
            if !tmpl.p_pr_xml.is_empty() {
                return strip_sect_pr(&strip_ppr_change(&tmpl.p_pr_xml));
            }
        }
    }
    String::new()
}

fn strip_ppr_child_element(ppr_xml: &str, target_tag: &str) -> String {
    if !ppr_xml.contains(target_tag) {
        return ppr_xml.to_string();
    }
    let mut reader = Reader::from_str(ppr_xml);
    reader.config_mut().trim_text(false);
    let mut patches = PatchSet::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Start(ref e) if e.name().as_ref() == target_tag => {
                if depth == 0 {
                    start = ev_start;
                }
                depth += 1;
            }
            Event::End(ref e) if e.name().as_ref() == target_tag => {
                if depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        patches.delete(ByteSpan { start, end: ev_end });
                    }
                }
            }
            Event::Empty(ref e) if depth == 0 && e.name().as_ref() == target_tag => {
                patches.delete(ByteSpan {
                    start: ev_start,
                    end: ev_end,
                });
            }
            _ => {}
        }
    }
    if patches.is_empty() {
        ppr_xml.to_string()
    } else {
        patches
            .apply(ppr_xml)
            .unwrap_or_else(|_| ppr_xml.to_string())
    }
}

fn strip_ppr_change(ppr_xml: &str) -> String {
    strip_ppr_child_element(ppr_xml, "w:pPrChange")
}

fn strip_sect_pr(ppr_xml: &str) -> String {
    strip_ppr_child_element(ppr_xml, "w:sectPr")
}

fn ensure_ppr_snap_to_grid_zero(ppr_xml: &str) -> String {
    let trimmed = ppr_xml.trim();
    if trimmed.is_empty() || trimmed == "<w:pPr/>" {
        return r#"<w:pPr><w:snapToGrid w:val="0"/></w:pPr>"#.to_string();
    }
    if trimmed.contains("<w:snapToGrid") {
        return ppr_xml.to_string();
    }
    const AFTER_SNAP_TO_GRID: &[&str] = &[
        "<w:spacing",
        "<w:ind",
        "<w:contextualSpacing",
        "<w:mirrorIndents",
        "<w:suppressOverlap",
        "<w:jc",
        "<w:textDirection",
        "<w:textAlignment",
        "<w:textboxTightWrap",
        "<w:outlineLvl",
        "<w:divId",
        "<w:cnfStyle",
        "<w:rPr",
        "<w:sectPr",
        "</w:pPr>",
    ];
    let mut insert_at = ppr_xml.len();
    for marker in AFTER_SNAP_TO_GRID {
        if let Some(pos) = ppr_xml.find(marker) {
            insert_at = insert_at.min(pos);
        }
    }
    let mut out = String::with_capacity(ppr_xml.len() + 24);
    out.push_str(&ppr_xml[..insert_at]);
    out.push_str(r#"<w:snapToGrid w:val="0"/>"#);
    out.push_str(&ppr_xml[insert_at..]);
    out
}

fn patch_para_snap_to_grid_zero(
    part_xml: &str,
    para_span: ByteSpan,
    max_end: usize,
    patches: &mut PatchSet,
) {
    let para_xml = para_span.slice(part_xml);
    if let Some(ppr_start) = para_xml.find("<w:pPr") {
        let after_ppr = &para_xml[ppr_start..];
        let Some(tag_close) = after_ppr.find('>') else {
            return;
        };
        let ppr_end = if after_ppr.as_bytes().get(tag_close.saturating_sub(1)) == Some(&b'/') {
            ppr_start + tag_close + 1
        } else if let Some(close_rel) = after_ppr.find("</w:pPr>") {
            ppr_start + close_rel + "</w:pPr>".len()
        } else {
            return;
        };
        let abs_start = para_span.start + ppr_start;
        let abs_end = para_span.start + ppr_end;
        if abs_end <= max_end && !para_xml[ppr_start..ppr_end].contains("<w:snapToGrid") {
            patches.replace(
                ByteSpan {
                    start: abs_start,
                    end: abs_end,
                },
                ensure_ppr_snap_to_grid_zero(&para_xml[ppr_start..ppr_end]),
            );
        }
    } else if let Some(open_end) = para_xml.find('>') {
        let abs_pos = para_span.start + open_end + 1;
        if abs_pos <= max_end {
            patches.replace(
                ByteSpan {
                    start: abs_pos,
                    end: abs_pos,
                },
                r#"<w:pPr><w:snapToGrid w:val="0"/></w:pPr>"#,
            );
        }
    }
}

fn patch_bibliography_style_snap_to_grid(styles_xml: &str) -> Option<String> {
    let id_pos = styles_xml
        .find(r#"w:styleId="Bibliography""#)
        .or_else(|| styles_xml.find(r#"w:styleId='Bibliography'"#))?;
    let style_start = styles_xml[..id_pos].rfind("<w:style")?;
    let style_close_rel = styles_xml[style_start..].find("</w:style>")?;
    let style_end = style_start + style_close_rel + "</w:style>".len();
    let style_slice = &styles_xml[style_start..style_end];
    if style_slice.contains("<w:snapToGrid") {
        return None;
    }

    let mut patches = PatchSet::new();
    if let Some(ppr_rel) = style_slice.find("<w:pPr") {
        let after = &style_slice[ppr_rel..];
        let close = after.find('>')?;
        let ppr_end_rel = if after.as_bytes().get(close.saturating_sub(1)) == Some(&b'/') {
            ppr_rel + close + 1
        } else {
            ppr_rel + after.find("</w:pPr>")? + "</w:pPr>".len()
        };
        patches.replace(
            ByteSpan {
                start: style_start + ppr_rel,
                end: style_start + ppr_end_rel,
            },
            ensure_ppr_snap_to_grid_zero(&style_slice[ppr_rel..ppr_end_rel]),
        );
    } else {
        const AFTER_STYLE_PPR: &[&str] = &[
            "<w:rPr",
            "<w:tblPr",
            "<w:trPr",
            "<w:tcPr",
            "<w:tblStylePr",
            "</w:style>",
        ];
        let mut insert_rel = style_slice.len();
        for marker in AFTER_STYLE_PPR {
            if let Some(pos) = style_slice.find(marker) {
                insert_rel = insert_rel.min(pos);
            }
        }
        let ins = style_start + insert_rel;
        patches.replace(
            ByteSpan {
                start: ins,
                end: ins,
            },
            r#"<w:pPr><w:snapToGrid w:val="0"/></w:pPr>"#,
        );
    }
    let updated = patches.apply(styles_xml).ok()?;
    verify_well_formed_xml(&updated).ok()?;
    Some(updated)
}

fn format_original_author_token(token: &str, author_case: AuthorCase) -> Option<String> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((raw_family, raw_given)) = trimmed.split_once("||") {
        let family = raw_family.trim();
        let given_clean = raw_given.replace("||", " ");
        let given = given_clean.trim();
        if family.is_empty() && given.is_empty() {
            return None;
        }
        let (eff_family, eff_given) = if family.is_empty() {
            (given, "")
        } else {
            (family, given)
        };
        let parsed = ParsedAuthor {
            family: eff_family.to_string(),
            given: eff_given.to_string(),
            is_cjk: contains_cjk(eff_family) || contains_cjk(eff_given),
        };
        return Some(format_gbt_author(&parsed, author_case));
    }
    if let Some((raw_family, raw_given)) = trimmed.split_once(',') {
        let family = raw_family.trim();
        let given = raw_given.trim();
        if !family.is_empty() && !given.is_empty() && !given.contains(',') {
            let parsed = ParsedAuthor {
                family: family.to_string(),
                given: given.to_string(),
                is_cjk: contains_cjk(family) || contains_cjk(given),
            };
            return Some(format_gbt_author(&parsed, author_case));
        }
    }
    if author_case == AuthorCase::Title && !contains_cjk(trimmed) {
        let mut words = trimmed.split_whitespace();
        if let Some(first) = words.next() {
            let first_is_all_upper = first.chars().count() >= 2
                && first.chars().any(char::is_alphabetic)
                && !first.chars().any(char::is_lowercase);
            if first_is_all_upper {
                let mut rebuilt = format_surname_with_case(first, AuthorCase::Title);
                for rest in words {
                    rebuilt.push(' ');
                    rebuilt.push_str(rest);
                }
                return Some(rebuilt);
            }
        }
    }
    Some(trimmed.to_string())
}

fn format_bilingual_gbt_authors(raw: &str, author_case: AuthorCase) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if raw.contains(';') {
        for chunk in raw.split(';') {
            let chunk = chunk.trim();
            if chunk.is_empty() {
                continue;
            }
            if chunk.matches("||").count() > 1 {
                for sub in chunk.split(',') {
                    if let Some(fmt) = format_original_author_token(sub, author_case) {
                        parts.push(fmt);
                    }
                }
            } else if let Some(fmt) = format_original_author_token(chunk, author_case) {
                parts.push(fmt);
            }
        }
    } else {
        for chunk in raw.split(',') {
            if let Some(fmt) = format_original_author_token(chunk, author_case) {
                parts.push(fmt);
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    let is_cjk = parts.iter().any(|p| contains_cjk(p));
    let mut out = parts.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
    if parts.len() > 3 {
        out.push_str(if is_cjk { ", 等" } else { ", et al." });
    }
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn format_gbt_bib_body(
    numeric: bool,
    author: &str,
    title: &str,
    marker: &str,
    container: &str,
    year: &str,
    volume: &str,
    issue: &str,
    page: &str,
) -> String {
    let mut out = if numeric {
        let author_dot = if author.ends_with('.') { "" } else { "." };
        let mut s = format!("{author}{author_dot} {title}{marker}.");
        if !container.is_empty() {
            s.push_str(&format!(" {container}, {year}"));
        } else {
            s.push_str(&format!(" {year}"));
        }
        s
    } else {
        let mut s = format!("{author}, {year}. {title}{marker}.");
        if !container.is_empty() {
            s.push_str(&format!(" {container}"));
        }
        s
    };

    if !volume.is_empty() && !issue.is_empty() {
        out.push_str(&format!(", {volume}({issue})"));
    } else if !volume.is_empty() {
        out.push_str(&format!(", {volume}"));
    }
    if !page.is_empty() {
        out.push_str(&format!(": {page}"));
    }
    out.push('.');
    out
}

#[allow(clippy::too_many_arguments)]
fn format_bilingual_gbt_parallel(
    data: &Value,
    numeric: bool,
    fallback_author: &str,
    fallback_title: &str,
    fallback_container: &str,
    marker: &str,
    year: &str,
    volume: &str,
    issue: &str,
    page: &str,
    author_case: AuthorCase,
) -> Option<String> {
    let mut orig_author = data
        .get("original-author")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut orig_title = data
        .get("original-title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut orig_container = data
        .get("original-container-title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    for key in ["note", "extra"] {
        if let Some(raw_extra) = data.get(key).and_then(|v| v.as_str()) {
            let parsed = parse_zotero_extra(raw_extra);
            if orig_author.is_none() {
                orig_author = parsed.csl_vars.get("original-author").cloned();
            }
            if orig_title.is_none() {
                orig_title = parsed.csl_vars.get("original-title").cloned();
            }
            if orig_container.is_none() {
                orig_container = parsed.csl_vars.get("original-container-title").cloned();
            }
        }
    }

    if orig_author.is_none() && orig_title.is_none() && orig_container.is_none() {
        return None;
    }

    let tr_author = orig_author
        .as_deref()
        .and_then(|raw| format_bilingual_gbt_authors(raw, author_case))
        .unwrap_or_else(|| fallback_author.to_string());
    let tr_title = orig_title.unwrap_or_else(|| fallback_title.to_string());
    let tr_container = orig_container.unwrap_or_else(|| fallback_container.to_string());

    let en = format_gbt_bib_body(
        numeric,
        &tr_author,
        &tr_title,
        marker,
        &tr_container,
        year,
        volume,
        issue,
        page,
    );
    Some(format!("({en})"))
}

fn parse_rfonts(
    e: &quick_xml::events::BytesStart<'_>,
    style: &mut RunStyle,
    found_any: &mut bool,
    saw_east_asia: &mut bool,
) {
    for attr in e.attributes().flatten() {
        let val = attr.value.as_ref();
        match attr.key.as_ref() {
            "w:ascii" | "w:hAnsi" if !val.is_empty() => {
                style.font = val.to_string();
                *found_any = true;
            }
            "w:eastAsia" if !val.is_empty() => {
                style.east_asia_font = Some(val.to_string());
                *saw_east_asia = true;
            }
            _ => {}
        }
    }
}

fn parse_sz(e: &quick_xml::events::BytesStart<'_>, style: &mut RunStyle, found_size: &mut bool) {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:val" {
            if let Ok(v) = attr.value.parse::<u16>() {
                style.size_half_pt = v;
                *found_size = true;
            }
        }
    }
}

fn parse_color(e: &quick_xml::events::BytesStart<'_>, style: &mut RunStyle) {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:val" {
            let val = attr.value.as_ref();
            if !val.is_empty() && !val.eq_ignore_ascii_case("auto") {
                style.color = Some(val.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{ZoteroLiveBuilder, build_zotero_bib_field_xml};
    use crate::validate::validate_citations;

    fn sample_entry(key: &str, authors: &[&str], year: &str) -> BibEntry {
        let author_json: Vec<Value> = authors.iter().map(|f| json!({ "family": f })).collect();
        BibEntry {
            key: key.to_string(),
            uri: format!("http://zotero.org/users/999/items/{key}"),
            title: format!("Title {key}"),
            first_author: authors.first().copied().unwrap_or("Unknown").to_string(),
            year: year.to_string(),
            csl_json: json!({
                "id": key,
                "type": "article-journal",
                "title": format!("Title {key}"),
                "author": author_json,
                "issued": { "date-parts": [[year.parse::<i64>().unwrap_or(2024)]] }
            }),
        }
    }

    #[test]
    fn builds_bib_field_and_mutates_and_syncs_nature_and_author_year_previews() {
        let e1 = sample_entry("K1", &["Smith", "Coumou"], "2024");
        let e2 = sample_entry("K2", &["Hu"], "2018");
        let e3 = sample_entry("K3", &["Taylor", "Jones", "Lee"], "2021");

        let f1 = ZoteroLiveBuilder::build_field_xml("cidA", &[e1.clone()], "?", false).unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml(
            "cidB",
            &[e1.clone(), e2.clone(), e3.clone()],
            "?",
            false,
        )
        .unwrap();
        let f3 = ZoteroLiveBuilder::build_field_xml("cidC", &[e1.clone(), e3.clone()], "?", false)
            .unwrap();
        let bib = build_zotero_bib_field_xml(&RunStyle::default());

        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>First</w:t></w:r>{f1}<w:r><w:t xml:space="preserve"> second</w:t></w:r>{f2}<w:r><w:t xml:space="preserve"> third</w:t></w:r>{f3}</w:p><w:p>{bib}</w:p></w:body></w:document>"#
        );

        let idx0 = DocumentIndex::parse(&doc).unwrap();
        assert!(validate_citations(&doc, &idx0).is_ok());
        assert_eq!(validate_citations(&doc, &idx0).zotero_bibs, 1);

        // Nature numeric sync -> 1, 1–3, 1,3
        let (nature_doc, nature_rep) =
            sync_zotero_citation_previews(&doc, PreviewCiteStyle::NatureNumeric).unwrap();
        assert_eq!(nature_rep.fields_scanned, 3);
        assert_eq!(nature_rep.fields_updated, 3);
        assert_eq!(nature_rep.unique_references, 3);
        let n_idx = DocumentIndex::parse(&nature_doc).unwrap();
        assert!(validate_citations(&nature_doc, &n_idx).is_ok());
        assert_eq!(n_idx.fields[0].display_text, "1");
        assert_eq!(n_idx.fields[1].display_text, "1\u{2013}3");
        assert_eq!(n_idx.fields[2].display_text, "1,3");

        // Author-Year sync -> (Smith & Coumou, 2024), (Smith & Coumou, 2024; Hu, 2018; Taylor et al., 2021)
        let (ay_doc, ay_rep) =
            sync_zotero_citation_previews(&nature_doc, PreviewCiteStyle::AuthorYear).unwrap();
        assert_eq!(ay_rep.fields_updated, 3);
        let ay_idx = DocumentIndex::parse(&ay_doc).unwrap();
        assert!(validate_citations(&ay_doc, &ay_idx).is_ok());
        assert_eq!(ay_idx.fields[0].display_text, "(Smith & Coumou, 2024)");
        assert_eq!(
            ay_idx.fields[1].display_text,
            "(Smith & Coumou, 2024; Hu, 2018; Taylor et al., 2021)"
        );
        assert_eq!(
            ay_idx.fields[2].display_text,
            "(Smith & Coumou, 2024; Taylor et al., 2021)"
        );

        // Mutate cidC: append K2 and remove K1 -> left with K3 + K2
        let mut_res = mutate_zotero_citation_items(
            &ay_doc,
            "cidC",
            &[e2],
            &["K1".to_string()],
            &RunStyle::default(),
        )
        .unwrap();
        assert_eq!(mut_res.item_keys, vec!["K3", "K2"]);
        assert_eq!(mut_res.display_text, "(Taylor et al., 2021; Hu, 2018)");
        let m_idx = DocumentIndex::parse(&mut_res.updated_doc_xml).unwrap();
        assert!(validate_citations(&mut_res.updated_doc_xml, &m_idx).is_ok());
    }

    #[test]
    fn detects_track_changes_touching_zotero_fields() {
        let e1 = sample_entry("K1", &["Smith"], "2024");
        let f1 = ZoteroLiveBuilder::build_field_xml("cid1", &[e1], "1", true).unwrap();
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:ins w:id="5" w:author="Reviewer" w:date="2026-11-30T00:00:00Z">{f1}</w:ins></w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(&doc).unwrap();
        let hazards = detect_zotero_track_changes_hazards(&doc, &idx);
        assert_eq!(hazards.len(), 1);
        assert_eq!(hazards[0].citation_id.as_deref(), Some("cid1"));
    }

    #[test]
    fn format_author_year_and_mutate_specs_preserve_untouched_attrs() {
        let e1 = sample_entry("K1", &["Smith"], "2024");
        let e2 = sample_entry("K2", &["Hu"], "2018");

        let field = ZoteroLiveBuilder::build_field_xml_with_specs(
            "cidRich",
            &[ResolvedCitationItem {
                entry: e1.clone(),
                spec: CitationItemSpec {
                    key: "K1".to_string(),
                    locator: Some("12".to_string()),
                    label: Some("page".to_string()),
                    prefix: Some("see ".to_string()),
                    suffix: Some("; cf. Fig. 2".to_string()),
                    suppress_author: true,
                },
            }],
            "(see 2024, p. 12; cf. Fig. 2)",
            false,
            &RunStyle::default(),
        )
        .unwrap();
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{field}</w:p></w:body></w:document>"#
        );

        // Append K2 with chapter locator while preserving K1's attributes untouched
        let mutated = mutate_zotero_citation_items_with_specs(
            &doc,
            "cidRich",
            &[ResolvedCitationItem {
                entry: e2,
                spec: CitationItemSpec {
                    key: "K2".to_string(),
                    locator: Some("3".to_string()),
                    label: Some("chapter".to_string()),
                    prefix: None,
                    suffix: None,
                    suppress_author: false,
                },
            }],
            &[],
            &[],
            &RunStyle::default(),
        )
        .unwrap();
        assert_eq!(
            mutated.display_text,
            "(see 2024, p. 12; cf. Fig. 2; Hu, 2018, chap. 3)"
        );

        let idx2 = DocumentIndex::parse(&mutated.updated_doc_xml).unwrap();
        assert!(validate_citations(&mutated.updated_doc_xml, &idx2).is_ok());

        // Update K2 attributes in-place via update_specs while K1 stays untouched
        let updated = mutate_zotero_citation_items_with_specs(
            &mutated.updated_doc_xml,
            "cidRich",
            &[],
            &[],
            &[CitationItemSpec {
                key: "K2".to_string(),
                locator: Some("45".to_string()),
                label: Some("section".to_string()),
                prefix: None,
                suffix: None,
                suppress_author: true,
            }],
            &RunStyle::default(),
        )
        .unwrap();
        assert_eq!(
            updated.display_text,
            "(see 2024, p. 12; cf. Fig. 2; 2018, sec. 45)"
        );

        // Also verify BibTeX URN URIs (`urn:wordx:bibtex:<key>`) match bare citation keys
        let bib_entry = BibEntry {
            key: "Smith2024".to_string(),
            uri: "urn:wordx:bibtex:Smith2024".to_string(),
            title: "Adaptive".to_string(),
            first_author: "Smith".to_string(),
            year: "2024".to_string(),
            csl_json: json!({
                "id": "urn:wordx:bibtex:Smith2024",
                "type": "article-journal",
                "author": [{ "family": "Smith" }],
                "issued": { "date-parts": [[2024]] }
            }),
        };
        let bib_field = ZoteroLiveBuilder::build_field_xml_with_specs(
            "cidBib",
            &[ResolvedCitationItem {
                entry: bib_entry,
                spec: CitationItemSpec {
                    key: "Smith2024".to_string(),
                    locator: Some("7".to_string()),
                    label: Some("section".to_string()),
                    prefix: None,
                    suffix: None,
                    suppress_author: true,
                },
            }],
            "(2024, sec. 7)",
            false,
            &RunStyle::default(),
        )
        .unwrap();
        let bib_doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{bib_field}</w:p></w:body></w:document>"#
        );
        let bib_upd = mutate_zotero_citation_items_with_specs(
            &bib_doc,
            "cidBib",
            &[],
            &[],
            &[CitationItemSpec {
                key: "Smith2024".to_string(),
                prefix: Some("cf.".to_string()),
                ..Default::default()
            }],
            &RunStyle::default(),
        )
        .unwrap();
        assert_eq!(bib_upd.display_text, "(cf. 2024, sec. 7)");
    }

    fn rich_entry(
        key: &str,
        csl_type: &str,
        title: &str,
        authors: &[(&str, &str)],
        container: &str,
        year: &str,
        volume: &str,
        issue: &str,
        page: &str,
    ) -> BibEntry {
        let author_json: Vec<Value> = authors
            .iter()
            .map(|(f, g)| {
                if g.is_empty() {
                    json!({ "family": f })
                } else {
                    json!({ "family": f, "given": g })
                }
            })
            .collect();
        BibEntry {
            key: key.to_string(),
            uri: format!("http://zotero.org/users/999/items/{key}"),
            title: title.to_string(),
            first_author: authors
                .first()
                .map(|a| a.0)
                .unwrap_or("Unknown")
                .to_string(),
            year: year.to_string(),
            csl_json: json!({
                "id": key,
                "type": csl_type,
                "title": title,
                "author": author_json,
                "container-title": container,
                "volume": volume,
                "issue": issue,
                "page": page,
                "issued": { "date-parts": [[year.parse::<i64>().unwrap_or(2024)]] }
            }),
        }
    }

    #[test]
    fn syncs_gbt7714_numeric_ieee_and_bibliography_preview() {
        let e1 = rich_entry(
            "ZH1",
            "article-journal",
            "大气环流变化",
            &[("张", "三"), ("李", "四")],
            "气象学报",
            "2024",
            "82",
            "1",
            "10-20",
        );
        let e2 = rich_entry(
            "BK2",
            "book",
            "Climate Dynamics",
            &[("Smith", "Alice")],
            "Springer",
            "2022",
            "",
            "",
            "",
        );
        let e3 = rich_entry(
            "CF3",
            "paper-conference",
            "Neural Weather",
            &[("Smith", "Alice"), ("Jones", "Bob"), ("Lee", "Carol")],
            "ICML",
            "2023",
            "",
            "",
            "100-108",
        );

        let f1 = ZoteroLiveBuilder::build_field_xml("cid1", &[e1.clone()], "?", false).unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml(
            "cid2",
            &[e1.clone(), e2.clone(), e3.clone()],
            "?",
            false,
        )
        .unwrap();
        let f3 = ZoteroLiveBuilder::build_field_xml("cid3", &[e1.clone(), e3.clone()], "?", false)
            .unwrap();
        let bib = build_zotero_bib_field_xml(&RunStyle::default());

        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>A</w:t></w:r>{f1}<w:r><w:t xml:space="preserve"> B</w:t></w:r>{f2}<w:r><w:t xml:space="preserve"> C</w:t></w:r>{f3}</w:p><w:p>{bib}</w:p></w:body></w:document>"#
        );

        // GB/T 7714-2015 numeric + bibliography preview
        let (gbt_doc, gbt_rep) =
            sync_zotero_citation_previews_with_opts(&doc, PreviewCiteStyle::Gbt7714Numeric, true)
                .unwrap();
        assert_eq!(gbt_rep.fields_updated, 3);
        assert_eq!(gbt_rep.bib_entries_updated, 3);
        let g_idx = DocumentIndex::parse(&gbt_doc).unwrap();
        assert!(validate_citations(&gbt_doc, &g_idx).is_ok());
        assert_eq!(g_idx.fields[0].display_text, "[1]");
        assert_eq!(g_idx.fields[1].display_text, "[1\u{2013}3]");
        assert_eq!(g_idx.fields[2].display_text, "[1,3]");
        assert!(gbt_doc.contains("[J]"));
        assert!(gbt_doc.contains("[M]"));
        assert!(gbt_doc.contains("[C]"));
        assert!(!gbt_doc.contains("<w:br/>"));
        assert_eq!(g_idx.paragraphs.len(), 4);

        // Re-running is a clean no-op
        let (_, gbt_noop) = sync_zotero_citation_previews_with_opts(
            &gbt_doc,
            PreviewCiteStyle::Gbt7714Numeric,
            true,
        )
        .unwrap();
        assert_eq!(gbt_noop.fields_updated, 0);
        assert_eq!(gbt_noop.bib_entries_updated, 0);

        // IEEE numeric (non-superscript, [1], [1]–[3], [1], [3])
        let (ieee_doc, ieee_rep) =
            sync_zotero_citation_previews_with_opts(&gbt_doc, PreviewCiteStyle::IeeeNumeric, true)
                .unwrap();
        assert_eq!(ieee_rep.fields_updated, 3);
        assert_eq!(ieee_rep.bib_entries_updated, 3);
        let i_idx = DocumentIndex::parse(&ieee_doc).unwrap();
        assert!(validate_citations(&ieee_doc, &i_idx).is_ok());
        assert!(!ieee_doc.contains("<w:br/>"));
        assert_eq!(i_idx.paragraphs.len(), 4);
        assert_eq!(i_idx.fields[0].display_text, "[1]");
        assert_eq!(i_idx.fields[1].display_text, "[1]\u{2013}[3]");
        assert_eq!(i_idx.fields[2].display_text, "[1], [3]");
        assert!(
            !i_idx.fields[0]
                .full_span
                .slice(&ieee_doc)
                .contains("superscript")
        );
        assert!(ieee_doc.contains("vol. 82"));
    }

    #[test]
    fn syncs_gbt7714_author_year_cjk_and_apa7_disambiguation() {
        let zh_two = rich_entry(
            "ZH2",
            "article-journal",
            "东亚季风",
            &[("张", "三"), ("李", "四")],
            "科学通报",
            "2024",
            "69",
            "",
            "1-8",
        );
        let zh_three = rich_entry(
            "ZH3",
            "thesis",
            "热带辐合带",
            &[("王", "五"), ("赵", "六"), ("孙", "七")],
            "清华大学",
            "2023",
            "",
            "",
            "",
        );
        let smith_b = rich_entry(
            "SMB",
            "article-journal",
            "Zonal Winds",
            &[("Smith", "Jane")],
            "J. Climate",
            "2024",
            "37",
            "4",
            "200-215",
        );
        let smith_a = rich_entry(
            "SMA",
            "webpage",
            "Arctic Amplification Dataset",
            &[("Smith", "Jane")],
            "Zenodo",
            "2024",
            "",
            "",
            "",
        );
        let pair_two = rich_entry(
            "SJ",
            "report",
            "Climate Report",
            &[("Smith", "Jane"), ("Jones", "Bob")],
            "WMO",
            "2022",
            "",
            "",
            "",
        );

        let f1 = ZoteroLiveBuilder::build_field_xml(
            "cidZH",
            &[zh_two.clone(), zh_three.clone()],
            "?",
            false,
        )
        .unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml(
            "cidEn",
            &[smith_b.clone(), smith_a.clone(), pair_two.clone()],
            "?",
            false,
        )
        .unwrap();
        let bib = build_zotero_bib_field_xml(&RunStyle::default());

        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{f1}{f2}</w:p><w:p>{bib}</w:p></w:body></w:document>"#
        );

        // GB/T 7714 author-year: CJK uses ", " + "等", Latin uses "&" / "et al."
        let (gbt_ay_doc, gbt_ay_rep) = sync_zotero_citation_previews_with_opts(
            &doc,
            PreviewCiteStyle::Gbt7714AuthorYear,
            true,
        )
        .unwrap();
        assert_eq!(gbt_ay_rep.fields_updated, 2);
        assert_eq!(gbt_ay_rep.bib_entries_updated, 5);
        let g_idx = DocumentIndex::parse(&gbt_ay_doc).unwrap();
        assert!(validate_citations(&gbt_ay_doc, &g_idx).is_ok());
        assert_eq!(
            g_idx.fields[0].display_text,
            "(张三, 李四, 2024; 王五 等, 2023)"
        );
        assert!(gbt_ay_doc.contains("[D]"));
        assert!(gbt_ay_doc.contains("[EB/OL]"));
        assert!(gbt_ay_doc.contains("[R]"));

        // APA 7th: 2024a / 2024b disambiguation by title + "&"
        let (apa_doc, apa_rep) =
            sync_zotero_citation_previews_with_opts(&doc, PreviewCiteStyle::Apa7, true).unwrap();
        assert_eq!(apa_rep.fields_updated, 2);
        assert_eq!(apa_rep.bib_entries_updated, 5);
        let a_idx = DocumentIndex::parse(&apa_doc).unwrap();
        assert!(validate_citations(&apa_doc, &a_idx).is_ok());
        assert_eq!(
            a_idx.fields[1].display_text,
            "(Smith, 2024b, 2024a; Smith & Jones, 2022)"
        );
        assert!(apa_doc.contains("Smith, J. (2024a). Arctic Amplification Dataset."));
        assert!(apa_doc.contains("Smith, J. (2024b). Zonal Winds."));
    }

    #[test]
    fn merges_explicit_fields_preserving_attrs_deduplicating_and_rejecting_cross_para() {
        let mut e1 = sample_entry("K1", &["Smith"], "2024");
        e1.csl_json["DOI"] = json!("10.1038/s41558-024-0001-x");
        let mut e1_dup_doi = sample_entry("K1_DUP", &["Smith"], "2024");
        e1_dup_doi.csl_json["DOI"] = json!("https://doi.org/10.1038/S41558-024-0001-X");
        let e2 = sample_entry("K2", &["Hu"], "2018");

        let f1 = ZoteroLiveBuilder::build_field_xml("cid1", &[e1], "1", true).unwrap();
        let f2 =
            ZoteroLiveBuilder::build_field_xml("cid2", &[e1_dup_doi, e2], "1,2", true).unwrap();
        let f_other = ZoteroLiveBuilder::build_field_xml(
            "cid3",
            &[sample_entry("K3", &["Lee"], "2020")],
            "3",
            true,
        )
        .unwrap();

        let doc_raw = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Finding</w:t></w:r>{f1}<w:r><w:t xml:space="preserve">, </w:t></w:r>{f2}<w:r><w:t>.</w:t></w:r></w:p><w:p><w:r><w:t>Next</w:t></w:r>{f_other}</w:p></w:body></w:document>"#
        );

        // Attach locator/prefix/suppress-author onto K2 inside cid2 before merging
        let mutated = mutate_zotero_citation_items_with_specs(
            &doc_raw,
            "cid2",
            &[],
            &[],
            &[CitationItemSpec {
                key: "K2".to_string(),
                locator: Some("45-48".to_string()),
                label: Some("page".to_string()),
                prefix: Some("see ".to_string()),
                suffix: None,
                suppress_author: true,
            }],
            &RunStyle::default(),
        )
        .unwrap()
        .updated_doc_xml;

        // Cross-paragraph merge MUST fail cleanly
        let cross_err = merge_zotero_citation_fields(
            &mutated,
            &CiteMergeOptions {
                field_ids: vec!["cid1".to_string(), "cid3".to_string()],
                adjacent: false,
                style_mode: Some(PreviewCiteStyle::NatureNumeric),
            },
        );
        assert!(cross_err.is_err());

        // Same-paragraph merge by citationID preserves locator/prefix/suppress-author & dedups DOI
        let (merged_doc, rep) = merge_zotero_citation_fields(
            &mutated,
            &CiteMergeOptions {
                field_ids: vec!["cid1".to_string(), "cid2".to_string()],
                adjacent: false,
                style_mode: Some(PreviewCiteStyle::NatureNumeric),
            },
        )
        .unwrap();
        assert_eq!(rep.groups_merged, 1);
        assert_eq!(rep.fields_absorbed, 1);
        assert_eq!(rep.duplicates_removed, 1);
        assert_eq!(rep.groups[0].item_count_before, 3);
        assert_eq!(rep.groups[0].item_count_after, 2);
        assert_eq!(rep.groups[0].display_text, "1; see 2, p. 45-48");

        let idx = DocumentIndex::parse(&merged_doc).unwrap();
        assert!(validate_citations(&merged_doc, &idx).is_ok());
        assert_eq!(idx.fields.len(), 2); // merged field + cid3
        assert!(!merged_doc.contains("cid2"));
        assert!(!merged_doc.contains(r#">,</w:t>"#));
        assert!(!merged_doc.contains(r#">, </w:t>"#));
        let json_slice = extract_zotero_json_slice(&idx.fields[0].instr_text).unwrap();
        let val: Value = serde_json::from_str(json_slice).unwrap();
        let items = val["citationItems"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[1]["locator"], "45-48");
        assert_eq!(items[1]["label"], "page");
        assert_eq!(items[1]["prefix"], "see ");
        assert_eq!(items[1]["suppress-author"], true);
    }

    #[test]
    fn merges_adjacent_citation_runs_and_preserves_prose_separated_fields() {
        let e1 = sample_entry("K1", &["Smith"], "2024");
        let e2 = sample_entry("K2", &["Hu"], "2018");
        let e3 = sample_entry("K3", &["Lee"], "2020");
        let e4 = sample_entry("K4", &["Wang"], "2021");

        let f1 = ZoteroLiveBuilder::build_field_xml("c1", &[e1.clone()], "1", true).unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml("c2", &[e2, e3], "2–3", true).unwrap();
        let f3 = ZoteroLiveBuilder::build_field_xml("c3", &[e1], "1", true).unwrap();
        let f4 = ZoteroLiveBuilder::build_field_xml("c4", &[e4], "4", true).unwrap();

        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>See </w:t></w:r>{f1}<w:r><w:t xml:space="preserve">, </w:t></w:r>{f2}<w:r><w:t xml:space="preserve"> and </w:t></w:r>{f3}<w:r><w:t>;</w:t></w:r>{f4}<w:r><w:t>.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#,
            ),
            f1 = f1,
            f2 = f2,
            f3 = f3,
            f4 = f4,
        );

        let (merged_doc, rep) = merge_zotero_citation_fields(
            &doc,
            &CiteMergeOptions {
                field_ids: Vec::new(),
                adjacent: true,
                style_mode: Some(PreviewCiteStyle::NatureNumeric),
            },
        )
        .unwrap();

        assert_eq!(rep.groups_merged, 2);
        assert_eq!(rep.fields_absorbed, 2);
        assert_eq!(rep.groups[0].display_text, "1\u{2013}3");
        assert_eq!(rep.groups[1].display_text, "1,4");

        let idx = DocumentIndex::parse(&merged_doc).unwrap();
        assert!(validate_citations(&merged_doc, &idx).is_ok());
        assert_eq!(idx.fields.len(), 2);
        assert_eq!(idx.fields[0].display_text, "1\u{2013}3");
        assert_eq!(idx.fields[1].display_text, "1,4");
        assert!(merged_doc.contains(" and "));
    }

    #[test]
    fn multi_para_zotero_bibl_preserves_ppr_display_run_style_snaptogrid_and_bilingual_gbt7714() {
        let mut zh_entry = rich_entry(
            "ZH1",
            "article-journal",
            "实验样本稳定性分析",
            &[("张", "三"), ("李", "四")],
            "物理学报",
            "2024",
            "73",
            "4",
            "100-108",
        );
        zh_entry.csl_json["note"] = json!(
            "original-author: Zhang San, Li Si\noriginal-title: Experimental sample stability analysis\noriginal-container-title: Acta Physica Sinica"
        );
        let en_entry = rich_entry(
            "EN2",
            "article-journal",
            "Adaptive Solver Convergence",
            &[("Smith", "Alice")],
            "Journal of Computing",
            "2023",
            "12",
            "2",
            "45-58",
        );

        let f1 = ZoteroLiveBuilder::build_field_xml("cidZ1", &[zh_entry], "[1]", false).unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml("cidZ2", &[en_entry], "[2]", false).unwrap();

        let multi_bibl = concat!(
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/><w:spacing w:line="312" w:lineRule="exact"/><w:ind w:hanging="420"/><w:pPrChange w:id="99" w:author="OldEd" w:date="2026-01-01T00:00:00Z"><w:pPr/></w:pPrChange></w:pPr>"#,
            r#"<w:r><w:rPr><w:sz w:val="15"/><w:vertAlign w:val="superscript"/></w:rPr><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL {"uncited":[]} CSL_BIBLIOGRAPHY </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="SimSun" w:hAnsi="Times New Roman"/><w:sz w:val="21"/></w:rPr><w:t>[1] Stale 1</w:t></w:r></w:p>"#,
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/><w:spacing w:line="312" w:lineRule="exact"/><w:ind w:hanging="420"/></w:pPr>"#,
            r#"<w:r><w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="SimSun" w:hAnsi="Times New Roman"/><w:sz w:val="21"/></w:rPr><w:t>[2] Stale 2</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        );

        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Body </w:t></w:r>{f1}<w:r><w:t xml:space="preserve"> and </w:t></w:r>{f2}</w:p>"#,
                r#"{bib}"#,
                r#"<w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr></w:body></w:document>"#
            ),
            f1 = f1,
            f2 = f2,
            bib = multi_bibl,
        );

        let (updated, rep) = sync_zotero_citation_previews_with_options(
            &doc,
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: true,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(rep.bib_entries_updated, 2);
        // Must preserve <w:pStyle w:val="Bibliography"/> + hanging indent on every bibliography paragraph,
        // NOT duplicate <w:pPrChange> onto newly emitted paragraphs, and inject <w:snapToGrid w:val="0"/>.
        assert_eq!(
            updated
                .matches(r#"<w:pStyle w:val="Bibliography"/>"#)
                .count(),
            2
        );
        assert_eq!(updated.matches(r#"<w:ind w:hanging="420"/>"#).count(), 2);
        assert_eq!(updated.matches(r#"<w:snapToGrid w:val="0"/>"#).count(), 2);
        assert_eq!(updated.matches("<w:pPrChange").count(), 1);
        // Visible display run uses 21 half-pt (10.5pt) from display run, NOT 15 half-pt superscript begin run!
        assert!(updated.contains(r#"<w:sz w:val="21"/>"#));
        assert!(!updated.contains(r#"<w:rPr><w:rFonts w:ascii="Times New Roman" w:eastAsia="SimSun" w:hAnsi="Times New Roman" w:cs="Times New Roman"/><w:sz w:val="15"/>"#));
        assert!(updated.contains(
            "Experimental sample stability analysis[J]. Acta Physica Sinica, 2024, 73(4): 100-108."
        ));
        assert!(updated.contains("Zhang San, Li Si."));
        assert!(updated.contains(
            "[2] SMITH A. Adaptive Solver Convergence[J]. Journal of Computing, 2023, 12(2): 45-58."
        ));

        let idx = DocumentIndex::parse(&updated).unwrap();
        assert!(validate_citations(&updated, &idx).is_ok());
        assert_eq!(idx.paragraphs.len(), 3);
    }

    #[test]
    fn sync_in_parts_with_styles_xml_inserts_bibliography_snaptogrid_in_ct_style_order() {
        let e1 = sample_entry("K1", &["Smith"], "2024");
        let f1 = ZoteroLiveBuilder::build_field_xml("cidS1", &[e1], "[1]", false).unwrap();
        let bibl = build_zotero_bib_field_xml(&RunStyle::default());
        let doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Ref </w:t></w:r>{f1}</w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr>{bibl}</w:p>"#,
                r#"<w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr></w:body></w:document>"#,
            ),
            f1 = f1,
            bibl = bibl,
        );
        let styles = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="Bibliography"><w:name w:val="Bibliography"/><w:basedOn w:val="Normal"/><w:rPr><w:sz w:val="21"/></w:rPr></w:style>"#,
            r#"</w:styles>"#,
        );

        let (updated_parts, _) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &doc), ("word/styles.xml", styles)],
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: false,
                ..Default::default()
            },
        )
        .unwrap();

        let updated_styles = updated_parts
            .iter()
            .find(|(p, _)| p == "word/styles.xml")
            .map(|(_, s)| s.as_str())
            .expect("word/styles.xml should be patched");
        let name_pos = updated_styles.find("<w:name").unwrap();
        let based_pos = updated_styles.find("<w:basedOn").unwrap();
        let ppr_pos = updated_styles
            .find(r#"<w:pPr><w:snapToGrid w:val="0"/></w:pPr>"#)
            .unwrap();
        let rpr_pos = updated_styles.find("<w:rPr>").unwrap();
        assert!(name_pos < based_pos && based_pos < ppr_pos && ppr_pos < rpr_pos);
    }

    #[test]
    fn apa_disambiguates_multi_author_teams_and_collapses_same_author_clusters() {
        let mut t1 = sample_entry("T1", &["Smith", "Jones", "Lee"], "2024");
        t1.title = "Alpha Model".to_string();
        t1.csl_json["title"] = json!("Alpha Model");
        let mut t1b = sample_entry("T1B", &["Smith", "Jones", "Lee"], "2024");
        t1b.title = "Zeta Model".to_string();
        t1b.csl_json["title"] = json!("Zeta Model");
        let t2 = sample_entry("T2", &["Smith", "Brown", "White"], "2024");

        let t3 = sample_entry("T3", &["Smith", "Jones", "Lee", "Kim"], "2023");
        let t4 = sample_entry("T4", &["Smith", "Jones", "Adams", "Brown"], "2023");

        let s20 = sample_entry("S20", &["Smith"], "2020");
        let s21 = sample_entry("S21", &["Smith"], "2021");

        let f_teams =
            ZoteroLiveBuilder::build_field_xml("cTeams", &[t1.clone(), t2.clone()], "?", false)
                .unwrap();
        let f_same_team =
            ZoteroLiveBuilder::build_field_xml("cSameTeam", &[t1, t1b], "?", false).unwrap();
        let f_deep = ZoteroLiveBuilder::build_field_xml("cDeep", &[t3, t4], "?", false).unwrap();
        let f_collapse = ZoteroLiveBuilder::build_field_xml(
            "cCollapse",
            &[s20.clone(), s21.clone()],
            "?",
            false,
        )
        .unwrap();
        let f_blocked = ZoteroLiveBuilder::build_field_xml_with_specs(
            "cBlocked",
            &[
                ResolvedCitationItem {
                    entry: s20.clone(),
                    spec: CitationItemSpec {
                        key: "S20".to_string(),
                        ..Default::default()
                    },
                },
                ResolvedCitationItem {
                    entry: s21.clone(),
                    spec: CitationItemSpec {
                        key: "S21".to_string(),
                        prefix: Some("cf. ".to_string()),
                        ..Default::default()
                    },
                },
            ],
            "?",
            false,
            &RunStyle::default(),
        )
        .unwrap();
        let f_suppressed = ZoteroLiveBuilder::build_field_xml_with_specs(
            "cSupp",
            &[
                ResolvedCitationItem {
                    entry: s20,
                    spec: CitationItemSpec {
                        key: "S20".to_string(),
                        ..Default::default()
                    },
                },
                ResolvedCitationItem {
                    entry: s21,
                    spec: CitationItemSpec {
                        key: "S21".to_string(),
                        suppress_author: true,
                        ..Default::default()
                    },
                },
            ],
            "?",
            false,
            &RunStyle::default(),
        )
        .unwrap();

        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{f_teams}{f_same_team}{f_deep}{f_collapse}{f_blocked}{f_suppressed}</w:p></w:body></w:document>"#
        );

        let (updated, _) = sync_zotero_citation_previews(&doc, PreviewCiteStyle::Apa7).unwrap();
        let idx = DocumentIndex::parse(&updated).unwrap();
        assert!(validate_citations(&updated, &idx).is_ok());
        assert_eq!(
            idx.fields[0].display_text,
            "(Smith, Jones, et al., 2024a; Smith, Brown, et al., 2024)"
        );
        assert_eq!(
            idx.fields[1].display_text,
            "(Smith, Jones, et al., 2024a, 2024b)"
        );
        assert_eq!(
            idx.fields[2].display_text,
            "(Smith, Jones, Lee, et al., 2023; Smith, Jones, Adams, et al., 2023)"
        );
        assert_eq!(idx.fields[3].display_text, "(Smith, 2020, 2021)");
        assert_eq!(idx.fields[4].display_text, "(Smith, 2020; cf. Smith, 2021)");
        assert_eq!(idx.fields[5].display_text, "(Smith, 2020; 2021)");
    }

    #[test]
    fn numeric_styles_preserve_prefix_label_locator_and_suffix() {
        let e1 = sample_entry("N1", &["Smith"], "2020");
        let e2 = sample_entry("N2", &["Taylor"], "2021");

        let f1 = ZoteroLiveBuilder::build_field_xml_with_specs(
            "cLoc1",
            &[ResolvedCitationItem {
                entry: e1.clone(),
                spec: CitationItemSpec {
                    key: "N1".to_string(),
                    locator: Some("42".to_string()),
                    label: Some("page".to_string()),
                    ..Default::default()
                },
            }],
            "?",
            true,
            &RunStyle::default(),
        )
        .unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml_with_specs(
            "cLoc2",
            &[ResolvedCitationItem {
                entry: e2.clone(),
                spec: CitationItemSpec {
                    key: "N2".to_string(),
                    prefix: Some("see ".to_string()),
                    label: Some("section".to_string()),
                    locator: Some("3".to_string()),
                    ..Default::default()
                },
            }],
            "?",
            true,
            &RunStyle::default(),
        )
        .unwrap();
        let f3 = ZoteroLiveBuilder::build_field_xml_with_specs(
            "cSfx3",
            &[ResolvedCitationItem {
                entry: e1.clone(),
                spec: CitationItemSpec {
                    key: "N1".to_string(),
                    locator: Some("5".to_string()),
                    suffix: Some(", Fig. 2".to_string()),
                    ..Default::default()
                },
            }],
            "?",
            true,
            &RunStyle::default(),
        )
        .unwrap();
        let f4 = ZoteroLiveBuilder::build_field_xml("cPlain4", &[e1, e2], "?", true).unwrap();

        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{f1}{f2}{f3}{f4}</w:p></w:body></w:document>"#
        );

        let (gbt_doc, _) =
            sync_zotero_citation_previews(&doc, PreviewCiteStyle::Gbt7714Numeric).unwrap();
        let g_idx = DocumentIndex::parse(&gbt_doc).unwrap();
        assert_eq!(g_idx.fields[0].display_text, "[1, p. 42]");
        assert_eq!(g_idx.fields[1].display_text, "[see 2, sec. 3]");
        assert_eq!(g_idx.fields[2].display_text, "[1, p. 5, Fig. 2]");
        assert_eq!(g_idx.fields[3].display_text, "[1,2]");

        let (ieee_doc, _) =
            sync_zotero_citation_previews(&doc, PreviewCiteStyle::IeeeNumeric).unwrap();
        let i_idx = DocumentIndex::parse(&ieee_doc).unwrap();
        assert_eq!(i_idx.fields[0].display_text, "[1, p. 42]");
        assert_eq!(i_idx.fields[1].display_text, "[see 2, sec. 3]");
        assert_eq!(i_idx.fields[2].display_text, "[1, p. 5, Fig. 2]");
        assert_eq!(i_idx.fields[3].display_text, "[1], [2]");

        let (nat_doc, _) =
            sync_zotero_citation_previews(&doc, PreviewCiteStyle::NatureNumeric).unwrap();
        let n_idx = DocumentIndex::parse(&nat_doc).unwrap();
        assert_eq!(n_idx.fields[0].display_text, "1, p. 42");
        assert_eq!(n_idx.fields[1].display_text, "see 2, sec. 3");
        assert_eq!(n_idx.fields[2].display_text, "1, p. 5, Fig. 2");
        assert_eq!(n_idx.fields[3].display_text, "1,2");
    }

    #[test]
    fn gbt7714_et_al_avoids_double_period_and_parses_repeated_original_author_family_given() {
        let en_four = rich_entry(
            "EN4",
            "article-journal",
            "Global Climate Modeling",
            &[
                ("Smith", "Alice"),
                ("Jones", "Bob"),
                ("Lee", "Carol"),
                ("Kim", "David"),
            ],
            "Nature Climate",
            "2024",
            "14",
            "2",
            "10-20",
        );

        let mut zh_two = rich_entry(
            "ZH2",
            "article-journal",
            "双语两作者测试",
            &[("张", "三"), ("李", "四")],
            "科学通报",
            "2024",
            "69",
            "1",
            "1-8",
        );
        zh_two.csl_json["note"] = json!(concat!(
            "original-author: Zhang || San\n",
            "original-author: Li || Si\n",
            "original-title: Bilingual two-author test\n",
            "original-container-title: Chinese Science Bulletin",
        ));

        let mut zh_four = rich_entry(
            "ZH4",
            "article-journal",
            "双语多作者测试",
            &[("张", "三"), ("李", "四"), ("王", "五"), ("赵", "六")],
            "物理学报",
            "2023",
            "72",
            "5",
            "50-60",
        );
        zh_four.csl_json["note"] = json!(concat!(
            "original-author: Zhang || San\n",
            "original-author: Li || Si\n",
            "original-author: Wang || Wu\n",
            "original-author: Zhao || Liu\n",
            "original-title: Bilingual four-author test\n",
            "original-container-title: Acta Physica Sinica",
        ));

        let mut en_four_bilingual = rich_entry(
            "EN4B",
            "article-journal",
            "Regional Climate Modeling",
            &[
                ("Smith", "Alice"),
                ("Jones", "Bob"),
                ("Lee", "Carol"),
                ("Kim", "David"),
            ],
            "Nature Climate",
            "2024",
            "14",
            "2",
            "10-20",
        );
        en_four_bilingual.csl_json["original-author"] =
            json!("Smith || Alice, Jones || Bob, Lee || Carol, Kim || David");
        en_four_bilingual.csl_json["original-title"] = json!("Parallel comma-separated check");

        let mut en_four_fallback = rich_entry(
            "EN4F",
            "article-journal",
            "Oceanic Climate Modeling",
            &[
                ("Smith", "Alice"),
                ("Jones", "Bob"),
                ("Lee", "Carol"),
                ("Kim", "David"),
            ],
            "Nature Climate",
            "2024",
            "14",
            "2",
            "10-20",
        );
        en_four_fallback.csl_json["original-title"] =
            json!("Parallel fallback without orig author");

        let mut zh_single = rich_entry(
            "ZH1S",
            "article-journal",
            "单作者测试",
            &[("陈", "一")],
            "科学通报",
            "2024",
            "69",
            "2",
            "9-12",
        );
        zh_single.csl_json["extra"] = json!(
            "original-author: Chen || Yi\noriginal-title: Single original author test\noriginal-container-title: Chinese Science Bulletin"
        );

        let f1 = ZoteroLiveBuilder::build_field_xml(
            "cidB1",
            &[
                en_four,
                zh_two,
                zh_four,
                en_four_bilingual,
                en_four_fallback,
                zh_single,
            ],
            "?",
            false,
        )
        .unwrap();
        let bib = build_zotero_bib_field_xml(&RunStyle::default());
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{f1}</w:p><w:p>{bib}</w:p></w:body></w:document>"#
        );

        let (num_doc, num_rep) = sync_zotero_citation_previews_with_options(
            &doc,
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(num_rep.bib_entries_updated, 6);
        let num_idx = DocumentIndex::parse(&num_doc).unwrap();
        assert!(validate_citations(&num_doc, &num_idx).is_ok());
        let num_bib = &num_idx.fields[1].display_text;
        assert!(!num_bib.contains(".."));
        assert!(!num_bib.contains("||"));
        assert!(num_bib.contains(
            "[1] SMITH A, JONES B, LEE C, et al. Global Climate Modeling[J]. Nature Climate, 2024, 14(2): 10-20."
        ));
        assert!(num_bib.contains(
            "(ZHANG S, LI S. Bilingual two-author test[J]. Chinese Science Bulletin, 2024, 69(1): 1-8.)"
        ));
        assert!(num_bib.contains(
            "(ZHANG S, LI S, WANG W, et al. Bilingual four-author test[J]. Acta Physica Sinica, 2023, 72(5): 50-60.)"
        ));
        assert!(num_bib.contains(
            "(SMITH A, JONES B, LEE C, et al. Parallel comma-separated check[J]. Nature Climate, 2024, 14(2): 10-20.)"
        ));
        assert!(num_bib.contains(
            "(SMITH A, JONES B, LEE C, et al. Parallel fallback without orig author[J]. Nature Climate, 2024, 14(2): 10-20.)"
        ));
        assert!(num_bib.contains(
            "(CHEN Y. Single original author test[J]. Chinese Science Bulletin, 2024, 69(2): 9-12.)"
        ));

        let (ay_doc, ay_rep) = sync_zotero_citation_previews_with_options(
            &doc,
            PreviewCiteStyle::Gbt7714AuthorYear,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(ay_rep.bib_entries_updated, 6);
        let ay_idx = DocumentIndex::parse(&ay_doc).unwrap();
        assert!(validate_citations(&ay_doc, &ay_idx).is_ok());
        let ay_bib = &ay_idx.fields[1].display_text;
        assert!(!ay_bib.contains(".."));
        assert!(!ay_bib.contains("||"));
        assert!(ay_bib.contains(
            "SMITH A, JONES B, LEE C, et al., 2024a. Global Climate Modeling[J]. Nature Climate, 14(2): 10-20."
        ));
        assert!(ay_bib.contains(
            "(ZHANG S, LI S, 2024. Bilingual two-author test[J]. Chinese Science Bulletin, 69(1): 1-8.)"
        ));
        assert!(ay_bib.contains(
            "(ZHANG S, LI S, WANG W, et al., 2023. Bilingual four-author test[J]. Acta Physica Sinica, 72(5): 50-60.)"
        ));
        assert!(ay_bib.contains(
            "(CHEN Y, 2024. Single original author test[J]. Chinese Science Bulletin, 69(2): 9-12.)"
        ));
        assert!(ay_bib.contains(
            "(SMITH A, JONES B, LEE C, et al., 2024b. Parallel fallback without orig author[J]. Nature Climate, 14(2): 10-20.)"
        ));
        assert!(ay_bib.contains(
            "(SMITH A, JONES B, LEE C, et al., 2024c. Parallel comma-separated check[J]. Nature Climate, 14(2): 10-20.)"
        ));
    }

    #[test]
    fn single_para_zotero_bibl_expands_to_multi_para_and_is_idempotent() {
        let e1 = rich_entry(
            "SP1",
            "article-journal",
            "First Synthetic Study",
            &[("Alpha", "Ann")],
            "Synthetic Journal",
            "2021",
            "10",
            "1",
            "1-10",
        );
        let e2 = rich_entry(
            "SP2",
            "article-journal",
            "Second Synthetic Study",
            &[("Beta", "Ben")],
            "Synthetic Journal",
            "2022",
            "11",
            "2",
            "11-20",
        );
        let e3 = rich_entry(
            "SP3",
            "article-journal",
            "Third Synthetic Study",
            &[("Gamma", "Gia")],
            "Synthetic Journal",
            "2023",
            "12",
            "3",
            "21-30",
        );

        let f_single =
            ZoteroLiveBuilder::build_field_xml("cidSP1", std::slice::from_ref(&e1), "[1]", false)
                .unwrap();
        let bibl = build_zotero_bib_field_xml(&RunStyle::default());
        let host_ppr = concat!(
            r#"<w:pPr><w:pStyle w:val="Bibliography"/><w:spacing w:line="312" w:lineRule="exact"/>"#,
            r#"<w:ind w:hanging="420"/><w:pPrChange w:id="12" w:author="Editor" w:date="2026-01-01T00:00:00Z"><w:pPr/></w:pPrChange></w:pPr>"#,
        );

        // Single entry stays single-paragraph with zero <w:br/>
        let doc_one = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Body </w:t></w:r>{f_single}</w:p>"#,
                r#"<w:p>{host_ppr}{bibl}</w:p>"#,
                r#"<w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr></w:body></w:document>"#,
            ),
            f_single = f_single,
            host_ppr = host_ppr,
            bibl = bibl,
        );
        let (one_updated, one_rep) = sync_zotero_citation_previews_with_options(
            &doc_one,
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(one_rep.bib_entries_updated, 1);
        assert!(!one_updated.contains("<w:br/>"));
        let one_idx = DocumentIndex::parse(&one_updated).unwrap();
        assert!(validate_citations(&one_updated, &one_idx).is_ok());
        assert_eq!(one_idx.paragraphs.len(), 2);
        assert_eq!(one_idx.fields[1].para_idx, one_idx.fields[1].end_para_idx);

        // Multi-entry single-para host expands to one <w:p> per entry
        let f_multi =
            ZoteroLiveBuilder::build_field_xml("cidSP3", &[e1, e2, e3], "?", false).unwrap();
        let doc_multi = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:r><w:t>Body </w:t></w:r>{f_multi}</w:p>"#,
                r#"<w:p>{host_ppr}{bibl}</w:p>"#,
                r#"<w:sectPr><w:docGrid w:type="lines" w:linePitch="312"/></w:sectPr></w:body></w:document>"#,
            ),
            f_multi = f_multi,
            host_ppr = host_ppr,
            bibl = bibl,
        );

        let (parts_out, rep1) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &doc_multi)],
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep1.bib_entries_updated, 3);
        let expanded = &parts_out[0].1;
        assert!(!expanded.contains("<w:br/>"));
        assert_eq!(
            expanded
                .matches(r#"<w:pStyle w:val="Bibliography"/>"#)
                .count(),
            3
        );
        assert_eq!(expanded.matches(r#"<w:ind w:hanging="420"/>"#).count(), 3);
        assert_eq!(expanded.matches(r#"<w:snapToGrid w:val="0"/>"#).count(), 3);
        assert_eq!(expanded.matches("<w:pPrChange").count(), 1);

        let idx = DocumentIndex::parse(expanded).unwrap();
        assert!(validate_citations(expanded, &idx).is_ok());
        assert_eq!(idx.paragraphs.len(), 4);
        assert_eq!(idx.fields[1].para_idx, Some(1));
        assert_eq!(idx.fields[1].end_para_idx, Some(3));

        // Second sync on expanded multi-paragraph ZOTERO_BIBL must be idempotent
        let (parts_out2, rep2) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", expanded)],
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep2.fields_updated, 0);
        assert_eq!(rep2.bib_entries_updated, 0);
        assert!(parts_out2.is_empty());
    }

    #[test]
    fn gbt7714_bilingual_respects_author_case_upper_and_title_including_hyphenated_surnames() {
        let mut zh_bilingual = rich_entry(
            "ZHCASE1",
            "article-journal",
            "区域水文变化特征分析",
            &[("赵", "春燕"), ("欧阳", "小宇"), ("张", "三")],
            "地理学报",
            "2024",
            "79",
            "3",
            "500-512",
        );
        zh_bilingual.csl_json["note"] = json!(concat!(
            "original-author: ZHAO || Chun Yan\n",
            "original-author: OUYANG || Xiao-Yu\n",
            "original-author: SMITH-JONES || Alice Bob\n",
            "original-title: Regional hydrological change analysis\n",
            "original-container-title: Acta Geographica Sinica",
        ));

        let mut zh_freeform = rich_entry(
            "ZHCASE2",
            "article-journal",
            "自由格式作者大小写测试",
            &[("李", "四")],
            "科学通报",
            "2023",
            "68",
            "2",
            "20-28",
        );
        zh_freeform.csl_json["note"] = json!(concat!(
            "original-author: ZHAO C Y, SMITH-JONES A B\n",
            "original-title: Freeform original author casing check\n",
            "original-container-title: Chinese Science Bulletin",
        ));

        let en_hyphen = rich_entry(
            "ENCASE3",
            "article-journal",
            "Coupled Ocean-Atmosphere Modes",
            &[("SMITH-JONES", "Alice Bob"), ("Ouyang", "Xiao Yu")],
            "Journal of Synthetic Science",
            "2024",
            "15",
            "1",
            "1-12",
        );

        let f1 = ZoteroLiveBuilder::build_field_xml(
            "cidCase1",
            &[zh_bilingual, zh_freeform, en_hyphen],
            "?",
            false,
        )
        .unwrap();
        let bib = build_zotero_bib_field_xml(&RunStyle::default());
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{f1}</w:p><w:p>{bib}</w:p></w:body></w:document>"#
        );

        // Default AuthorCase::Upper preserves ZHAO C Y / OUYANG X Y / SMITH-JONES A B
        let (upper_doc, _) = sync_zotero_citation_previews_with_options(
            &doc,
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: true,
                author_case: AuthorCase::Upper,
            },
        )
        .unwrap();
        let upper_idx = DocumentIndex::parse(&upper_doc).unwrap();
        assert!(validate_citations(&upper_doc, &upper_idx).is_ok());
        let upper_bib = &upper_idx.fields[1].display_text;
        assert!(
            upper_bib.contains("ZHAO C Y, OUYANG X Y, SMITH-JONES A B."),
            "upper_bib={upper_bib}"
        );
        assert!(
            upper_bib.contains("(ZHAO C Y, SMITH-JONES A B. Freeform original author casing check"),
            "upper_bib={upper_bib}"
        );
        assert!(
            upper_bib.contains("[3] SMITH-JONES A B, OUYANG X Y."),
            "upper_bib={upper_bib}"
        );

        // AuthorCase::Title produces Zhao C Y / Ouyang X Y / Smith-Jones A B
        let (title_doc, _) = sync_zotero_citation_previews_with_options(
            &doc,
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: true,
                author_case: AuthorCase::Title,
            },
        )
        .unwrap();
        let title_idx = DocumentIndex::parse(&title_doc).unwrap();
        assert!(validate_citations(&title_doc, &title_idx).is_ok());
        let title_bib = &title_idx.fields[1].display_text;
        assert!(
            title_bib.contains("Zhao C Y, Ouyang X Y, Smith-Jones A B."),
            "title_bib={title_bib}"
        );
        assert!(
            title_bib.contains("(Zhao C Y, Smith-Jones A B. Freeform original author casing check"),
            "title_bib={title_bib}"
        );
        assert!(
            title_bib.contains("[3] Smith-Jones A B, Ouyang X Y."),
            "title_bib={title_bib}"
        );
    }

    #[test]
    fn guards_track_changes_fldsimple_and_strips_sectpr_on_bib_clone() {
        let e1 = sample_entry("K1", &["Smith"], "2024");
        let e2 = sample_entry("K2", &["Taylor"], "2023");
        let f1 =
            ZoteroLiveBuilder::build_field_xml("cidTC1", std::slice::from_ref(&e1), "?", false)
                .unwrap();
        let f2 =
            ZoteroLiveBuilder::build_field_xml("cidTC2", std::slice::from_ref(&e2), "?", false)
                .unwrap();
        let bibl = build_zotero_bib_field_xml(&RunStyle::default());

        // 1. mutate_zotero_citation_items rejects Track Changes field
        let ins_doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:ins w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z">{f1}</w:ins></w:p></w:body></w:document>"#
        );
        let mut_err = mutate_zotero_citation_items(
            &ins_doc,
            "cidTC1",
            std::slice::from_ref(&e2),
            &[],
            &RunStyle::default(),
        )
        .unwrap_err();
        assert!(matches!(mut_err, CiteError::BibParse(_)));

        // 2. sync skips ZOTERO_ITEM and ZOTERO_BIBL inside <w:ins> without malformed XML
        let tracked_doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:ins w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z">{f1}</w:ins></w:p>"#,
                r#"<w:p><w:ins w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z">{bibl}</w:ins></w:p>"#,
                r#"</w:body></w:document>"#
            ),
            f1 = f1,
            bibl = bibl,
        );
        let (tracked_parts, tracked_rep) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &tracked_doc)],
            PreviewCiteStyle::NatureNumeric,
            SyncPreviewOptions {
                with_bib: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(tracked_rep.fields_updated, 0);
        assert_eq!(tracked_rep.bib_entries_updated, 0);
        assert!(tracked_parts.is_empty());

        // 3. ZOTERO_BIBL as <w:fldSimple> expands safely for multi-entry bibliography
        let simple_bibl_doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p>{f1}<w:r><w:t xml:space="preserve"> and </w:t></w:r>{f2}</w:p>"#,
                r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr><w:fldSimple w:instr=" ADDIN ZOTERO_BIBL {{&quot;uncited&quot;:[]}} CSL_BIBLIOGRAPHY "><w:r><w:t>[1] old</w:t></w:r></w:fldSimple></w:p>"#,
                r#"</w:body></w:document>"#
            ),
            f1 = f1,
            f2 = f2,
        );
        let (simple_out, simple_rep) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &simple_bibl_doc)],
            PreviewCiteStyle::NatureNumeric,
            SyncPreviewOptions {
                with_bib: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(simple_rep.bib_entries_updated, 2);
        let simple_updated = &simple_out[0].1;
        verify_well_formed_xml(simple_updated).unwrap();
        assert!(!simple_updated.contains("<w:fldSimple"));
        let simple_idx = DocumentIndex::parse(simple_updated).unwrap();
        assert!(validate_citations(simple_updated, &simple_idx).is_ok());

        // 4. Multi-para bibliography clones strip <w:sectPr> so <w:sectPr> is never duplicated
        let sect_host_ppr = r#"<w:pPr><w:pStyle w:val="Bibliography"/><w:ind w:hanging="420"/><w:sectPr><w:pgSz w:w="12240" w:h="15840"/></w:sectPr></w:pPr>"#;
        let sect_doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p>{f1}<w:r><w:t xml:space="preserve"> and </w:t></w:r>{f2}</w:p>"#,
                r#"<w:p>{sect_host_ppr}{bibl}</w:p>"#,
                r#"</w:body></w:document>"#
            ),
            f1 = f1,
            f2 = f2,
            sect_host_ppr = sect_host_ppr,
            bibl = bibl,
        );
        let (sect_out, sect_rep) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &sect_doc)],
            PreviewCiteStyle::NatureNumeric,
            SyncPreviewOptions {
                with_bib: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(sect_rep.bib_entries_updated, 2);
        let sect_updated = &sect_out[0].1;
        verify_well_formed_xml(sect_updated).unwrap();
        assert_eq!(sect_updated.matches("<w:sectPr").count(), 1);
        assert_eq!(
            sect_updated
                .matches(r#"<w:pStyle w:val="Bibliography"/>"#)
                .count(),
            2
        );
    }
}
