use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordx_span::{
    ByteSpan, DocumentIndex, PatchSet, RunBuilder, RunStyle, escape_xml_attr, escape_xml_text,
    extract_para_style_template, is_valid_xml_1_0_char, space_preserve_attr,
    verify_well_formed_xml,
};

use crate::CiteError;
use crate::backend::{
    BibEntry, CitationItemSpec, ResolvedCitationItem, resolved_item_to_citation_item,
};
use crate::csl_engine::{
    CompiledCslStyle, CslCitationInput, ParsedPerson as ParsedAuthor, contains_cjk,
    parse_persons_from_array,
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

/// Options controlling `sync_zotero_citation_previews_in_parts_with_options` and
/// `sync_zotero_citation_previews_in_parts_with_csl`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncPreviewOptions {
    #[serde(default)]
    pub with_bib: bool,
    #[serde(default)]
    pub bilingual: bool,
    #[serde(default)]
    pub author_case: AuthorCase,
}

/// A single citation field updated during `sync_zotero_citation_previews_in_parts_with_options`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPreviewItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<String>,
    pub field_index: usize,
    pub citation_id: Option<String>,
    pub before: String,
    pub after: String,
}

/// Summary returned by `sync_zotero_citation_previews_in_parts_with_options`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPreviewReport {
    pub style: PreviewCiteStyle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub csl_id: Option<String>,
    pub fields_scanned: usize,
    pub fields_updated: usize,
    pub unique_references: usize,
    #[serde(default)]
    pub bib_entries_updated: usize,
    pub changes: Vec<SyncPreviewItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Summary returned by `mutate_zotero_citation_items_with_opts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutateCitationResult {
    pub field_index: usize,
    pub citation_id: Option<String>,
    pub item_keys: Vec<String>,
    pub display_text: String,
    pub updated_doc_xml: String,
}

/// Options controlling `merge_zotero_citation_fields_in_parts`.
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

/// Report returned by `merge_zotero_citation_fields_in_parts`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CiteMergeReport {
    pub style: Option<PreviewCiteStyle>,
    pub groups_merged: usize,
    pub fields_absorbed: usize,
    pub duplicates_removed: usize,
    pub groups: Vec<CiteMergedGroup>,
    pub warnings: Vec<String>,
}

fn default_true() -> bool {
    true
}

/// Options controlling `remove_zotero_citation_fields`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CiteRemoveOptions {
    #[serde(default)]
    pub field_ids: Vec<String>,
    #[serde(default)]
    pub keys: Vec<String>,
    #[serde(default)]
    pub track: bool,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default = "default_true")]
    pub sync_previews: bool,
    #[serde(default)]
    pub style_mode: Option<PreviewCiteStyle>,
    #[serde(default = "default_true")]
    pub trim_whitespace: bool,
}

impl Default for CiteRemoveOptions {
    fn default() -> Self {
        Self {
            field_ids: Vec::new(),
            keys: Vec::new(),
            track: false,
            author: None,
            sync_previews: true,
            style_mode: None,
            trim_whitespace: true,
        }
    }
}

/// Summary of one removed or shrunk Zotero citation field.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CiteRemovedField {
    pub part: String,
    pub field_index: usize,
    pub para_idx: Option<usize>,
    pub citation_id: Option<String>,
    pub whole_field_removed: bool,
    pub removed_keys: Vec<String>,
    pub remaining_keys: Vec<String>,
    pub display_before: String,
    pub display_after: String,
}

/// Report returned by `remove_zotero_citation_fields`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CiteRemoveReport {
    pub style: Option<PreviewCiteStyle>,
    pub fields_removed: usize,
    pub fields_shrunk: usize,
    pub bookmarks_removed: usize,
    pub tracked_deletions: usize,
    pub previews_updated: usize,
    pub fields: Vec<CiteRemovedField>,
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

/// Detects live Zotero and EndNote fields (`ADDIN ZOTERO_ITEM`, `ADDIN ZOTERO_BIBL`,
/// `ADDIN EN.CITE`, `ADDIN EN.REFLIST`) wrapped inside or touched by Track Changes
/// (`<w:ins>` / `<w:del>`), which risks field corruption on Refresh in Microsoft Word.
pub fn detect_zotero_track_changes_hazards(
    doc_xml: &str,
    index: &DocumentIndex,
) -> Vec<ZoteroTrackChangeHazard> {
    let mut hazards = Vec::new();
    for field in &index.fields {
        let kind = classify_instr(&field.instr_text);
        if !matches!(
            kind,
            CitationKind::ZoteroItem
                | CitationKind::ZoteroBibl
                | CitationKind::EndNoteCite
                | CitationKind::EndNoteReflist
        ) {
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
            let mgr = kind.manager_name();
            let reason = if field.in_revision && touches_internal_rev {
                format!(
                    "{mgr} citation field is wrapped inside and also overlaps <w:ins>/<w:del> revision markup"
                )
            } else if field.in_revision {
                format!(
                    "{mgr} citation field starts or resides inside <w:ins>/<w:del> revision markup"
                )
            } else {
                format!(
                    "Track Changes (<w:ins>/<w:del>) overlaps inside {mgr} citation field boundaries"
                )
            };
            hazards.push(ZoteroTrackChangeHazard {
                field_index: field.index,
                para_idx: field.para_idx,
                citation_id,
                reason,
                snippet: field.display_text.chars().take(80).collect(),
            });
        }
    }
    hazards
}

pub(crate) fn contains_revision_tag(xml_fragment: &str) -> bool {
    let wrapped = format!("<w:p>{xml_fragment}</w:p>");
    let mut reader = Reader::from_str(&wrapped);
    reader.config_mut().check_end_names = false;
    let mut fallback_depth = 0usize;
    let mut change_depth = 0usize;
    loop {
        let prev_pos = reader.buffer_position();
        match reader.read_event() {
            Ok(Event::Start(ref e)) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if change_depth > 0 {
                    change_depth += 1;
                    continue;
                }
                if matches!(
                    qn.as_ref(),
                    "w:rPrChange"
                        | "w:pPrChange"
                        | "w:trPrChange"
                        | "w:tcPrChange"
                        | "w:tblPrChange"
                        | "w:tblPrExChange"
                        | "w:sectPrChange"
                        | "w:tblGridChange"
                        | "w:numberingChange"
                ) {
                    change_depth = 1;
                    continue;
                }
                if matches!(qn.as_ref(), "w:ins" | "w:del" | "w:moveFrom" | "w:moveTo") {
                    return true;
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0 || change_depth > 0 {
                    continue;
                }
                if matches!(
                    e.name().as_ref(),
                    "w:ins" | "w:del" | "w:moveFrom" | "w:moveTo"
                ) {
                    return true;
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
                if change_depth > 0 {
                    change_depth -= 1;
                    continue;
                }
                if matches!(qn.as_ref(), "w:ins" | "w:del" | "w:moveFrom" | "w:moveTo") {
                    return true;
                }
            }
            Ok(Event::Eof) => break,
            Err(_) if reader.buffer_position() > prev_pos => continue,
            Err(_) => break,
            _ => {}
        }
    }
    false
}

/// Appends, removes, or updates per-item CSL attributes (`locator`, `label`, `prefix`, `suffix`,
/// `suppress-author`) inside an existing `ADDIN ZOTERO_ITEM CSL_CITATION` field while preserving
/// existing attributes on untouched entries, with `allow_delete` permitting full field removal
/// when `remove_keys` empties all `citationItems`.
pub fn mutate_zotero_citation_items_with_opts(
    doc_xml: &str,
    field_index_or_cid: &str,
    append_items: &[ResolvedCitationItem],
    remove_keys: &[String],
    update_specs: &[CitationItemSpec],
    style: &RunStyle,
    allow_delete: bool,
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
        if let Some(json_str) = extract_zotero_json_slice(&field.instr_text)
            && let Ok(val) = serde_json::from_str::<Value>(json_str)
            && val.get("citationID").and_then(|v| v.as_str()) == Some(field_index_or_cid)
        {
            target_field = Some(field);
            break;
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

    let citation_id = payload
        .get("citationID")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    if items.is_empty() {
        if !allow_delete {
            return Err(CiteError::EmptyEntries);
        }
        let selector = citation_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| field.index.to_string());
        let (mut updated_parts, _) = remove_zotero_citation_fields(
            &[("word/document.xml", doc_xml)],
            &CiteRemoveOptions {
                field_ids: vec![selector],
                keys: Vec::new(),
                track: false,
                author: None,
                sync_previews: false,
                style_mode: None,
                trim_whitespace: true,
            },
        )?;
        let updated_doc_xml = updated_parts
            .pop()
            .map(|(_, xml)| xml)
            .unwrap_or_else(|| doc_xml.to_string());
        return Ok(MutateCitationResult {
            field_index: field.index,
            citation_id,
            item_keys: Vec::new(),
            display_text: String::new(),
            updated_doc_xml,
        });
    }

    let is_superscript = payload_wants_super(&payload, field.full_span.slice(doc_xml));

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
            } else if let Some(js) = extract_zotero_json_slice(&f.instr_text)
                && let Ok(v) = serde_json::from_str::<Value>(js)
                && let Some(arr) = v.get("citationItems").and_then(|x| x.as_array())
            {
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
        let nums: BTreeSet<usize> = items
            .iter()
            .filter_map(|item| ref_order.get(&canonical_item_key(item)).copied())
            .collect();
        format_nature_numbers(&nums)
    } else {
        format_author_year_items(&items)
    };

    update_payload_properties(&mut payload, &display_text, is_superscript);

    let mut patches = PatchSet::new();
    patch_zotero_field_preserving_markers(
        doc_xml,
        field,
        &payload,
        &display_text,
        is_superscript,
        style,
        &mut patches,
    )?;
    let updated_doc_xml = patches.apply(doc_xml)?;
    verify_well_formed_xml(&updated_doc_xml)?;

    let plain_display = strip_csl_inline_html(&display_text);
    let item_keys = extract_item_keys(&items);

    Ok(MutateCitationResult {
        field_index: field.index,
        citation_id,
        item_keys,
        display_text: plain_display,
        updated_doc_xml,
    })
}

fn copy_missing_item_attrs(target: &mut Value, source: &Value) {
    let (Some(t_obj), Some(s_obj)) = (target.as_object_mut(), source.as_object()) else {
        return;
    };
    for key in ["locator", "label", "prefix", "suffix", "suppress-author"] {
        if !t_obj.contains_key(key)
            && let Some(val) = s_obj.get(key)
        {
            t_obj.insert(key.to_string(), val.clone());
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
    if let Ok(idx) = trimmed.parse::<usize>()
        && idx == field.field.index
    {
        return true;
    }
    field.citation_id.as_deref() == Some(trimmed)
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
                        if part
                            .zotero_fields
                            .iter()
                            .any(|zf| field_matches_selector(zf, sel))
                        {
                            hit_zotero_part = Some(p_idx);
                            break;
                        }
                        if let Ok(num) = sel.parse::<usize>()
                            && part.index.fields.iter().any(|f| {
                                f.index == num
                                    && classify_instr(&f.instr_text) != CitationKind::ZoteroItem
                            })
                        {
                            hit_non_zotero = true;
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
            if f.in_revision || contains_revision_tag(f.full_span.slice(&part.xml)) {
                return Err(CiteError::BibParse(format!(
                    "Zotero citation field {} overlaps Track Changes (<w:ins>/<w:del>/<w:moveFrom>/<w:moveTo>); resolve or unwrap Track Changes before merging",
                    f.index
                )));
            }
        }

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
                if let (Some(p), Some(ep)) = (zf.field.para_idx, zf.field.end_para_idx)
                    && p == ep
                    && !zf.field.in_revision
                    && !contains_revision_tag(zf.field.full_span.slice(&part.xml))
                {
                    by_para.entry(p).or_default().push(zf_idx);
                }
            }
            if by_para.is_empty() {
                continue;
            }
            let field_span_index = FieldSpanIndex::build(&part.index.fields);
            for (_para, mut indices) in by_para {
                indices.sort_by_key(|&i| part.zotero_fields[i].field.full_span.start);
                let mut i = 0usize;
                while i < indices.len() {
                    let mut run = vec![indices[i]];
                    let mut j = i + 1;
                    while j < indices.len() {
                        let Some(&last_run_idx) = run.last() else {
                            break;
                        };
                        let prev_f = &part.zotero_fields[last_run_idx].field;
                        let next_f = &part.zotero_fields[indices[j]].field;
                        // Ensure no non-Zotero field sits between prev_f and next_f.
                        let interleaved_other_field = field_span_index
                            .has_field_within(prev_f.full_span.end, next_f.full_span.start);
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
        let mut absorbed_field_set: HashSet<usize> = HashSet::new();
        for group in groups {
            for &pos in &group[1..] {
                absorbed_field_set.insert(part.zotero_fields[pos].field.index);
            }
        }
        let bref_index = BrefFieldIndex::build(&part.index, &absorbed_field_set);
        let mut occupied_spans: Vec<ByteSpan> = Vec::new();
        let mut extra_bm_deletes: Vec<ByteSpan> = Vec::new();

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

            let first_slice = first.field.full_span.slice(&part.xml);
            let is_superscript = matches!(
                style_mode,
                PreviewCiteStyle::NatureNumeric | PreviewCiteStyle::Gbt7714Numeric
            ) || payload_wants_super(&new_payload, first_slice);

            update_payload_properties(&mut new_payload, &first.field.display_text, is_superscript);
            let run_style = extract_field_run_style(first_slice);
            patch_zotero_field_preserving_markers(
                &part.xml,
                &first.field,
                &new_payload,
                &first.field.display_text,
                is_superscript,
                &run_style,
                &mut patches,
            )?;
            occupied_spans.push(first.field.full_span);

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
                let (surviving_bref_ids, removed_bref_ids, _) =
                    bref_index.collect_for_field(&next.field, &mut extra_bm_deletes);
                let (before_m, after_m) = extract_field_markers(
                    next.field.full_span.slice(&part.xml),
                    true,
                    &surviving_bref_ids,
                    &removed_bref_ids,
                );
                let del_span = ByteSpan {
                    start: del_start,
                    end: next.field.full_span.end,
                };
                if before_m.is_empty() && after_m.is_empty() {
                    patches.delete(del_span);
                } else {
                    patches.replace(del_span, format!("{before_m}{after_m}"));
                }
                occupied_spans.push(del_span);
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

        apply_extra_bookmark_deletes(extra_bm_deletes, &mut occupied_spans, &mut patches);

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

    let post_sync_indices: HashMap<&str, PostSyncCitationIndex<'_>> = final_indices
        .iter()
        .map(|(part_name, idx)| (part_name.as_str(), PostSyncCitationIndex::build(idx)))
        .collect();

    let groups_out: Vec<CiteMergedGroup> = pending_meta
        .into_iter()
        .map(|m| {
            let display_text = post_sync_indices
                .get(m.part_name.as_str())
                .map(|idx| {
                    idx.resolve_display_text(m.target_citation_id.as_deref(), m.target_field_index)
                        .to_string()
                })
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

enum PreviewRenderBackend<'a> {
    Builtin(PreviewCiteStyle),
    Csl(&'a CompiledCslStyle),
}

/// Recomputes `ZOTERO_ITEM` (and optionally `ADDIN ZOTERO_BIBL`) previews across multiple
/// OOXML parts with full options including bilingual GB/T 7714 translation rendering.
pub fn sync_zotero_citation_previews_in_parts_with_options(
    parts: &[(&str, &str)],
    style_mode: PreviewCiteStyle,
    opts: SyncPreviewOptions,
) -> Result<(Vec<(String, String)>, SyncPreviewReport), CiteError> {
    sync_zotero_citation_previews_in_parts_internal(
        parts,
        PreviewRenderBackend::Builtin(style_mode),
        opts,
    )
}

/// Multi-part CSL 1.0.2 preview synchronization using an arbitrary compiled `.csl` stylesheet,
/// sharing the exact `PatchSet` / `ZoteroItem` / `ZoteroBibl` / `snapToGrid` / `csl_html_to_ooxml_runs`
/// pipeline.
pub fn sync_zotero_citation_previews_in_parts_with_csl(
    parts: &[(&str, &str)],
    csl_style: &CompiledCslStyle,
    opts: SyncPreviewOptions,
) -> Result<(Vec<(String, String)>, SyncPreviewReport), CiteError> {
    sync_zotero_citation_previews_in_parts_internal(
        parts,
        PreviewRenderBackend::Csl(csl_style),
        opts,
    )
}

fn sync_zotero_citation_previews_in_parts_internal(
    parts: &[(&str, &str)],
    backend: PreviewRenderBackend<'_>,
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
        note_index: u64,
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
                    let note_index = payload
                        .get("properties")
                        .and_then(|p| p.get("noteIndex"))
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);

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
                        note_index,
                    });
                }
                CitationKind::ZoteroBibl if with_bib && field.balanced => {
                    bib_fields.push(ParsedBibField { part_idx, field });
                }
                _ => {}
            }
        }
    }

    let (
        report_style,
        engine_name,
        csl_id,
        csl_warnings,
        rendered_citations,
        rendered_bib_lines,
        unique_references,
    ) = match backend {
        PreviewRenderBackend::Builtin(style_mode) => {
            let disambig = build_year_disambiguation(&unique_refs, style_mode);
            let mut cit_outputs = Vec::with_capacity(parsed_fields.len());
            for pf in &parsed_fields {
                let pair = match style_mode {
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
                cit_outputs.push(pair);
            }
            let bib_lines = if with_bib && !bib_fields.is_empty() {
                format_bibliography_entries(
                    &unique_refs,
                    style_mode,
                    &disambig,
                    bilingual,
                    author_case,
                )
            } else {
                Vec::new()
            };
            (
                style_mode,
                Some("builtin".to_string()),
                None,
                Vec::new(),
                cit_outputs,
                bib_lines,
                ref_to_num.len(),
            )
        }
        PreviewRenderBackend::Csl(csl_style) => {
            let inputs: Vec<CslCitationInput> = parsed_fields
                .iter()
                .map(|pf| CslCitationInput {
                    items: pf.items.clone(),
                    note_index: pf.note_index,
                })
                .collect();
            let rendered = csl_style.render_document(&inputs, canonical_item_key);
            let cit_outputs: Vec<(String, bool)> = rendered
                .citations
                .into_iter()
                .map(|c| (c.html, c.superscript))
                .collect();
            let bib_lines = if with_bib && !bib_fields.is_empty() {
                rendered.bibliography
            } else {
                Vec::new()
            };
            (
                csl_style.inferred_preview_style(),
                Some("csl-1.0.2".to_string()),
                if csl_style.id.is_empty() {
                    None
                } else {
                    Some(csl_style.id.clone())
                },
                rendered.warnings,
                cit_outputs,
                bib_lines,
                rendered.unique_references,
            )
        }
    };

    let fields_scanned = parsed_fields.len();
    let mut part_patches: Vec<PatchSet> = (0..parts.len()).map(|_| PatchSet::new()).collect();
    let mut changes = Vec::new();

    for (mut pf, (new_label, superscript)) in parsed_fields.into_iter().zip(rendered_citations) {
        let part_name = parts[pf.part_idx].0;
        let part_xml = parts[pf.part_idx].1;

        let plain_label = strip_csl_inline_html(&new_label);
        let expected_formatted = csl_html_to_rtf_with_base(&new_label, superscript);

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
        let field_slice = pf.field.full_span.slice(part_xml);
        let is_simple = is_simple_field(
            field_slice,
            pf.field.begin_run_span,
            pf.field.separate_run_span,
        );
        let disp_region_opt = if !is_simple {
            match (pf.field.separate_run_span, pf.field.end_run_span) {
                (Some(sep), Some(end))
                    if pf.field.begin_run_span.end <= sep.start && sep.end <= end.start =>
                {
                    Some(ByteSpan {
                        start: sep.end,
                        end: end.start,
                    })
                }
                _ => None,
            }
        } else {
            None
        };
        let cur_has_super = has_live_superscript(
            disp_region_opt
                .map(|r| r.slice(part_xml))
                .unwrap_or(field_slice),
        );

        let needs_update = pf.field.display_text != plain_label
            || cur_plain != plain_label
            || cur_formatted != expected_formatted
            || cur_has_super != superscript;

        if needs_update {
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
            patch_zotero_field_preserving_markers(
                part_xml,
                &pf.field,
                &pf.payload,
                &new_label,
                superscript,
                &run_style,
                &mut part_patches[pf.part_idx],
            )?;
            changes.push(SyncPreviewItem {
                part: Some(part_name.to_string()),
                field_index: pf.field.index,
                citation_id,
                before: pf.field.display_text.clone(),
                after: plain_label,
            });
        }
    }

    let mut bib_entries_updated = 0usize;
    let doc_has_grid = parts.iter().any(|(_, xml)| xml.contains("<w:docGrid"));
    if with_bib && !bib_fields.is_empty() {
        let bib_lines = rendered_bib_lines;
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

            if part_has_grid
                && let Some(p_idx) = bf.field.para_idx
                && let Some(&para_span) = part_para_spans[bf.part_idx].get(p_idx)
            {
                patch_para_snap_to_grid_zero(
                    part_xml,
                    para_span,
                    max_grid_end,
                    &mut part_patches[bf.part_idx],
                );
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
                    .map(|line| csl_html_to_ooxml_runs(line, &run_style, false))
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
            style: report_style,
            engine: engine_name,
            csl_id,
            fields_scanned,
            fields_updated,
            unique_references,
            bib_entries_updated,
            changes,
            warnings: csl_warnings,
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
            if let Some(u) = uri.as_str()
                && uri_or_id_matches_key(u, keys)
            {
                return true;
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
        && !ck.is_empty()
        && keys.iter().any(|k| k == ck)
    {
        return true;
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
                if let Some(u) = uri.as_str()
                    && let Some(k) = u.rsplit('/').next()
                    && !k.is_empty()
                    && !keys.iter().any(|existing| existing == k)
                {
                    keys.push(k.to_string());
                }
            }
        }
    }
    keys
}

fn canonical_item_key(item: &Value) -> String {
    if let Some(uris) = item.get("uris").and_then(|v| v.as_array())
        && let Some(first_uri) = uris
            .iter()
            .find_map(|u| u.as_str())
            .filter(|s| !s.is_empty())
    {
        return first_uri.to_string();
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

fn extract_parsed_authors(item: &Value) -> Vec<ParsedAuthor> {
    let data = item.get("itemData").unwrap_or(item);
    let Some(arr) = data
        .get("author")
        .or_else(|| data.get("editor"))
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    parse_persons_from_array(arr)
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

    let names: Vec<String> = authors.iter().map(ParsedAuthor::short_display).collect();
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
    let names: Vec<String> = authors.iter().map(ParsedAuthor::short_display).collect();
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
                .map(|a| a.short_display().to_ascii_lowercase())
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
            let ta =
                strip_csl_inline_html(&extract_title(&unique_refs[a].item)).to_ascii_lowercase();
            let tb =
                strip_csl_inline_html(&extract_title(&unique_refs[b].item)).to_ascii_lowercase();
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
            let up: String = ch.to_uppercase().collect();
            if with_dots { format!("{up}.") } else { up }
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
        AuthorCase::Upper => family.to_uppercase(),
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
    if a.is_literal {
        return a.family.clone();
    }
    if a.is_cjk {
        return a.short_display();
    }
    let fam = format_surname_with_case(&a.family_with_ndp(), author_case);
    let initials = format_initials(&a.given, false);
    let mut out = if initials.is_empty() {
        fam
    } else {
        format!("{fam} {initials}")
    };
    if !a.dropping_particle.is_empty() {
        out.push(' ');
        out.push_str(&a.dropping_particle);
    }
    if !a.suffix.is_empty() {
        out.push_str(", ");
        out.push_str(&a.suffix);
    }
    out
}

fn format_apa_author(a: &ParsedAuthor) -> String {
    if a.is_literal {
        return a.family.clone();
    }
    if a.is_cjk {
        return a.short_display();
    }
    let fam = a.family_with_ndp();
    let initials = format_initials(&a.given, true);
    let mut out = if initials.is_empty() {
        fam
    } else {
        format!("{fam}, {initials}")
    };
    if !a.dropping_particle.is_empty() {
        out.push(' ');
        out.push_str(&a.dropping_particle);
    }
    if !a.suffix.is_empty() {
        out.push_str(", ");
        out.push_str(&a.suffix);
    }
    out
}

fn format_ieee_author(a: &ParsedAuthor) -> String {
    if a.is_literal {
        return a.family.clone();
    }
    if a.is_cjk {
        return a.short_display();
    }
    let mut parts = Vec::new();
    let initials = format_initials(&a.given, true);
    if !initials.is_empty() {
        parts.push(initials);
    }
    if !a.dropping_particle.is_empty() {
        parts.push(a.dropping_particle.clone());
    }
    parts.push(a.family_with_ndp());
    let mut out = parts.join(" ");
    if !a.suffix.is_empty() {
        out.push_str(", ");
        out.push_str(&a.suffix);
    }
    out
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
            let ta = strip_csl_inline_html(&extract_title(&a.item)).to_ascii_lowercase();
            let tb = strip_csl_inline_html(&extract_title(&b.item)).to_ascii_lowercase();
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
    let plain = strip_csl_inline_html(display_text);
    let formatted = csl_html_to_rtf_with_base(display_text, superscript);
    if let Some(obj) = payload.as_object_mut() {
        let props = obj
            .entry("properties".to_string())
            .or_insert_with(|| json!({}));
        if let Some(p_obj) = props.as_object_mut() {
            p_obj.insert("plainCitation".to_string(), json!(plain));
            p_obj.insert("formattedCitation".to_string(), json!(formatted));
        }
    }
}

pub(crate) fn is_simple_field(field_slice: &str, begin: ByteSpan, sep: Option<ByteSpan>) -> bool {
    field_slice.trim_start().starts_with("<w:fldSimple") || sep.is_some_and(|s| begin.end > s.start)
}

pub(crate) fn build_chunked_instr_runs(full_instr: &str, style: &RunStyle) -> String {
    let field_rpr = RunBuilder::from_style("", style).build_rpr_xml();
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
    instr_runs
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FieldRunKind {
    Instr,
    Display,
}

struct CollectedFieldRuns {
    pure_runs: Vec<ByteSpan>,
    mixed_target_spans: Vec<ByteSpan>,
    first_mixed_run_start: Option<usize>,
}

fn collect_field_run_spans(
    xml: &str,
    region: ByteSpan,
    kind: FieldRunKind,
) -> Result<CollectedFieldRuns, CiteError> {
    let slice = region.slice(xml);
    let mut reader = Reader::from_str(slice);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;

    let target_tag = match kind {
        FieldRunKind::Instr => "w:instrText",
        FieldRunKind::Display => "w:t",
    };

    let mut pure_runs = Vec::new();
    let mut mixed_target_spans = Vec::new();
    let mut first_mixed_run_start = None;

    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;

    let mut run_depth = 0usize;
    let mut run_start = 0usize;
    let mut rpr_depth = 0usize;
    let mut run_has_non_target = false;
    let mut target_start: Option<usize> = None;
    let mut cur_target_spans: Vec<ByteSpan> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| wordx_span::SpanError::XmlParse {
                offset: region.start + ev_start,
                detail: e.to_string(),
            })?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:del" | "w:moveFrom" => del_depth += 1,
                    "w:r" if del_depth == 0 => {
                        if run_depth == 0 {
                            run_start = ev_start;
                            rpr_depth = 0;
                            run_has_non_target = false;
                            target_start = None;
                            cur_target_spans.clear();
                        } else if rpr_depth == 0 {
                            run_has_non_target = true;
                        }
                        run_depth += 1;
                    }
                    "w:rPr" if run_depth == 1 => {
                        rpr_depth += 1;
                    }
                    t if run_depth == 1 && rpr_depth == 0 && t == target_tag => {
                        target_start = Some(ev_start);
                    }
                    "w:fldChar"
                    | "w:instrText"
                    | "w:t"
                    | "w:commentReference"
                    | "w:drawing"
                    | "w:pict"
                    | "w:object"
                    | "w:footnoteReference"
                    | "w:endnoteReference"
                        if run_depth == 1 && rpr_depth == 0 =>
                    {
                        run_has_non_target = true;
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || del_depth > 0 || run_depth != 1 || rpr_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    t if t == target_tag => {
                        cur_target_spans.push(ByteSpan {
                            start: region.start + ev_start,
                            end: region.start + ev_end,
                        });
                    }
                    "w:fldChar"
                    | "w:instrText"
                    | "w:t"
                    | "w:commentReference"
                    | "w:drawing"
                    | "w:pict"
                    | "w:object"
                    | "w:footnoteReference"
                    | "w:endnoteReference" => {
                        run_has_non_target = true;
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                match qn.as_ref() {
                    "w:del" | "w:moveFrom" => del_depth = del_depth.saturating_sub(1),
                    "w:rPr" if run_depth == 1 && rpr_depth > 0 => {
                        rpr_depth -= 1;
                    }
                    t if run_depth == 1 && rpr_depth == 0 && t == target_tag => {
                        if let Some(ts) = target_start.take() {
                            cur_target_spans.push(ByteSpan {
                                start: region.start + ts,
                                end: region.start + ev_end,
                            });
                        }
                    }
                    "w:r" if run_depth > 0 => {
                        run_depth -= 1;
                        if run_depth == 0 {
                            if !cur_target_spans.is_empty() {
                                if !run_has_non_target {
                                    pure_runs.push(ByteSpan {
                                        start: region.start + run_start,
                                        end: region.start + ev_end,
                                    });
                                } else {
                                    if first_mixed_run_start.is_none() {
                                        first_mixed_run_start = Some(region.start + run_start);
                                    }
                                    mixed_target_spans.extend(cur_target_spans.iter().copied());
                                }
                            }
                            rpr_depth = 0;
                            target_start = None;
                            cur_target_spans.clear();
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(CollectedFieldRuns {
        pure_runs,
        mixed_target_spans,
        first_mixed_run_start,
    })
}

/// Rewrites the instruction or display `<w:r>` runs inside `region` while preserving any
/// interleaved `<w:commentRangeStart>`, `<w:commentRangeEnd>`, `<w:commentReference>`,
/// `<w:bookmarkStart>`, and `<w:bookmarkEnd>` markers in place.
pub(crate) fn patch_field_run_region(
    xml: &str,
    region: ByteSpan,
    kind: FieldRunKind,
    replacement_xml: &str,
    patches: &mut PatchSet,
) -> Result<(), CiteError> {
    let collected = collect_field_run_spans(xml, region, kind)?;
    if let Some(&first_pure) = collected.pure_runs.first() {
        patches.replace(first_pure, replacement_xml);
        for &extra in &collected.pure_runs[1..] {
            patches.delete(extra);
        }
        for &mixed_target in &collected.mixed_target_spans {
            patches.delete(mixed_target);
        }
    } else if let Some(mixed_start) = collected.first_mixed_run_start {
        patches.insert_at(mixed_start, replacement_xml);
        for &mixed_target in &collected.mixed_target_spans {
            patches.delete(mixed_target);
        }
    } else {
        patches.insert_at(region.start, replacement_xml);
    }
    Ok(())
}

fn patch_zotero_field_preserving_markers(
    xml: &str,
    field: &wordx_span::FieldSpan,
    payload: &Value,
    display_text: &str,
    is_superscript: bool,
    style: &RunStyle,
    patches: &mut PatchSet,
) -> Result<(), CiteError> {
    let field_slice = field.full_span.slice(xml);
    let is_simple = is_simple_field(field_slice, field.begin_run_span, field.separate_run_span);
    if !is_simple
        && let (Some(sep_span), Some(end_span)) = (field.separate_run_span, field.end_run_span)
        && field.begin_run_span.end <= sep_span.start
        && sep_span.end <= end_span.start
    {
        let instr_region = ByteSpan {
            start: field.begin_run_span.end,
            end: sep_span.start,
        };
        let disp_region = ByteSpan {
            start: sep_span.end,
            end: end_span.start,
        };
        let json_str = serde_json::to_string(payload)?;
        let full_instr = format!(" ADDIN ZOTERO_ITEM CSL_CITATION {json_str} ");
        let instr_xml = build_chunked_instr_runs(&full_instr, style);
        let disp_xml = csl_html_to_ooxml_runs(display_text, style, is_superscript);
        patch_field_run_region(xml, instr_region, FieldRunKind::Instr, &instr_xml, patches)?;
        patch_field_run_region(xml, disp_region, FieldRunKind::Display, &disp_xml, patches)?;
    } else {
        let rebuilt = build_field_xml_from_payload(payload, display_text, is_superscript, style)?;
        let replacement = preserve_markers_around_field(field_slice, rebuilt);
        patches.replace(field.full_span, replacement);
    }
    Ok(())
}

fn extract_field_markers(
    field_slice: &str,
    exclude_zotero_bref: bool,
    surviving_bref_ids: &HashSet<String>,
    removed_bref_ids: &HashSet<String>,
) -> (String, String) {
    if !field_slice.contains("commentRange")
        && !field_slice.contains("commentReference")
        && !field_slice.contains("bookmark")
    {
        return (String::new(), String::new());
    }

    let mut reader = Reader::from_str(field_slice);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;

    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut saw_text = false;

    let mut open_marker: Option<(usize, bool, bool, Option<String>, bool)> = None;
    let mut run_depth = 0usize;
    let mut run_start = 0usize;
    let mut rpr_depth = 0usize;
    let mut rpr_start = 0usize;
    let mut run_rpr: Option<&str> = None;
    let mut run_has_other = false;
    let mut comment_ref_saw_text = false;
    let mut comment_ref_start: Option<usize> = None;
    let mut comment_ref_spans: Vec<ByteSpan> = Vec::new();

    let mut zotero_bref_ids: HashSet<String> = removed_bref_ids.clone();
    // (seen_text_yet, is_start_kind, is_bookmark_end, bookmark_id, xml)
    let mut markers: Vec<(bool, bool, bool, Option<String>, String)> = Vec::new();

    let parse_bm_start_attrs = |e: &quick_xml::events::BytesStart<'_>| -> (Option<String>, bool) {
        let mut id = None;
        let mut is_bref = false;
        for attr in e.attributes().flatten() {
            match attr.key.as_ref() {
                "w:id" => id = Some(attr.value.to_string()),
                "w:name" if attr.value.starts_with("ZOTERO_BREF_") => is_bref = true,
                _ => {}
            }
        }
        let drop_bref = exclude_zotero_bref
            && is_bref
            && !id
                .as_ref()
                .is_some_and(|bm_id| surviving_bref_ids.contains(bm_id));
        (id, drop_bref)
    };

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if matches!(qn.as_ref(), "w:del" | "w:moveFrom") {
                    del_depth += 1;
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }
                let local = e.local_name();
                match local.as_ref() {
                    "commentRangeStart" => {
                        open_marker = Some((ev_start, saw_text, true, None, false));
                    }
                    "bookmarkStart" => {
                        let (id, drop_bref) = parse_bm_start_attrs(e);
                        if drop_bref {
                            if let Some(bm_id) = id {
                                zotero_bref_ids.insert(bm_id);
                            }
                        } else {
                            open_marker = Some((ev_start, saw_text, true, id, false));
                        }
                    }
                    "commentRangeEnd" => {
                        open_marker = Some((ev_start, saw_text, false, None, false));
                    }
                    "bookmarkEnd" => {
                        let id = e
                            .attributes()
                            .flatten()
                            .find(|a| a.key.as_ref() == "w:id")
                            .map(|a| a.value.to_string());
                        open_marker = Some((ev_start, saw_text, false, id, true));
                    }
                    "r" if qn.as_ref() == "w:r" => {
                        if run_depth == 0 {
                            run_start = ev_start;
                            rpr_depth = 0;
                            run_rpr = None;
                            run_has_other = false;
                            comment_ref_saw_text = saw_text;
                            comment_ref_start = None;
                            comment_ref_spans.clear();
                        } else if rpr_depth == 0 {
                            run_has_other = true;
                        }
                        run_depth += 1;
                    }
                    "rPr" if run_depth == 1 => {
                        if rpr_depth == 0 {
                            rpr_start = ev_start;
                        }
                        rpr_depth += 1;
                    }
                    "commentReference" if run_depth == 1 && rpr_depth == 0 => {
                        comment_ref_saw_text = saw_text;
                        comment_ref_start = Some(ev_start);
                    }
                    "t" if qn.as_ref() == "w:t" && rpr_depth == 0 => {
                        saw_text = true;
                        if run_depth == 1 {
                            run_has_other = true;
                        }
                    }
                    "instrText" | "fldChar" | "drawing" | "pict" | "object"
                    | "footnoteReference" | "endnoteReference"
                        if run_depth == 1 && rpr_depth == 0 =>
                    {
                        run_has_other = true;
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || del_depth > 0 {
                    continue;
                }
                let qn = e.name();
                let local = e.local_name();
                match local.as_ref() {
                    "commentRangeStart" => {
                        markers.push((
                            saw_text,
                            true,
                            false,
                            None,
                            field_slice[ev_start..ev_end].to_string(),
                        ));
                    }
                    "bookmarkStart" => {
                        let (id, drop_bref) = parse_bm_start_attrs(e);
                        if drop_bref {
                            if let Some(bm_id) = id {
                                zotero_bref_ids.insert(bm_id);
                            }
                        } else {
                            markers.push((
                                saw_text,
                                true,
                                false,
                                id,
                                field_slice[ev_start..ev_end].to_string(),
                            ));
                        }
                    }
                    "commentRangeEnd" => {
                        markers.push((
                            saw_text,
                            false,
                            false,
                            None,
                            field_slice[ev_start..ev_end].to_string(),
                        ));
                    }
                    "bookmarkEnd" => {
                        let id = e
                            .attributes()
                            .flatten()
                            .find(|a| a.key.as_ref() == "w:id")
                            .map(|a| a.value.to_string());
                        markers.push((
                            saw_text,
                            false,
                            true,
                            id,
                            field_slice[ev_start..ev_end].to_string(),
                        ));
                    }
                    "rPr" if run_depth == 1 && rpr_depth == 0 => {
                        run_rpr = Some(&field_slice[ev_start..ev_end]);
                    }
                    "commentReference" if run_depth == 1 && rpr_depth == 0 => {
                        comment_ref_saw_text = saw_text;
                        comment_ref_spans.push(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    }
                    "t" if qn.as_ref() == "w:t" && rpr_depth == 0 => {
                        saw_text = true;
                        if run_depth == 1 {
                            run_has_other = true;
                        }
                    }
                    "instrText" | "fldChar" | "drawing" | "pict" | "object"
                    | "footnoteReference" | "endnoteReference"
                        if run_depth == 1 && rpr_depth == 0 =>
                    {
                        run_has_other = true;
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if matches!(qn.as_ref(), "w:del" | "w:moveFrom") {
                    del_depth = del_depth.saturating_sub(1);
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }
                let local = e.local_name();
                match local.as_ref() {
                    "commentRangeStart" | "commentRangeEnd" | "bookmarkStart" | "bookmarkEnd" => {
                        if let Some((s, seen, is_start, id, is_bm_end)) = open_marker.take() {
                            markers.push((
                                seen,
                                is_start,
                                is_bm_end,
                                id,
                                field_slice[s..ev_end].to_string(),
                            ));
                        }
                    }
                    "rPr" if run_depth == 1 && rpr_depth > 0 => {
                        rpr_depth -= 1;
                        if rpr_depth == 0 {
                            run_rpr = Some(&field_slice[rpr_start..ev_end]);
                        }
                    }
                    "commentReference" if run_depth == 1 && rpr_depth == 0 => {
                        if let Some(cs) = comment_ref_start.take() {
                            comment_ref_spans.push(ByteSpan {
                                start: cs,
                                end: ev_end,
                            });
                        }
                    }
                    "r" if qn.as_ref() == "w:r" && run_depth > 0 => {
                        run_depth -= 1;
                        if run_depth == 0 {
                            if !comment_ref_spans.is_empty() {
                                let xml = if !run_has_other {
                                    field_slice[run_start..ev_end].to_string()
                                } else {
                                    let refs: String = comment_ref_spans
                                        .iter()
                                        .map(|sp| sp.slice(field_slice))
                                        .collect();
                                    format!("<w:r>{}{}</w:r>", run_rpr.unwrap_or(""), refs)
                                };
                                markers.push((comment_ref_saw_text, false, false, None, xml));
                            }
                            rpr_depth = 0;
                            run_rpr = None;
                            comment_ref_start = None;
                            comment_ref_spans.clear();
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let mut before = String::new();
    let mut after = String::new();
    for (seen_text_yet, is_start_kind, is_bm_end, bm_id, xml) in markers {
        if exclude_zotero_bref
            && is_bm_end
            && let Some(ref id) = bm_id
            && zotero_bref_ids.contains(id)
        {
            continue;
        }
        let put_before = if saw_text {
            !seen_text_yet
        } else {
            is_start_kind
        };
        if put_before {
            before.push_str(&xml);
        } else {
            after.push_str(&xml);
        }
    }
    (before, after)
}

/// Extracts `<w:commentRangeStart>`, `<w:commentRangeEnd>`, `<w:commentReference>` runs,
/// `<w:bookmarkStart>`, and `<w:bookmarkEnd>` markers from `field_slice` and places them
/// around `rebuilt` when a full-span field replacement (`<w:fldSimple>` or unseparated field)
/// is required.
pub(crate) fn preserve_markers_around_field(field_slice: &str, rebuilt: String) -> String {
    let empty = HashSet::new();
    let (before, after) = extract_field_markers(field_slice, false, &empty, &empty);
    if before.is_empty() && after.is_empty() {
        rebuilt
    } else {
        format!("{before}{rebuilt}{after}")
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
    let display_run = csl_html_to_ooxml_runs(display_text, style, superscript);
    let instr_runs = build_chunked_instr_runs(&full_instr, style);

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

fn inspect_field_run_style(field_xml: &str) -> (RunStyle, bool) {
    let wrapped = format!("<w:p>{field_xml}</w:p>");
    let mut reader = Reader::from_str(&wrapped);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;

    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut ppr_depth = 0usize;

    let mut saw_separate = false;
    let mut saw_display_after_sep = false;
    let mut super_after_sep = false;
    let mut saw_visible_display_run = false;
    let mut any_visible_super = false;
    let mut fldchar_fallback_super = false;

    let mut run_depth = 0usize;
    let mut rpr_depth = 0usize;
    let mut rpr_change_depth = 0usize;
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
                if ppr_depth > 0 {
                    ppr_depth += 1;
                    continue;
                }
                if del_depth > 0 {
                    del_depth += 1;
                    continue;
                }
                if rpr_change_depth > 0 {
                    rpr_change_depth += 1;
                    continue;
                }
                match qn.as_ref() {
                    "w:pPr" => ppr_depth = 1,
                    "w:del" | "w:moveFrom" => del_depth = 1,
                    "w:rPrChange" if run_depth == 1 && rpr_depth > 0 => rpr_change_depth = 1,
                    "w:r" => {
                        if run_depth == 0 {
                            rpr_depth = 0;
                            rpr_change_depth = 0;
                            cur_style = RunStyle::default();
                            cur_has_rpr = false;
                            cur_found_any_font = false;
                            cur_saw_east_asia = false;
                            cur_found_size = false;
                            cur_is_super = false;
                            cur_has_fld_or_instr = false;
                            cur_has_wt = false;
                        }
                        run_depth += 1;
                    }
                    "w:rPr" if run_depth == 1 => rpr_depth += 1,
                    "w:rFonts" if run_depth == 1 && rpr_depth > 0 => {
                        parse_rfonts(
                            e,
                            &mut cur_style,
                            &mut cur_found_any_font,
                            &mut cur_saw_east_asia,
                        );
                        cur_has_rpr = true;
                    }
                    "w:sz" if run_depth == 1 && rpr_depth > 0 => {
                        parse_sz(e, &mut cur_style, &mut cur_found_size);
                        cur_has_rpr = true;
                    }
                    "w:color" if run_depth == 1 && rpr_depth > 0 => {
                        parse_color(e, &mut cur_style);
                        cur_has_rpr = true;
                    }
                    "w:vertAlign" if run_depth == 1 && rpr_depth > 0 => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "w:val" && attr.value.as_ref() == "superscript"
                            {
                                cur_is_super = true;
                            }
                        }
                    }
                    "w:fldChar" if run_depth == 1 && rpr_depth == 0 => {
                        cur_has_fld_or_instr = true;
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "w:fldCharType"
                                && attr.value.as_ref() == "separate"
                            {
                                saw_separate = true;
                            }
                        }
                    }
                    "w:instrText" if run_depth == 1 && rpr_depth == 0 => {
                        cur_has_fld_or_instr = true;
                    }
                    "w:t" if run_depth == 1 && rpr_depth == 0 => cur_has_wt = true,
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if fallback_depth > 0
                    || ppr_depth > 0
                    || del_depth > 0
                    || rpr_change_depth > 0
                    || run_depth != 1
                {
                    continue;
                }
                match e.name().as_ref() {
                    "w:rFonts" if rpr_depth > 0 => {
                        parse_rfonts(
                            e,
                            &mut cur_style,
                            &mut cur_found_any_font,
                            &mut cur_saw_east_asia,
                        );
                        cur_has_rpr = true;
                    }
                    "w:sz" if rpr_depth > 0 => {
                        parse_sz(e, &mut cur_style, &mut cur_found_size);
                        cur_has_rpr = true;
                    }
                    "w:color" if rpr_depth > 0 => {
                        parse_color(e, &mut cur_style);
                        cur_has_rpr = true;
                    }
                    "w:vertAlign" if rpr_depth > 0 => {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "w:val" && attr.value.as_ref() == "superscript"
                            {
                                cur_is_super = true;
                            }
                        }
                    }
                    "w:fldChar" if rpr_depth == 0 => {
                        cur_has_fld_or_instr = true;
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == "w:fldCharType"
                                && attr.value.as_ref() == "separate"
                            {
                                saw_separate = true;
                            }
                        }
                    }
                    "w:instrText" if rpr_depth == 0 => cur_has_fld_or_instr = true,
                    "w:t" if rpr_depth == 0 => cur_has_wt = true,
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
                if ppr_depth > 0 {
                    ppr_depth -= 1;
                    continue;
                }
                if del_depth > 0 {
                    del_depth -= 1;
                    continue;
                }
                if rpr_change_depth > 0 {
                    rpr_change_depth -= 1;
                    continue;
                }
                match qn.as_ref() {
                    "w:rPr" if run_depth == 1 && rpr_depth > 0 => rpr_depth -= 1,
                    "w:r" if run_depth > 0 => {
                        run_depth -= 1;
                        if run_depth == 0 {
                            rpr_depth = 0;
                            if !cur_has_fld_or_instr && cur_has_wt {
                                if saw_separate {
                                    saw_display_after_sep = true;
                                    if cur_is_super {
                                        super_after_sep = true;
                                    }
                                } else {
                                    saw_visible_display_run = true;
                                    if cur_is_super {
                                        any_visible_super = true;
                                    }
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
                                        if display_after_sep_style.is_none() {
                                            display_after_sep_style = Some(finalized);
                                        }
                                    } else if any_visible_rpr_style.is_none() {
                                        any_visible_rpr_style = Some(finalized);
                                    }
                                }
                            } else if cur_has_fld_or_instr {
                                if cur_is_super {
                                    fldchar_fallback_super = true;
                                }
                                if cur_has_rpr
                                    && (cur_found_any_font
                                        || cur_found_size
                                        || cur_style.color.is_some())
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
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    let style = display_after_sep_style
        .or(any_visible_rpr_style)
        .or_else(|| {
            if !saw_visible_display_run || fldchar_fallback_style.is_some() {
                fldchar_fallback_style
            } else {
                None
            }
        })
        .unwrap_or_default();
    let is_super = if saw_display_after_sep {
        super_after_sep
    } else if saw_visible_display_run {
        any_visible_super
    } else {
        fldchar_fallback_super
    };
    (style, is_super)
}

pub(crate) fn extract_field_run_style(field_xml: &str) -> RunStyle {
    inspect_field_run_style(field_xml).0
}

fn has_live_superscript(field_xml: &str) -> bool {
    inspect_field_run_style(field_xml).1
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

struct DirectChildSlot {
    root_is_empty: bool,
    root_open_end: usize,
    root_close_start: usize,
    target_span: Option<ByteSpan>,
    earliest_after: Option<usize>,
}

fn scan_direct_child_slot(
    xml: &str,
    root_tag: &str,
    target_tag: &str,
    after_tags: &[&str],
) -> Option<DirectChildSlot> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut root_seen = false;
    let mut root_open_end = 0usize;
    let mut root_close_start = xml.len();
    let mut open_target: Option<(usize, usize)> = None;
    let mut target_span: Option<ByteSpan> = None;
    let mut earliest_after: Option<usize> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().ok()?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                depth += 1;
                if !root_seen {
                    if depth == 1 && qn.as_ref() == root_tag {
                        root_seen = true;
                        root_open_end = ev_end;
                    }
                    continue;
                }
                if depth == 2 {
                    let qname = qn.as_ref();
                    if qname == target_tag && target_span.is_none() && open_target.is_none() {
                        open_target = Some((ev_start, depth));
                    } else if after_tags.contains(&qname) {
                        earliest_after = Some(earliest_after.map_or(ev_start, |p| p.min(ev_start)));
                    }
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 {
                    continue;
                }
                let qn = e.name();
                let qname = qn.as_ref();
                if !root_seen {
                    if depth == 0 && qname == root_tag {
                        let close_start = ev_end.saturating_sub(2);
                        return Some(DirectChildSlot {
                            root_is_empty: true,
                            root_open_end: ev_end,
                            root_close_start: close_start,
                            target_span: None,
                            earliest_after: None,
                        });
                    }
                    continue;
                }
                if depth == 1 {
                    if qname == target_tag && target_span.is_none() && open_target.is_none() {
                        target_span = Some(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    } else if after_tags.contains(&qname) {
                        earliest_after = Some(earliest_after.map_or(ev_start, |p| p.min(ev_start)));
                    }
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                let closing_depth = depth;
                depth = depth.saturating_sub(1);
                if let Some((s, d)) = open_target
                    && d == closing_depth
                    && qn.as_ref() == target_tag
                {
                    open_target = None;
                    target_span = Some(ByteSpan {
                        start: s,
                        end: ev_end,
                    });
                } else if root_seen && closing_depth == 1 && qn.as_ref() == root_tag {
                    root_close_start = ev_start;
                    break;
                }
            }
            _ => {}
        }
    }

    root_seen.then_some(DirectChildSlot {
        root_is_empty: false,
        root_open_end,
        root_close_start,
        target_span,
        earliest_after,
    })
}

fn find_style_span_by_id(styles_xml: &str, target_id: &str) -> Option<ByteSpan> {
    let mut reader = Reader::from_str(styles_xml);
    reader.config_mut().trim_text(false);

    let mut depth = 0usize;
    let mut fallback_depth = 0usize;
    let mut match_depth: Option<(usize, usize)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader.read_event().ok()?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                depth += 1;
                if match_depth.is_none()
                    && qn.as_ref() == "w:style"
                    && e.attributes().flatten().any(|a| {
                        a.key.as_ref() == "w:styleId"
                            && wordx_span::decode_attr_value(&a)
                                .is_ok_and(|v| v.as_ref() == target_id)
                    })
                {
                    match_depth = Some((ev_start, depth));
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || match_depth.is_some() {
                    continue;
                }
                if e.name().as_ref() == "w:style"
                    && e.attributes().flatten().any(|a| {
                        a.key.as_ref() == "w:styleId"
                            && wordx_span::decode_attr_value(&a)
                                .is_ok_and(|v| v.as_ref() == target_id)
                    })
                {
                    return Some(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                let closing_depth = depth;
                depth = depth.saturating_sub(1);
                if let Some((start, d)) = match_depth
                    && d == closing_depth
                    && qn.as_ref() == "w:style"
                {
                    return Some(ByteSpan { start, end: ev_end });
                }
            }
            _ => {}
        }
    }
    None
}

fn ensure_ppr_snap_to_grid_zero(ppr_xml: &str) -> String {
    if ppr_xml.trim().is_empty() {
        return r#"<w:pPr><w:snapToGrid w:val="0"/></w:pPr>"#.to_string();
    }
    const AFTER_SNAP_TO_GRID: &[&str] = &[
        "w:spacing",
        "w:ind",
        "w:contextualSpacing",
        "w:mirrorIndents",
        "w:suppressOverlap",
        "w:jc",
        "w:textDirection",
        "w:textAlignment",
        "w:textboxTightWrap",
        "w:outlineLvl",
        "w:divId",
        "w:cnfStyle",
        "w:rPr",
        "w:sectPr",
        "w:pPrChange",
    ];
    let Some(slot) = scan_direct_child_slot(ppr_xml, "w:pPr", "w:snapToGrid", AFTER_SNAP_TO_GRID)
    else {
        return ppr_xml.to_string();
    };
    if slot.target_span.is_some() {
        return ppr_xml.to_string();
    }
    if slot.root_is_empty
        && ppr_xml
            .as_bytes()
            .get(slot.root_close_start..slot.root_open_end)
            == Some(b"/>")
    {
        let mut out = String::with_capacity(ppr_xml.len() + 32);
        out.push_str(&ppr_xml[..slot.root_close_start]);
        out.push_str(r#"><w:snapToGrid w:val="0"/></w:pPr>"#);
        out.push_str(&ppr_xml[slot.root_open_end..]);
        return out;
    }
    let insert_at = slot.earliest_after.unwrap_or(slot.root_close_start);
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
    let Some(slot) = scan_direct_child_slot(para_xml, "w:p", "w:pPr", &[]) else {
        return;
    };
    if let Some(rel_ppr) = slot.target_span {
        let abs_start = para_span.start + rel_ppr.start;
        let abs_end = para_span.start + rel_ppr.end;
        if abs_end <= max_end {
            let orig = rel_ppr.slice(para_xml);
            let updated = ensure_ppr_snap_to_grid_zero(orig);
            if updated != orig {
                patches.replace(
                    ByteSpan {
                        start: abs_start,
                        end: abs_end,
                    },
                    updated,
                );
            }
        }
    } else if !slot.root_is_empty {
        let abs_pos = para_span.start + slot.root_open_end;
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
    let style_span = find_style_span_by_id(styles_xml, "Bibliography")?;
    let style_slice = style_span.slice(styles_xml);
    const AFTER_STYLE_PPR: &[&str] = &["w:rPr", "w:tblPr", "w:trPr", "w:tcPr", "w:tblStylePr"];
    let slot = scan_direct_child_slot(style_slice, "w:style", "w:pPr", AFTER_STYLE_PPR)?;

    let mut patches = PatchSet::new();
    if let Some(rel_ppr) = slot.target_span {
        let orig = rel_ppr.slice(style_slice);
        let updated = ensure_ppr_snap_to_grid_zero(orig);
        if updated == orig {
            return None;
        }
        patches.replace(
            ByteSpan {
                start: style_span.start + rel_ppr.start,
                end: style_span.start + rel_ppr.end,
            },
            updated,
        );
    } else if slot.root_is_empty
        && style_slice
            .as_bytes()
            .get(slot.root_close_start..slot.root_open_end)
            == Some(b"/>")
    {
        patches.replace(
            ByteSpan {
                start: style_span.start + slot.root_close_start,
                end: style_span.start + slot.root_open_end,
            },
            r#"><w:pPr><w:snapToGrid w:val="0"/></w:pPr></w:style>"#,
        );
    } else {
        let insert_rel = slot.earliest_after.unwrap_or(slot.root_close_start);
        let ins = style_span.start + insert_rel;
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
            ..Default::default()
        };
        return Some(format_gbt_author(&parsed, author_case));
    }
    if let Some((raw_family, raw_rest)) = trimmed.split_once(',') {
        let family = raw_family.trim();
        let (given_opt, suffix_opt, comma_suffix) =
            crate::zotero_db::parse_zotero_firstname_suffix(raw_rest);
        let given = given_opt.unwrap_or_default();
        let suffix = suffix_opt.unwrap_or_default();
        if !family.is_empty()
            && (!given.is_empty() || !suffix.is_empty())
            && !given.contains(',')
            && !suffix.contains(',')
        {
            let parsed = ParsedAuthor {
                family: family.to_string(),
                given: given.clone(),
                suffix,
                comma_suffix,
                is_cjk: contains_cjk(family) || contains_cjk(&given),
                ..Default::default()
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
        if attr.key.as_ref() == "w:val"
            && let Ok(v) = attr.value.parse::<u16>()
        {
            style.size_half_pt = v;
            *found_size = true;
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

// ---------------------------------------------------------------------------
// Spec-compliant CSL 1.0.2 inline-HTML parser & OOXML / RTF renderers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CslVertAlign {
    Sub,
    Super,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct CslStyleState {
    bold: bool,
    italic: bool,
    small_caps: bool,
    vert: Option<CslVertAlign>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CslTagKind {
    Italic,
    Bold,
    Sub,
    Sup,
    SmallCaps,
    Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CslSpanEffect {
    NoCase,
    Css {
        bold: Option<bool>,
        italic: Option<bool>,
        small_caps: Option<bool>,
        vert: Option<Option<CslVertAlign>>,
    },
}

#[derive(Debug, Clone, Copy)]
struct CslTagToken {
    start: usize,
    end: usize,
    is_close: bool,
    kind: CslTagKind,
    span_effect: Option<CslSpanEffect>,
}

#[derive(Debug, Clone)]
struct CslStyledSegment {
    text: String,
    style: CslStyleState,
}

fn parse_csl_tag_kind(name: &str) -> Option<CslTagKind> {
    if name.eq_ignore_ascii_case("i") || name.eq_ignore_ascii_case("em") {
        Some(CslTagKind::Italic)
    } else if name.eq_ignore_ascii_case("b") || name.eq_ignore_ascii_case("strong") {
        Some(CslTagKind::Bold)
    } else if name.eq_ignore_ascii_case("sub") {
        Some(CslTagKind::Sub)
    } else if name.eq_ignore_ascii_case("sup") {
        Some(CslTagKind::Sup)
    } else if name.eq_ignore_ascii_case("sc") {
        Some(CslTagKind::SmallCaps)
    } else if name.eq_ignore_ascii_case("span") {
        Some(CslTagKind::Span)
    } else {
        None
    }
}

fn parse_csl_span_css(raw_css: &str) -> Option<CslSpanEffect> {
    let mut bold = None;
    let mut italic = None;
    let mut small_caps = None;
    let mut vert = None;

    for decl in raw_css.split(';') {
        let trimmed = decl.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (raw_prop, raw_val) = trimmed.split_once(':')?;
        let prop = raw_prop.trim();
        let val = raw_val.trim();
        if prop.is_empty() || !prop.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return None;
        }
        if prop.eq_ignore_ascii_case("font-style") {
            if val.eq_ignore_ascii_case("italic") || val.eq_ignore_ascii_case("oblique") {
                italic = Some(true);
            } else if val.eq_ignore_ascii_case("normal") {
                italic = Some(false);
            }
        } else if prop.eq_ignore_ascii_case("font-weight") {
            if val.eq_ignore_ascii_case("bold")
                || val.eq_ignore_ascii_case("bolder")
                || matches!(val, "700" | "800" | "900")
            {
                bold = Some(true);
            } else if val.eq_ignore_ascii_case("normal") || val == "400" {
                bold = Some(false);
            }
        } else if prop.eq_ignore_ascii_case("font-variant")
            || prop.eq_ignore_ascii_case("font-variant-caps")
        {
            if val.eq_ignore_ascii_case("small-caps") {
                small_caps = Some(true);
            } else if val.eq_ignore_ascii_case("normal") {
                small_caps = Some(false);
            }
        } else if prop.eq_ignore_ascii_case("vertical-align") {
            if val.eq_ignore_ascii_case("sub") {
                vert = Some(Some(CslVertAlign::Sub));
            } else if val.eq_ignore_ascii_case("super") {
                vert = Some(Some(CslVertAlign::Super));
            } else if val.eq_ignore_ascii_case("baseline") {
                vert = Some(None);
            }
        }
    }

    Some(CslSpanEffect::Css {
        bold,
        italic,
        small_caps,
        vert,
    })
}

fn try_parse_csl_tag(bytes: &[u8], start: usize) -> Option<CslTagToken> {
    if bytes.get(start) != Some(&b'<') {
        return None;
    }
    let mut pos = start + 1;
    let is_close = if bytes.get(pos) == Some(&b'/') {
        pos += 1;
        true
    } else {
        false
    };

    let name_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
        pos += 1;
    }
    if pos == name_start {
        return None;
    }
    let name_str = std::str::from_utf8(&bytes[name_start..pos]).ok()?;
    let kind = parse_csl_tag_kind(name_str)?;

    if is_close || kind != CslTagKind::Span {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if bytes.get(pos) == Some(&b'>') {
            return Some(CslTagToken {
                start,
                end: pos + 1,
                is_close,
                kind,
                span_effect: None,
            });
        }
        return None;
    }

    // Opening <span ...>: requires whitespace before attributes.
    if !bytes.get(pos).is_some_and(u8::is_ascii_whitespace) {
        return None;
    }
    let mut css_effect: Option<CslSpanEffect> = None;
    let mut attr_count = 0usize;

    loop {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if bytes.get(pos) == Some(&b'>') {
            if attr_count == 0 {
                return None;
            }
            let effect = css_effect.unwrap_or(CslSpanEffect::NoCase);
            return Some(CslTagToken {
                start,
                end: pos + 1,
                is_close: false,
                kind: CslTagKind::Span,
                span_effect: Some(effect),
            });
        }
        let attr_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
            pos += 1;
        }
        if pos == attr_start {
            return None;
        }
        let attr_name = std::str::from_utf8(&bytes[attr_start..pos]).ok()?;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if bytes.get(pos) != Some(&b'=') {
            return None;
        }
        pos += 1;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let quote = match bytes.get(pos) {
            Some(&b'"') => b'"',
            Some(&b'\'') => b'\'',
            _ => return None,
        };
        pos += 1;
        let val_start = pos;
        while pos < bytes.len() && bytes[pos] != quote && bytes[pos] != b'<' {
            pos += 1;
        }
        if bytes.get(pos) != Some(&quote) {
            return None;
        }
        let attr_val = std::str::from_utf8(&bytes[val_start..pos]).ok()?;
        pos += 1;
        attr_count += 1;

        if attr_name.eq_ignore_ascii_case("class") {
            if !attr_val.trim().eq_ignore_ascii_case("nocase") {
                return None;
            }
        } else if attr_name.eq_ignore_ascii_case("style") {
            css_effect = Some(parse_csl_span_css(attr_val)?);
        } else {
            return None;
        }
        // Require whitespace or immediate '>' after attribute closing quote.
        if !bytes
            .get(pos)
            .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>')
        {
            return None;
        }
    }
}

/// Single-pass HTML entity decoder for CSL text segments (`&amp;`, `&lt;`, `&gt;`,
/// `&quot;`, `&apos;`, `&nbsp;`, `&#NNN;`, `&#xHHH;`). Never double-decodes.
fn decode_csl_html_entities(segment: &str) -> String {
    if !segment.contains('&') {
        return segment.to_string();
    }
    let bytes = segment.as_bytes();
    let mut out = String::with_capacity(segment.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let max_scan = (i + 16).min(bytes.len());
            let mut semi_pos = None;
            let mut j = i + 1;
            while j < max_scan {
                let b = bytes[j];
                if b == b';' {
                    semi_pos = Some(j);
                    break;
                }
                if b == b'&' || b == b'<' || b.is_ascii_whitespace() {
                    break;
                }
                j += 1;
            }
            if let Some(semi) = semi_pos {
                let entity = &segment[i + 1..semi];
                let decoded = match entity {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some('\u{00A0}'),
                    _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                        let hex = &entity[2..];
                        if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                            u32::from_str_radix(hex, 16)
                                .ok()
                                .and_then(char::from_u32)
                                .filter(|c| is_valid_xml_1_0_char(*c))
                        } else {
                            None
                        }
                    }
                    _ if entity.starts_with('#') => {
                        let dec = &entity[1..];
                        if !dec.is_empty() && dec.bytes().all(|b| b.is_ascii_digit()) {
                            dec.parse::<u32>()
                                .ok()
                                .and_then(char::from_u32)
                                .filter(|c| is_valid_xml_1_0_char(*c))
                        } else {
                            None
                        }
                    }
                    _ => None,
                };
                if let Some(ch) = decoded {
                    out.push(ch);
                    i = semi + 1;
                    continue;
                }
            }
            out.push('&');
            i += 1;
        } else if let Some(ch) = segment[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn apply_csl_tag(base: CslStyleState, tok: CslTagToken) -> CslStyleState {
    let mut next = base;
    match tok.kind {
        CslTagKind::Italic => next.italic = true,
        CslTagKind::Bold => next.bold = true,
        CslTagKind::SmallCaps => next.small_caps = true,
        CslTagKind::Sub => next.vert = Some(CslVertAlign::Sub),
        CslTagKind::Sup => next.vert = Some(CslVertAlign::Super),
        CslTagKind::Span => {
            if let Some(CslSpanEffect::Css {
                bold,
                italic,
                small_caps,
                vert,
            }) = tok.span_effect
            {
                if let Some(b) = bold {
                    next.bold = b;
                }
                if let Some(it) = italic {
                    next.italic = it;
                }
                if let Some(sc) = small_caps {
                    next.small_caps = sc;
                }
                if let Some(v) = vert {
                    next.vert = v;
                }
            }
        }
    }
    next
}

fn parse_csl_inline_segments(text: &str, base: CslStyleState) -> Vec<CslStyledSegment> {
    let bytes = text.as_bytes();
    let mut raw_tokens: Vec<CslTagToken> = Vec::new();
    let mut pos = 0usize;
    while pos < bytes.len() {
        if bytes[pos] == b'<' {
            if let Some(tok) = try_parse_csl_tag(bytes, pos) {
                pos = tok.end;
                raw_tokens.push(tok);
                continue;
            }
            pos += 1;
        } else if let Some(ch) = text[pos..].chars().next() {
            pos += ch.len_utf8();
        } else {
            break;
        }
    }

    // Match open and close tokens using an explicit stack; unmatched tags remain literal text.
    let mut matched = vec![false; raw_tokens.len()];
    let mut stack: Vec<(usize, CslTagKind)> = Vec::new();
    for (idx, tok) in raw_tokens.iter().enumerate() {
        if !tok.is_close {
            stack.push((idx, tok.kind));
        } else if let Some(stack_pos) = stack.iter().rposition(|&(_, k)| k == tok.kind) {
            let (open_idx, _) = stack[stack_pos];
            stack.truncate(stack_pos);
            matched[open_idx] = true;
            matched[idx] = true;
        }
    }

    let mut segments: Vec<CslStyledSegment> = Vec::new();
    let mut push_slice = |slice: &str, style: CslStyleState| {
        if slice.is_empty() {
            return;
        }
        let decoded = decode_csl_html_entities(slice);
        if decoded.is_empty() {
            return;
        }
        if let Some(last) = segments.last_mut()
            && last.style == style
        {
            last.text.push_str(&decoded);
        } else {
            segments.push(CslStyledSegment {
                text: decoded,
                style,
            });
        }
    };

    let mut style_stack = vec![base];
    let mut cursor = 0usize;
    for (idx, tok) in raw_tokens.iter().enumerate() {
        if !matched[idx] {
            continue;
        }
        if tok.start > cursor {
            let cur_style = *style_stack.last().unwrap_or(&base);
            push_slice(&text[cursor..tok.start], cur_style);
        }
        if !tok.is_close {
            let cur = *style_stack.last().unwrap_or(&base);
            style_stack.push(apply_csl_tag(cur, *tok));
        } else if style_stack.len() > 1 {
            style_stack.pop();
        }
        cursor = tok.end;
    }
    if cursor < text.len() {
        let cur_style = *style_stack.last().unwrap_or(&base);
        push_slice(&text[cursor..], cur_style);
    }

    segments
}

/// Renders CSL/Zotero inline HTML (`<i>`/`<em>`, `<b>`/`<strong>`, `<sub>`, `<sup>`,
/// `<sc>`, `<span class="nocase">`, `<span style="...">`) into formatted WordprocessingML
/// `<w:r>` runs inheriting `base_style` and `base_superscript`, while preserving literal `<`
/// (e.g. `p < 0.01`, `T < 25 °C`) and decoding HTML entities once before XML escaping.
pub fn csl_html_to_ooxml_runs(text: &str, base_style: &RunStyle, base_superscript: bool) -> String {
    let base_state = CslStyleState {
        bold: false,
        italic: false,
        small_caps: false,
        vert: if base_superscript {
            Some(CslVertAlign::Super)
        } else {
            None
        },
    };
    let segments = parse_csl_inline_segments(text, base_state);
    if segments.is_empty() {
        return RunBuilder::from_style("", base_style)
            .superscript(base_superscript)
            .build_xml();
    }

    let mut out = String::new();
    for seg in segments {
        let mut rb = RunBuilder::from_style(seg.text, base_style)
            .bold(seg.style.bold)
            .italic(seg.style.italic)
            .small_caps(seg.style.small_caps);
        match seg.style.vert {
            Some(CslVertAlign::Super) => rb = rb.superscript(true),
            Some(CslVertAlign::Sub) => rb = rb.subscript(true),
            None => {}
        }
        out.push_str(&rb.build_xml());
    }
    out
}

/// Strips supported CSL inline HTML tags and decodes HTML entities into clean plain text,
/// preserving literal mathematical `<` / `>` and unbalanced tags verbatim.
pub fn strip_csl_inline_html(text: &str) -> String {
    let segments = parse_csl_inline_segments(text, CslStyleState::default());
    let mut out = String::with_capacity(text.len());
    for seg in segments {
        out.push_str(&seg.text);
    }
    out
}

fn push_rtf_escaped_text(out: &mut String, text: &str) {
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str(r"\\"),
            '{' => out.push_str(r"\{"),
            '}' => out.push_str(r"\}"),
            _ => out.push(ch),
        }
    }
}

pub(crate) fn csl_html_to_rtf_with_base(text: &str, base_superscript: bool) -> String {
    let base_state = CslStyleState {
        bold: false,
        italic: false,
        small_caps: false,
        vert: if base_superscript {
            Some(CslVertAlign::Super)
        } else {
            None
        },
    };
    let segments = parse_csl_inline_segments(text, base_state);
    if segments.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(text.len() + 16);
    let mut active = CslStyleState::default();

    for seg in segments {
        if active.vert.is_some() && active.vert != seg.style.vert {
            out.push_str(r"\nosupersub{}");
        }
        if active.small_caps && !seg.style.small_caps {
            out.push_str(r"\scaps0{}");
        }
        if active.italic && !seg.style.italic {
            out.push_str(r"\i0{}");
        }
        if active.bold && !seg.style.bold {
            out.push_str(r"\b0{}");
        }

        let mut opened_any = false;
        if !active.bold && seg.style.bold {
            out.push_str(r"\b");
            opened_any = true;
        }
        if !active.italic && seg.style.italic {
            out.push_str(r"\i");
            opened_any = true;
        }
        if !active.small_caps && seg.style.small_caps {
            out.push_str(r"\scaps");
            opened_any = true;
        }
        if active.vert != seg.style.vert
            && let Some(v) = seg.style.vert
        {
            out.push_str(match v {
                CslVertAlign::Sub => r"\sub",
                CslVertAlign::Super => r"\super",
            });
            opened_any = true;
        }

        if opened_any {
            if seg.text.starts_with(' ') {
                out.push_str("{}");
            } else {
                out.push(' ');
            }
        }
        push_rtf_escaped_text(&mut out, &seg.text);
        active = seg.style;
    }

    if active.vert.is_some() {
        out.push_str(r"\nosupersub{}");
    }
    if active.small_caps {
        out.push_str(r"\scaps0{}");
    }
    if active.italic {
        out.push_str(r"\i0{}");
    }
    if active.bold {
        out.push_str(r"\b0{}");
    }
    out
}

// ---------------------------------------------------------------------------
// Citation removal across body / footnotes / endnotes
// ---------------------------------------------------------------------------

fn civil_from_days(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m as u32, d as u32)
}

fn utc_now_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

struct EnclosingRevision {
    is_ins: bool,
    is_del: bool,
    author: String,
    outer_span: ByteSpan,
}

fn find_enclosing_revision_for_span(
    xml: &str,
    para_span: ByteSpan,
    target: ByteSpan,
) -> Option<EnclosingRevision> {
    let para_xml = para_span.slice(xml);
    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    struct OpenRev {
        is_ins: bool,
        is_del: bool,
        author: String,
        abs_start: usize,
    }
    let mut fallback_depth = 0usize;
    let mut rev_stack: Vec<OpenRev> = Vec::new();
    let mut best: Option<EnclosingRevision> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Start(ref e) if e.name().as_ref() == "mc:Fallback" => {
                fallback_depth += 1;
            }
            Event::End(ref e) if e.name().as_ref() == "mc:Fallback" => {
                fallback_depth = fallback_depth.saturating_sub(1);
            }
            _ if fallback_depth > 0 => {}
            Event::Start(ref e)
                if matches!(
                    e.name().as_ref(),
                    "w:ins" | "w:del" | "w:moveFrom" | "w:moveTo"
                ) =>
            {
                let qn = e.name();
                let is_ins = qn.as_ref() == "w:ins";
                let is_del = matches!(qn.as_ref(), "w:del" | "w:moveFrom");
                let mut author = String::new();
                for attr in e.attributes().flatten() {
                    if attr.key.as_ref() == "w:author"
                        && let Ok(val) = wordx_span::decode_attr_value(&attr)
                    {
                        author = val.into_owned();
                    }
                }
                rev_stack.push(OpenRev {
                    is_ins,
                    is_del,
                    author,
                    abs_start: para_span.start + ev_start,
                });
            }
            Event::End(ref e)
                if matches!(
                    e.name().as_ref(),
                    "w:ins" | "w:del" | "w:moveFrom" | "w:moveTo"
                ) =>
            {
                if let Some(open) = rev_stack.pop() {
                    let abs_end = para_span.start + ev_end;
                    if open.abs_start <= target.start && target.end <= abs_end {
                        best = Some(EnclosingRevision {
                            is_ins: open.is_ins,
                            is_del: open.is_del,
                            author: open.author,
                            outer_span: ByteSpan {
                                start: open.abs_start,
                                end: abs_end,
                            },
                        });
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    best
}

fn spans_overlap_bytes(a: ByteSpan, b: ByteSpan) -> bool {
    a.start < b.end && b.start < a.end
}

#[derive(Deserialize)]
struct CitationIdOnly {
    #[serde(rename = "citationID", default)]
    citation_id: Option<String>,
}

/// Per-part lookup index for resolving post-sync display text by `citationID` or field index
/// in `O(F + G)` instead of rescanning and reparsing every field payload per merged group.
struct PostSyncCitationIndex<'a> {
    by_citation_id: HashMap<String, &'a str>,
    by_field_index: HashMap<usize, &'a str>,
}

impl<'a> PostSyncCitationIndex<'a> {
    fn build(idx: &'a DocumentIndex) -> Self {
        let mut by_citation_id = HashMap::new();
        let mut by_field_index = HashMap::with_capacity(idx.fields.len());
        for f in &idx.fields {
            by_field_index
                .entry(f.index)
                .or_insert(f.display_text.as_str());
            if let Some(cid) = extract_zotero_json_slice(&f.instr_text)
                .and_then(|s| serde_json::from_str::<CitationIdOnly>(s).ok())
                .and_then(|c| c.citation_id)
            {
                by_citation_id.entry(cid).or_insert(f.display_text.as_str());
            }
        }
        Self {
            by_citation_id,
            by_field_index,
        }
    }

    fn resolve_display_text(
        &self,
        target_citation_id: Option<&str>,
        target_field_index: usize,
    ) -> &str {
        if let Some(cid) = target_citation_id {
            self.by_citation_id.get(cid).copied().unwrap_or("")
        } else {
            self.by_field_index
                .get(&target_field_index)
                .copied()
                .unwrap_or("")
        }
    }
}

/// Per-part sorted field-span index supporting `O(log F)` checks for whether any field
/// lies completely inside `[gap_start, gap_end]`.
struct FieldSpanIndex {
    spans: Vec<(usize, usize)>,
    suffix_min_end: Vec<usize>,
}

impl FieldSpanIndex {
    fn build(fields: &[wordx_span::FieldSpan]) -> Self {
        let mut spans: Vec<(usize, usize)> = fields
            .iter()
            .map(|f| (f.full_span.start, f.full_span.end))
            .collect();
        spans.sort_unstable();
        let mut suffix_min_end = vec![0usize; spans.len()];
        let mut running_min = usize::MAX;
        for i in (0..spans.len()).rev() {
            running_min = running_min.min(spans[i].1);
            suffix_min_end[i] = running_min;
        }
        Self {
            spans,
            suffix_min_end,
        }
    }

    fn has_field_within(&self, gap_start: usize, gap_end: usize) -> bool {
        let k = self.spans.partition_point(|&(start, _)| start < gap_start);
        k < self.spans.len() && self.suffix_min_end[k] <= gap_end
    }
}

struct BrefEntry<'a> {
    id: &'a str,
    bm_start: usize,
    bm_end: usize,
    start_span: ByteSpan,
    end_span: Option<ByteSpan>,
    touches_surviving_field: bool,
}

/// Per-part interval index over `ZOTERO_BREF_*` bookmarks and surviving fields,
/// replacing repeated `O(B + F)` linear scans per removed or absorbed citation field.
struct BrefFieldIndex<'a> {
    entries: Vec<BrefEntry<'a>>,
    prefix_max_end: Vec<usize>,
}

impl<'a> BrefFieldIndex<'a> {
    fn build(idx: &'a DocumentIndex, removed_field_indices: &HashSet<usize>) -> Self {
        let mut surviving_fields: Vec<(usize, usize)> = idx
            .fields
            .iter()
            .filter(|f| !removed_field_indices.contains(&f.index))
            .map(|f| (f.full_span.start, f.full_span.end))
            .collect();
        surviving_fields.sort_unstable();
        let mut surviving_prefix_max_end = Vec::with_capacity(surviving_fields.len());
        let mut max_end = 0usize;
        for &(_, end) in &surviving_fields {
            max_end = max_end.max(end);
            surviving_prefix_max_end.push(max_end);
        }

        let overlaps_surviving = |bm_start: usize, bm_end: usize| -> bool {
            let count = surviving_fields.partition_point(|&(s, _)| s < bm_end);
            count > 0 && surviving_prefix_max_end[count - 1] > bm_start
        };

        let mut entries: Vec<BrefEntry<'a>> = idx
            .bookmarks
            .iter()
            .filter(|bm| bm.name.starts_with("ZOTERO_BREF_"))
            .map(|bm| {
                let bm_start = bm.start_span.start;
                let bm_end = bm.end_span.map(|e| e.end).unwrap_or(bm.start_span.end);
                let touches_surviving_field = overlaps_surviving(bm_start, bm_end);
                BrefEntry {
                    id: bm.id.as_str(),
                    bm_start,
                    bm_end,
                    start_span: bm.start_span,
                    end_span: bm.end_span,
                    touches_surviving_field,
                }
            })
            .collect();
        entries.sort_unstable_by_key(|e| (e.bm_start, e.bm_end));

        let mut prefix_max_end = Vec::with_capacity(entries.len());
        let mut bm_max_end = 0usize;
        for entry in &entries {
            bm_max_end = bm_max_end.max(entry.bm_end);
            prefix_max_end.push(bm_max_end);
        }

        Self {
            entries,
            prefix_max_end,
        }
    }

    fn collect_for_field(
        &self,
        field: &wordx_span::FieldSpan,
        extra_bm_deletes: &mut Vec<ByteSpan>,
    ) -> (HashSet<String>, HashSet<String>, usize) {
        let mut surviving_bref_ids: HashSet<String> = HashSet::new();
        let mut removed_bref_ids: HashSet<String> = HashSet::new();
        let mut removed_count = 0usize;

        let hi = self
            .entries
            .partition_point(|e| e.bm_start <= field.full_span.end);
        let lo = self.prefix_max_end[..hi].partition_point(|&m| m < field.full_span.start);

        for entry in &self.entries[lo..hi] {
            if entry.bm_end < field.full_span.start {
                continue;
            }
            if entry.touches_surviving_field {
                surviving_bref_ids.insert(entry.id.to_string());
                continue;
            }
            removed_bref_ids.insert(entry.id.to_string());
            removed_count += 1;
            if entry.start_span.end <= field.full_span.start
                || entry.start_span.start >= field.full_span.end
            {
                extra_bm_deletes.push(entry.start_span);
            }
            if let Some(end_sp) = entry.end_span
                && (end_sp.end <= field.full_span.start || end_sp.start >= field.full_span.end)
            {
                extra_bm_deletes.push(end_sp);
            }
        }
        (surviving_bref_ids, removed_bref_ids, removed_count)
    }
}

fn apply_extra_bookmark_deletes(
    mut extra_bm_deletes: Vec<ByteSpan>,
    occupied_spans: &mut Vec<ByteSpan>,
    patches: &mut PatchSet,
) {
    if extra_bm_deletes.is_empty() {
        return;
    }
    extra_bm_deletes.sort_unstable_by_key(|s| (s.start, s.end));
    extra_bm_deletes.dedup();

    occupied_spans.sort_unstable_by_key(|s| (s.start, s.end));
    let mut merged: Vec<ByteSpan> = Vec::with_capacity(occupied_spans.len());
    for &sp in occupied_spans.iter() {
        if let Some(last) = merged.last_mut()
            && sp.start < last.end
        {
            last.end = last.end.max(sp.end);
        } else {
            merged.push(sp);
        }
    }

    let mut occ_idx = 0usize;
    let mut last_added: Option<ByteSpan> = None;
    for bm_sp in extra_bm_deletes {
        while occ_idx < merged.len() && merged[occ_idx].end <= bm_sp.start {
            occ_idx += 1;
        }
        let overlaps_occupied =
            occ_idx < merged.len() && spans_overlap_bytes(merged[occ_idx], bm_sp);
        let overlaps_added = last_added.is_some_and(|prev| spans_overlap_bytes(prev, bm_sp));
        if !overlaps_occupied && !overlaps_added {
            patches.delete(bm_sp);
            occupied_spans.push(bm_sp);
            if last_added.is_none_or(|prev| bm_sp.end > prev.end) {
                last_added = Some(bm_sp);
            }
        }
    }
}

fn convert_display_slice_to_del_runs(display_slice: &str) -> (String, String) {
    let wrapped = format!("<w:p>{display_slice}</w:p>");
    let mut reader = Reader::from_str(&wrapped);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;

    let mut del_runs = String::new();
    let mut zotero_bref_ids: HashSet<String> = HashSet::new();
    let mut preserved_bms = String::new();

    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut run_depth = 0usize;
    let mut run_rpr = String::new();
    let mut run_del_segments = String::new();
    let mut rpr_depth = 0usize;
    let mut rpr_start = 0usize;
    let mut in_wt = false;
    let mut cur_wt_text = String::new();
    let mut open_bm_start: Option<(usize, Option<String>, bool)> = None;
    let mut open_bm_end: Option<(usize, Option<String>)> = None;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if del_depth > 0 {
                    del_depth += 1;
                    continue;
                }
                if rpr_depth > 0 {
                    if qn.as_ref() == "w:rPr" {
                        rpr_depth += 1;
                    }
                    continue;
                }
                match qn.as_ref() {
                    "w:del" | "w:moveFrom" => {
                        del_depth = 1;
                    }
                    "w:r" => {
                        if run_depth == 0 {
                            run_rpr.clear();
                            run_del_segments.clear();
                            rpr_depth = 0;
                        }
                        run_depth += 1;
                    }
                    "w:rPr" if run_depth == 1 => {
                        rpr_start = ev_start;
                        rpr_depth = 1;
                    }
                    "w:t" if run_depth == 1 => {
                        in_wt = true;
                        cur_wt_text.clear();
                    }
                    "w:bookmarkStart" => {
                        let mut id = None;
                        let mut is_bref = false;
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                "w:id" => id = Some(attr.value.to_string()),
                                "w:name" if attr.value.starts_with("ZOTERO_BREF_") => {
                                    is_bref = true
                                }
                                _ => {}
                            }
                        }
                        open_bm_start = Some((ev_start, id, is_bref));
                    }
                    "w:bookmarkEnd" => {
                        let id = e
                            .attributes()
                            .flatten()
                            .find(|a| a.key.as_ref() == "w:id")
                            .map(|a| a.value.to_string());
                        open_bm_end = Some((ev_start, id));
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || del_depth > 0 || rpr_depth > 0 {
                    continue;
                }
                match e.name().as_ref() {
                    "w:rPr" if run_depth == 1 => {
                        run_rpr = wrapped[ev_start..ev_end].to_string();
                    }
                    "w:bookmarkStart" => {
                        let mut id = None;
                        let mut is_bref = false;
                        for attr in e.attributes().flatten() {
                            match attr.key.as_ref() {
                                "w:id" => id = Some(attr.value.to_string()),
                                "w:name" if attr.value.starts_with("ZOTERO_BREF_") => {
                                    is_bref = true
                                }
                                _ => {}
                            }
                        }
                        if is_bref && let Some(bm_id) = id {
                            zotero_bref_ids.insert(bm_id);
                        } else if !is_bref {
                            preserved_bms.push_str(&wrapped[ev_start..ev_end]);
                        }
                    }
                    "w:bookmarkEnd" => {
                        let id = e
                            .attributes()
                            .flatten()
                            .find(|a| a.key.as_ref() == "w:id")
                            .map(|a| a.value.to_string());
                        if !id.as_ref().is_some_and(|i| zotero_bref_ids.contains(i)) {
                            preserved_bms.push_str(&wrapped[ev_start..ev_end]);
                        }
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if del_depth > 0 {
                    del_depth -= 1;
                    continue;
                }
                if rpr_depth > 0 {
                    if qn.as_ref() == "w:rPr" {
                        rpr_depth -= 1;
                        if rpr_depth == 0 {
                            run_rpr = wrapped[rpr_start..ev_end].to_string();
                        }
                    }
                    continue;
                }
                match qn.as_ref() {
                    "w:t" if run_depth == 1 && in_wt => {
                        in_wt = false;
                        if !cur_wt_text.is_empty() {
                            run_del_segments.push_str(&format!(
                                "<w:delText{}>{}</w:delText>",
                                space_preserve_attr(&cur_wt_text),
                                escape_xml_text(&cur_wt_text)
                            ));
                        }
                    }
                    "w:r" if run_depth > 0 => {
                        run_depth -= 1;
                        if run_depth == 0 {
                            rpr_depth = 0;
                            in_wt = false;
                            if !run_del_segments.is_empty() {
                                del_runs
                                    .push_str(&format!("<w:r>{run_rpr}{run_del_segments}</w:r>"));
                            }
                        }
                    }
                    "w:bookmarkStart" => {
                        if let Some((s, id, is_bref)) = open_bm_start.take() {
                            if is_bref && let Some(bm_id) = id {
                                zotero_bref_ids.insert(bm_id);
                            } else if !is_bref {
                                preserved_bms.push_str(&wrapped[s..ev_end]);
                            }
                        }
                    }
                    "w:bookmarkEnd" => {
                        if let Some((s, id)) = open_bm_end.take()
                            && !id.as_ref().is_some_and(|i| zotero_bref_ids.contains(i))
                        {
                            preserved_bms.push_str(&wrapped[s..ev_end]);
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(ref e)
                if fallback_depth == 0 && del_depth == 0 && rpr_depth == 0 && in_wt =>
            {
                cur_wt_text.push_str(&e.xml10_content());
            }
            Event::GeneralRef(ref e)
                if fallback_depth == 0 && del_depth == 0 && rpr_depth == 0 && in_wt =>
            {
                if let Ok(dec) = wordx_span::decode_general_ref(e) {
                    cur_wt_text.push_str(&dec);
                }
            }
            _ => {}
        }
    }

    (del_runs, preserved_bms)
}

fn pick_unique_sentinel(xml: &str, base: &str) -> String {
    if !xml.contains(base) {
        return format!("<!--{base}-->");
    }
    let mut n = 1usize;
    loop {
        let cand = format!("{base}-{n}");
        if !xml.contains(&cand) {
            return format!("<!--{cand}-->");
        }
        n += 1;
    }
}

fn is_closing_cite_punct(ch: char) -> bool {
    matches!(
        ch,
        '.' | ','
            | ';'
            | ':'
            | '!'
            | '?'
            | ')'
            | ']'
            | '}'
            | '。'
            | '，'
            | '；'
            | '：'
            | '！'
            | '？'
            | '、'
            | '）'
            | '」'
            | '》'
    )
}

fn is_opening_cite_punct(ch: char) -> bool {
    matches!(ch, '(' | '[' | '（' | '「' | '《')
}

fn is_cite_space_char(ch: char) -> bool {
    ch == ' ' || ch == '\u{00A0}'
}

fn trim_trailing_cite_spaces(s: &str) -> String {
    s.trim_end_matches(is_cite_space_char).to_string()
}

fn trim_leading_cite_spaces(s: &str) -> String {
    s.trim_start_matches(is_cite_space_char).to_string()
}

fn collect_marked_paragraph_cleanup_patches(
    para_xml: &str,
    base_offset: usize,
    marker_body: &str,
    patches: &mut PatchSet,
) -> Result<(), CiteError> {
    #[derive(Clone)]
    struct TextSlot {
        wt_span: ByteSpan,
        run_span: ByteSpan,
        run_pure_single_wt: bool,
        text: String,
        dirty: bool,
    }
    enum SlotKind {
        Text(usize),
        Marker(ByteSpan),
        Barrier,
    }

    let mut reader = Reader::from_str(para_xml);
    reader.config_mut().trim_text(false);

    let mut text_slots: Vec<TextSlot> = Vec::new();
    let mut slots: Vec<SlotKind> = Vec::new();

    let mut fallback_depth = 0usize;
    let mut p_depth = 0usize;
    let mut embedded_depth = 0usize;
    let mut ppr_depth = 0usize;
    let mut del_depth = 0usize;
    let mut run_depth = 0usize;
    let mut run_start = 0usize;
    let mut run_wt_count = 0usize;
    let mut run_has_non_wt = false;
    let mut run_slot_indices: Vec<usize> = Vec::new();
    let mut rpr_depth = 0usize;
    let mut in_wt = false;
    let mut wt_start = 0usize;
    let mut wt_text = String::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| wordx_span::SpanError::XmlParse {
                offset: base_offset + ev_start,
                detail: e.to_string(),
            })?;
        let ev_end = reader.buffer_position() as usize;

        match ev {
            Event::Eof => break,
            Event::Comment(ref c) => {
                if fallback_depth == 0
                    && embedded_depth == 0
                    && p_depth == 1
                    && ppr_depth == 0
                    && del_depth == 0
                    && rpr_depth == 0
                    && c.as_ref().trim() == marker_body
                {
                    slots.push(SlotKind::Marker(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    }));
                }
            }
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if embedded_depth > 0 {
                    embedded_depth += 1;
                    continue;
                }
                if qn.as_ref() == "w:p" {
                    p_depth += 1;
                    continue;
                }
                if p_depth != 1 {
                    continue;
                }
                if ppr_depth > 0 {
                    ppr_depth += 1;
                    continue;
                }
                if del_depth > 0 {
                    del_depth += 1;
                    continue;
                }
                if rpr_depth > 0 {
                    rpr_depth += 1;
                    continue;
                }
                match qn.as_ref() {
                    "w:pPr" => ppr_depth = 1,
                    "w:del" | "w:moveFrom" => {
                        del_depth = 1;
                        slots.push(SlotKind::Barrier);
                    }
                    "m:oMath" | "m:oMathPara" | "w:drawing" | "w:pict" | "w:object" => {
                        if run_depth > 0 {
                            run_has_non_wt = true;
                        }
                        slots.push(SlotKind::Barrier);
                        embedded_depth = 1;
                    }
                    "w:r" => {
                        if run_depth == 0 {
                            run_start = ev_start;
                            run_wt_count = 0;
                            run_has_non_wt = false;
                            run_slot_indices.clear();
                            rpr_depth = 0;
                        } else {
                            run_has_non_wt = true;
                        }
                        run_depth += 1;
                    }
                    "w:rPr" if run_depth == 1 => rpr_depth = 1,
                    "w:t" if run_depth == 1 => {
                        in_wt = true;
                        wt_start = ev_start;
                        wt_text.clear();
                    }
                    _ if run_depth > 0 => {
                        run_has_non_wt = true;
                        if matches!(
                            qn.as_ref(),
                            "w:tab" | "w:br" | "w:cr" | "w:sym" | "w:fldChar"
                        ) {
                            slots.push(SlotKind::Barrier);
                        }
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0
                    || embedded_depth > 0
                    || p_depth != 1
                    || ppr_depth > 0
                    || del_depth > 0
                    || rpr_depth > 0
                {
                    continue;
                }
                let qn = e.name();
                if run_depth > 0 {
                    if run_depth == 1 && qn.as_ref() == "w:rPr" {
                        // Empty <w:rPr/> does not add visible run content.
                    } else if run_depth == 1 && qn.as_ref() == "w:t" {
                        run_wt_count += 1;
                        let ts_idx = text_slots.len();
                        text_slots.push(TextSlot {
                            wt_span: ByteSpan {
                                start: ev_start,
                                end: ev_end,
                            },
                            run_span: ByteSpan { start: 0, end: 0 },
                            run_pure_single_wt: false,
                            text: String::new(),
                            dirty: false,
                        });
                        run_slot_indices.push(ts_idx);
                        slots.push(SlotKind::Text(ts_idx));
                    } else {
                        run_has_non_wt = true;
                        if matches!(
                            qn.as_ref(),
                            "w:tab" | "w:br" | "w:cr" | "w:sym" | "w:fldChar" | "w:drawing"
                        ) {
                            slots.push(SlotKind::Barrier);
                        }
                    }
                } else if matches!(qn.as_ref(), "m:oMath" | "w:drawing" | "w:tab" | "w:br") {
                    slots.push(SlotKind::Barrier);
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if embedded_depth > 0 {
                    embedded_depth -= 1;
                    continue;
                }
                if qn.as_ref() == "w:p" {
                    p_depth = p_depth.saturating_sub(1);
                    continue;
                }
                if p_depth != 1 {
                    continue;
                }
                if ppr_depth > 0 {
                    ppr_depth -= 1;
                    continue;
                }
                if del_depth > 0 {
                    del_depth -= 1;
                    continue;
                }
                if rpr_depth > 0 {
                    rpr_depth -= 1;
                    continue;
                }
                match qn.as_ref() {
                    "w:t" if run_depth == 1 && in_wt => {
                        in_wt = false;
                        run_wt_count += 1;
                        let ts_idx = text_slots.len();
                        text_slots.push(TextSlot {
                            wt_span: ByteSpan {
                                start: wt_start,
                                end: ev_end,
                            },
                            run_span: ByteSpan { start: 0, end: 0 },
                            run_pure_single_wt: false,
                            text: std::mem::take(&mut wt_text),
                            dirty: false,
                        });
                        run_slot_indices.push(ts_idx);
                        slots.push(SlotKind::Text(ts_idx));
                    }
                    "w:r" if run_depth > 0 => {
                        run_depth -= 1;
                        if run_depth == 0 {
                            rpr_depth = 0;
                            in_wt = false;
                            let pure_single = !run_has_non_wt && run_wt_count == 1;
                            let span = ByteSpan {
                                start: run_start,
                                end: ev_end,
                            };
                            for &ts_idx in &run_slot_indices {
                                text_slots[ts_idx].run_span = span;
                                text_slots[ts_idx].run_pure_single_wt = pure_single;
                            }
                        }
                    }
                    _ => {}
                }
            }
            Event::Text(ref e)
                if fallback_depth == 0
                    && embedded_depth == 0
                    && p_depth == 1
                    && ppr_depth == 0
                    && del_depth == 0
                    && rpr_depth == 0
                    && in_wt =>
            {
                wt_text.push_str(&e.xml10_content());
            }
            Event::GeneralRef(ref e)
                if fallback_depth == 0
                    && embedded_depth == 0
                    && p_depth == 1
                    && ppr_depth == 0
                    && del_depth == 0
                    && rpr_depth == 0
                    && in_wt =>
            {
                if let Ok(dec) = wordx_span::decode_general_ref(e) {
                    wt_text.push_str(&dec);
                }
            }
            _ => {}
        }
    }

    // Step 1: Collapse pure-whitespace runs trapped strictly between two markers.
    let marker_indices: Vec<usize> = slots
        .iter()
        .enumerate()
        .filter_map(|(idx, s)| matches!(s, SlotKind::Marker(_)).then_some(idx))
        .collect();
    for pair in marker_indices.windows(2) {
        let left = pair[0];
        let right = pair[1];
        let mut only_spaces = true;
        for slot in &slots[left + 1..right] {
            match slot {
                SlotKind::Text(ts_idx) => {
                    if !text_slots[*ts_idx].text.chars().all(is_cite_space_char) {
                        only_spaces = false;
                        break;
                    }
                }
                SlotKind::Barrier | SlotKind::Marker(_) => {
                    only_spaces = false;
                    break;
                }
            }
        }
        if only_spaces {
            for slot in &slots[left + 1..right] {
                if let SlotKind::Text(ts_idx) = slot
                    && !text_slots[*ts_idx].text.is_empty()
                {
                    text_slots[*ts_idx].text.clear();
                    text_slots[*ts_idx].dirty = true;
                }
            }
        }
    }

    // Step 2: Clean boundary whitespace around each marker in document order.
    for &m_idx in &marker_indices {
        let mut prev_slot: Option<usize> = None;
        let mut prev_hit_barrier = false;
        for slot in slots[..m_idx].iter().rev() {
            match slot {
                SlotKind::Text(ts_idx) if !text_slots[*ts_idx].text.is_empty() => {
                    prev_slot = Some(*ts_idx);
                    break;
                }
                SlotKind::Barrier => {
                    prev_hit_barrier = true;
                    break;
                }
                _ => {}
            }
        }

        let mut next_slot: Option<usize> = None;
        let mut next_hit_barrier = false;
        for slot in &slots[m_idx + 1..] {
            match slot {
                SlotKind::Text(ts_idx) if !text_slots[*ts_idx].text.is_empty() => {
                    next_slot = Some(*ts_idx);
                    break;
                }
                SlotKind::Barrier => {
                    next_hit_barrier = true;
                    break;
                }
                _ => {}
            }
        }

        let prev_ends_space = prev_slot
            .and_then(|idx| text_slots[idx].text.chars().last())
            .is_some_and(is_cite_space_char);
        let prev_ends_open = prev_slot
            .and_then(|idx| text_slots[idx].text.chars().last())
            .is_some_and(is_opening_cite_punct);
        let next_first_char = next_slot.and_then(|idx| text_slots[idx].text.chars().next());
        let next_starts_space = next_first_char.is_some_and(is_cite_space_char);
        let next_starts_close = next_first_char.is_some_and(is_closing_cite_punct);

        if prev_ends_space && next_starts_close {
            if let Some(p_idx) = prev_slot {
                text_slots[p_idx].text = trim_trailing_cite_spaces(&text_slots[p_idx].text);
                text_slots[p_idx].dirty = true;
            }
        } else if prev_ends_space && next_starts_space {
            if let Some(p_idx) = prev_slot {
                text_slots[p_idx].text = trim_trailing_cite_spaces(&text_slots[p_idx].text);
                text_slots[p_idx].dirty = true;
            }
            if let Some(n_idx) = next_slot {
                let trimmed = trim_leading_cite_spaces(&text_slots[n_idx].text);
                let normalized = format!(" {trimmed}");
                if text_slots[n_idx].text != normalized {
                    text_slots[n_idx].text = normalized;
                    text_slots[n_idx].dirty = true;
                }
            }
        } else if prev_slot.is_none()
            && !prev_hit_barrier
            && next_starts_space
            && let Some(n_idx) = next_slot
        {
            text_slots[n_idx].text = trim_leading_cite_spaces(&text_slots[n_idx].text);
            text_slots[n_idx].dirty = true;
        } else if next_slot.is_none()
            && !next_hit_barrier
            && prev_ends_space
            && let Some(p_idx) = prev_slot
        {
            text_slots[p_idx].text = trim_trailing_cite_spaces(&text_slots[p_idx].text);
            text_slots[p_idx].dirty = true;
        } else if prev_ends_open
            && next_starts_space
            && let Some(n_idx) = next_slot
        {
            text_slots[n_idx].text = trim_leading_cite_spaces(&text_slots[n_idx].text);
            text_slots[n_idx].dirty = true;
        }
    }

    for slot in &slots {
        if let SlotKind::Marker(span) = slot {
            patches.delete(ByteSpan {
                start: base_offset + span.start,
                end: base_offset + span.end,
            });
        }
    }
    for ts in text_slots {
        if !ts.dirty {
            continue;
        }
        if ts.text.is_empty() && ts.run_pure_single_wt {
            patches.delete(ByteSpan {
                start: base_offset + ts.run_span.start,
                end: base_offset + ts.run_span.end,
            });
        } else {
            let replacement = if ts.text.is_empty() {
                "<w:t></w:t>".to_string()
            } else {
                format!(
                    "<w:t{}>{}</w:t>",
                    space_preserve_attr(&ts.text),
                    escape_xml_text(&ts.text)
                )
            };
            patches.replace(
                ByteSpan {
                    start: base_offset + ts.wt_span.start,
                    end: base_offset + ts.wt_span.end,
                },
                replacement,
            );
        }
    }

    Ok(())
}

#[cfg(test)]
fn cleanup_marked_paragraph(para_xml: &str, marker_body: &str) -> Result<String, CiteError> {
    let mut patches = PatchSet::new();
    collect_marked_paragraph_cleanup_patches(para_xml, 0, marker_body, &mut patches)?;
    Ok(patches.apply(para_xml)?)
}

fn collapse_empty_ins_wrappers_impl(
    xml: &str,
    marker_body: Option<&str>,
) -> Result<String, CiteError> {
    if !xml.contains("<w:ins") && marker_body.is_none() {
        return Ok(xml.to_string());
    }
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut fallback_depth = 0usize;
    let mut prop_or_change_depth = 0usize;
    let mut stack: Vec<(usize, bool, bool)> = Vec::new();
    let mut empty_candidates: Vec<ByteSpan> = Vec::new();
    let mut marker_deletes: Vec<ByteSpan> = Vec::new();

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Comment(ref c) => {
                if fallback_depth == 0
                    && prop_or_change_depth == 0
                    && marker_body.is_some_and(|mb| c.as_ref().trim() == mb)
                {
                    marker_deletes.push(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                    if let Some(top) = stack.last_mut() {
                        top.2 = true;
                    }
                }
            }
            Event::Start(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if prop_or_change_depth > 0 {
                    prop_or_change_depth += 1;
                    continue;
                }
                if matches!(
                    qn.as_ref(),
                    "w:pPr"
                        | "w:rPr"
                        | "w:trPr"
                        | "w:tcPr"
                        | "w:tblPr"
                        | "w:tblPrEx"
                        | "w:sectPr"
                        | "w:pPrChange"
                        | "w:rPrChange"
                        | "w:trPrChange"
                        | "w:tcPrChange"
                        | "w:tblPrChange"
                        | "w:tblPrExChange"
                        | "w:sectPrChange"
                        | "w:tblGridChange"
                        | "w:numberingChange"
                ) {
                    if let Some(top) = stack.last_mut() {
                        top.1 = true;
                    }
                    prop_or_change_depth = 1;
                    continue;
                }
                if qn.as_ref() == "w:ins" {
                    stack.push((ev_start, false, false));
                } else if let Some(top) = stack.last_mut() {
                    top.1 = true;
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || prop_or_change_depth > 0 {
                    continue;
                }
                if e.name().as_ref() == "w:ins" {
                    if marker_body.is_none() {
                        empty_candidates.push(ByteSpan {
                            start: ev_start,
                            end: ev_end,
                        });
                    }
                } else if let Some(top) = stack.last_mut() {
                    top.1 = true;
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                if qn.as_ref() == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if prop_or_change_depth > 0 {
                    prop_or_change_depth -= 1;
                    continue;
                }
                if qn.as_ref() == "w:ins"
                    && let Some((start, has_content, has_marker)) = stack.pop()
                {
                    if has_content {
                        if let Some(parent) = stack.last_mut() {
                            parent.1 = true;
                            if has_marker {
                                parent.2 = true;
                            }
                        }
                    } else {
                        if marker_body.is_none() || has_marker {
                            empty_candidates.push(ByteSpan { start, end: ev_end });
                        }
                        if has_marker && let Some(parent) = stack.last_mut() {
                            parent.2 = true;
                        }
                    }
                }
            }
            Event::Text(ref e) if fallback_depth == 0 && prop_or_change_depth == 0 => {
                if let Some(top) = stack.last_mut()
                    && !e.xml10_content().trim().is_empty()
                {
                    top.1 = true;
                }
            }
            Event::GeneralRef(_) if fallback_depth == 0 && prop_or_change_depth == 0 => {
                if let Some(top) = stack.last_mut() {
                    top.1 = true;
                }
            }
            _ => {}
        }
    }

    empty_candidates.extend(marker_deletes);
    if empty_candidates.is_empty() {
        return Ok(xml.to_string());
    }

    empty_candidates.sort_by_key(|sp| (sp.start, std::cmp::Reverse(sp.end)));
    let mut patches = PatchSet::new();
    let mut last_deleted_end = 0usize;
    for sp in empty_candidates {
        if sp.start < last_deleted_end {
            continue;
        }
        patches.delete(sp);
        last_deleted_end = sp.end;
    }

    if patches.is_empty() {
        Ok(xml.to_string())
    } else {
        Ok(patches.apply(xml)?)
    }
}

#[cfg(test)]
fn collapse_empty_ins_wrappers(xml: &str) -> Result<String, CiteError> {
    collapse_empty_ins_wrappers_impl(xml, None)
}

fn infer_preview_style_from_parts(parts: &[(&str, &str)]) -> PreviewCiteStyle {
    for &(name, xml) in parts {
        if name == "word/styles.xml" {
            continue;
        }
        let Ok(index) = DocumentIndex::parse(xml) else {
            continue;
        };
        for field in &index.fields {
            if classify_instr(&field.instr_text) != CitationKind::ZoteroItem {
                continue;
            }
            let trimmed = field.display_text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let slice = field.full_span.slice(xml);
            let is_super = has_live_superscript(slice)
                || extract_zotero_json_slice(&field.instr_text)
                    .is_some_and(|s| s.contains(r"\super"));
            if is_super && trimmed.starts_with('[') {
                return PreviewCiteStyle::Gbt7714Numeric;
            }
            if is_super && trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                return PreviewCiteStyle::NatureNumeric;
            }
            if !is_super
                && trimmed.starts_with('[')
                && trimmed[1..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit())
            {
                return PreviewCiteStyle::IeeeNumeric;
            }
            if trimmed.starts_with('(') {
                return PreviewCiteStyle::AuthorYear;
            }
        }
    }
    PreviewCiteStyle::NatureNumeric
}

/// Removes or shrinks `ADDIN ZOTERO_ITEM CSL_CITATION` fields across OOXML parts
/// (`word/document.xml`, `word/footnotes.xml`, `word/endnotes.xml`).
///
/// - When `opts.field_ids` is specified alone, removes matching fields completely.
/// - When `opts.keys` is specified alone, strips matching items across all citations (removing
///   fields whose `citationItems` become empty, shrinking multi-item fields otherwise).
/// - When both `opts.field_ids` and `opts.keys` are specified, restricts key removal to those fields.
/// - Deletes only `ZOTERO_BREF_*` bookmarks exclusively tied to removed fields while preserving
///   `_GoBack`, `_Ref*`, and other fields' bookmarks.
/// - Optionally cleans surrounding whitespace (`opts.trim_whitespace`), emits Track Changes
///   `<w:del><w:r><w:delText>` (`opts.track`), and re-syncs remaining citation previews (`opts.sync_previews`).
pub fn remove_zotero_citation_fields(
    parts: &[(&str, &str)],
    opts: &CiteRemoveOptions,
) -> Result<(Vec<(String, String)>, CiteRemoveReport), CiteError> {
    let cleaned_ids: Vec<String> = opts
        .field_ids
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let cleaned_keys: Vec<String> = opts
        .keys
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    if cleaned_ids.is_empty() && cleaned_keys.is_empty() {
        return Err(CiteError::BibParse(
            "specify at least one field selector or item key to remove".to_string(),
        ));
    }

    struct ParsedPart {
        name: String,
        xml: String,
        is_style_part: bool,
        index: Option<DocumentIndex>,
        zotero_fields: Vec<MergeTargetField>,
    }

    let mut parsed_parts: Vec<ParsedPart> = Vec::with_capacity(parts.len());
    for &(name, xml) in parts {
        if name == "word/styles.xml" {
            parsed_parts.push(ParsedPart {
                name: name.to_string(),
                xml: xml.to_string(),
                is_style_part: true,
                index: None,
                zotero_fields: Vec::new(),
            });
            continue;
        }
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
            is_style_part: false,
            index: Some(index),
            zotero_fields,
        });
    }

    // Step 1: Resolve target fields by explicit field_ids if provided.
    let mut selected_positions: Vec<HashSet<usize>> = vec![HashSet::new(); parsed_parts.len()];
    if !cleaned_ids.is_empty() {
        for sel in &cleaned_ids {
            let is_numeric = sel.parse::<usize>().is_ok();
            let mut matched = None;
            let mut saw_non_zotero = false;
            // For numeric selectors, inspect word/document.xml first if present.
            let mut search_order: Vec<usize> = (0..parsed_parts.len()).collect();
            if is_numeric {
                search_order
                    .sort_by_key(|&i| usize::from(parsed_parts[i].name != "word/document.xml"));
            }
            for p_idx in search_order {
                let part = &parsed_parts[p_idx];
                if part.is_style_part {
                    continue;
                }
                if let Some(pos) = part
                    .zotero_fields
                    .iter()
                    .position(|zf| field_matches_selector(zf, sel))
                {
                    matched = Some((p_idx, pos));
                    break;
                }
                if let Ok(num) = sel.parse::<usize>()
                    && let Some(ref idx) = part.index
                    && idx.fields.iter().any(|f| {
                        f.index == num && classify_instr(&f.instr_text) != CitationKind::ZoteroItem
                    })
                {
                    saw_non_zotero = true;
                }
            }
            if let Some((p_idx, pos)) = matched {
                selected_positions[p_idx].insert(pos);
            } else if saw_non_zotero {
                return Err(CiteError::BibParse(format!(
                    "field '{sel}' is not a live Zotero CSL citation field"
                )));
            } else {
                return Err(CiteError::BibParse(format!(
                    "Zotero citation field '{sel}' not found"
                )));
            }
        }
    }

    // Step 2: Determine action per field (remove completely vs shrink vs untouched).
    #[derive(Clone)]
    struct PlannedFieldOp {
        zf_pos: usize,
        whole_field_removed: bool,
        remaining_items: Vec<Value>,
        removed_keys: Vec<String>,
        remaining_keys: Vec<String>,
        same_author_ins: Option<ByteSpan>,
    }

    let mut matched_requested_keys: HashSet<String> = HashSet::new();
    let track_author = opts
        .author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("wordx");
    let now_iso = utc_now_iso8601();

    let mut part_ops: Vec<Vec<PlannedFieldOp>> = vec![Vec::new(); parsed_parts.len()];
    for (p_idx, part) in parsed_parts.iter().enumerate() {
        if part.is_style_part {
            continue;
        }
        let Some(ref idx) = part.index else {
            continue;
        };
        for (zf_pos, zf) in part.zotero_fields.iter().enumerate() {
            if !cleaned_ids.is_empty() && !selected_positions[p_idx].contains(&zf_pos) {
                continue;
            }
            let (whole_field_removed, remaining_items, removed_keys, remaining_keys) =
                if cleaned_keys.is_empty() {
                    let rem_keys = extract_item_keys(&zf.items);
                    (true, Vec::new(), rem_keys, Vec::new())
                } else {
                    let mut kept = Vec::new();
                    let mut removed = Vec::new();
                    for item in &zf.items {
                        if citation_item_matches_any_key(item, &cleaned_keys) {
                            for k in &cleaned_keys {
                                if citation_item_matches_any_key(item, std::slice::from_ref(k)) {
                                    matched_requested_keys.insert(k.clone());
                                }
                            }
                            removed.push(item.clone());
                        } else {
                            kept.push(item.clone());
                        }
                    }
                    if removed.is_empty() {
                        continue;
                    }
                    let rem_k = extract_item_keys(&removed);
                    let keep_k = extract_item_keys(&kept);
                    (kept.is_empty(), kept, rem_k, keep_k)
                };

            let f = &zf.field;
            if !f.balanced {
                return Err(CiteError::UnbalancedField(f.index));
            }
            let Some(para_idx) = f.para_idx else {
                return Err(CiteError::BibParse(format!(
                    "Zotero citation field {} is not inside a paragraph",
                    f.index
                )));
            };
            if f.end_para_idx != Some(para_idx) {
                return Err(CiteError::BibParse(format!(
                    "Zotero citation field {} spans multiple paragraphs and cannot be safely removed",
                    f.index
                )));
            }
            let field_slice = f.full_span.slice(&part.xml);
            if contains_revision_tag(field_slice) {
                return Err(CiteError::BibParse(format!(
                    "Zotero citation field {} contains internal Track Changes markup (<w:ins>/<w:del>); resolve Track Changes before removing",
                    f.index
                )));
            }

            let enc = if f.in_revision {
                find_enclosing_revision_for_span(
                    &part.xml,
                    idx.paragraphs[para_idx].span,
                    f.full_span,
                )
            } else {
                None
            };
            let same_author_ins = if !opts.track {
                if f.in_revision {
                    return Err(CiteError::BibParse(format!(
                        "Zotero citation field {} overlaps Track Changes (<w:ins>/<w:del>); resolve Track Changes or use track=true",
                        f.index
                    )));
                }
                None
            } else {
                if enc.as_ref().is_some_and(|e| e.is_del) {
                    return Err(CiteError::BibParse(format!(
                        "Zotero citation field {} is already inside a <w:del> deletion",
                        f.index
                    )));
                }
                if whole_field_removed
                    && let Some(ref e) = enc
                    && e.is_ins
                    && e.author == track_author
                {
                    Some(e.outer_span)
                } else {
                    None
                }
            };

            part_ops[p_idx].push(PlannedFieldOp {
                zf_pos,
                whole_field_removed,
                remaining_items,
                removed_keys,
                remaining_keys,
                same_author_ins,
            });
        }
    }

    if !cleaned_keys.is_empty() {
        for k in &cleaned_keys {
            if !matched_requested_keys.contains(k) {
                return Err(CiteError::ItemKeyNotFound(k.clone()));
            }
        }
    }

    // Step 3: Apply field deletions/shrinks, exclusive ZOTERO_BREF_* bookmark removal,
    // and per-paragraph whitespace cleanup.
    let mut report = CiteRemoveReport::default();
    let mut working_parts: HashMap<String, String> = HashMap::new();
    let mut modified_order: HashSet<String> = HashSet::new();

    for (p_idx, ops) in part_ops.iter().enumerate() {
        if ops.is_empty() {
            continue;
        }
        let part = &parsed_parts[p_idx];
        let Some(ref idx) = part.index else {
            continue;
        };

        let mut wholly_removed_field_indices: HashSet<usize> = HashSet::new();
        for op in ops {
            if op.whole_field_removed {
                wholly_removed_field_indices.insert(part.zotero_fields[op.zf_pos].field.index);
            }
        }
        let bref_index = BrefFieldIndex::build(idx, &wholly_removed_field_indices);

        let needs_marker_cleanup =
            opts.trim_whitespace && !opts.track && ops.iter().any(|op| op.whole_field_removed);
        let marker = if needs_marker_cleanup {
            pick_unique_sentinel(&part.xml, "wordx-cite-del-marker")
        } else {
            String::new()
        };
        let marker_body = marker
            .strip_prefix("<!--")
            .and_then(|s| s.strip_suffix("-->"))
            .unwrap_or("")
            .to_string();
        let has_same_author_ins = ops.iter().any(|op| op.same_author_ins.is_some());
        let ins_marker = if has_same_author_ins {
            pick_unique_sentinel(&part.xml, "wordx-cite-ins-marker")
        } else {
            String::new()
        };
        let ins_marker_body = ins_marker
            .strip_prefix("<!--")
            .and_then(|s| s.strip_suffix("-->"))
            .unwrap_or("")
            .to_string();

        let mut patches = PatchSet::new();
        let mut occupied_spans: Vec<ByteSpan> = Vec::new();
        let mut extra_bm_deletes: Vec<ByteSpan> = Vec::new();
        let mut next_rev_id = idx.revision_stats.max_id + 1;
        let mut touched_same_author_ins = false;

        for op in ops {
            let zf = &part.zotero_fields[op.zf_pos];
            let f = &zf.field;
            let field_slice = f.full_span.slice(&part.xml);
            let run_style = extract_field_run_style(field_slice);

            if !op.whole_field_removed {
                if opts.track {
                    report.warnings.push(format!(
                        "{}: field {} was shrunk (partial key removal) rather than wholly removed; live Zotero field preserved without internal <w:del>",
                        part.name, f.index
                    ));
                }
                let is_superscript = payload_wants_super(&zf.payload, field_slice);
                let mut new_payload = zf.payload.clone();
                if let Some(obj) = new_payload.as_object_mut() {
                    obj.insert(
                        "citationItems".to_string(),
                        Value::Array(op.remaining_items.clone()),
                    );
                }
                let raw_display = if is_superscript {
                    "?".to_string()
                } else {
                    format_author_year_items(&op.remaining_items)
                };
                update_payload_properties(&mut new_payload, &raw_display, is_superscript);
                patch_zotero_field_preserving_markers(
                    &part.xml,
                    f,
                    &new_payload,
                    &raw_display,
                    is_superscript,
                    &run_style,
                    &mut patches,
                )?;
                occupied_spans.push(f.full_span);
                report.fields_shrunk += 1;
                report.fields.push(CiteRemovedField {
                    part: part.name.clone(),
                    field_index: f.index,
                    para_idx: f.para_idx,
                    citation_id: zf.citation_id.clone(),
                    whole_field_removed: false,
                    removed_keys: op.removed_keys.clone(),
                    remaining_keys: op.remaining_keys.clone(),
                    display_before: f.display_text.clone(),
                    display_after: strip_csl_inline_html(&raw_display),
                });
                continue;
            }

            // Collect exclusive ZOTERO_BREF_* bookmarks associated with this wholly removed field.
            let (surviving_bref_ids, removed_bref_ids, removed_bm_count) =
                bref_index.collect_for_field(f, &mut extra_bm_deletes);
            report.bookmarks_removed += removed_bm_count;

            let (before_markers, after_markers) =
                extract_field_markers(field_slice, true, &surviving_bref_ids, &removed_bref_ids);

            let mut display_after = String::new();
            let replacement = if !opts.track || op.same_author_ins.is_some() {
                if op.same_author_ins.is_some() {
                    touched_same_author_ins = true;
                    format!("{before_markers}{after_markers}{ins_marker}")
                } else {
                    format!("{before_markers}{marker}{after_markers}")
                }
            } else {
                let is_simple = field_slice.trim_start().starts_with("<w:fldSimple");
                let disp_slice = if is_simple {
                    let start = f.begin_run_span.end;
                    let end = f.end_run_span.map(|s| s.start).unwrap_or(start);
                    if start <= end {
                        &part.xml[start..end]
                    } else {
                        ""
                    }
                } else if let (Some(sep), Some(end)) = (f.separate_run_span, f.end_run_span)
                    && sep.end <= end.start
                {
                    &part.xml[sep.end..end.start]
                } else {
                    ""
                };
                let (del_runs, _) = convert_display_slice_to_del_runs(disp_slice);
                if del_runs.is_empty() {
                    format!("{before_markers}{after_markers}")
                } else {
                    let rev_id = next_rev_id;
                    next_rev_id += 1;
                    let escaped_author = escape_xml_attr(track_author);
                    let del_el = format!(
                        r#"<w:del w:id="{rev_id}" w:author="{escaped_author}" w:date="{now_iso}">{del_runs}</w:del>"#
                    );
                    display_after = f.display_text.clone();
                    report.tracked_deletions += 1;
                    format!("{before_markers}{del_el}{after_markers}")
                }
            };

            patches.replace(f.full_span, replacement);
            occupied_spans.push(f.full_span);
            report.fields_removed += 1;
            report.fields.push(CiteRemovedField {
                part: part.name.clone(),
                field_index: f.index,
                para_idx: f.para_idx,
                citation_id: zf.citation_id.clone(),
                whole_field_removed: true,
                removed_keys: op.removed_keys.clone(),
                remaining_keys: Vec::new(),
                display_before: f.display_text.clone(),
                display_after,
            });
        }

        apply_extra_bookmark_deletes(extra_bm_deletes, &mut occupied_spans, &mut patches);

        let mut updated_xml = patches.apply(&part.xml)?;
        if needs_marker_cleanup && updated_xml.contains(&marker) {
            let inter_idx = DocumentIndex::parse(&updated_xml)?;
            let mut para_patches = PatchSet::new();
            for para in &inter_idx.paragraphs {
                let p_slice = para.span.slice(&updated_xml);
                if p_slice.contains(&marker) {
                    collect_marked_paragraph_cleanup_patches(
                        p_slice,
                        para.span.start,
                        &marker_body,
                        &mut para_patches,
                    )?;
                }
            }
            if !para_patches.is_empty() {
                updated_xml = para_patches.apply(&updated_xml)?;
            }
        }
        if touched_same_author_ins {
            updated_xml = collapse_empty_ins_wrappers_impl(&updated_xml, Some(&ins_marker_body))?;
        }

        verify_well_formed_xml(&updated_xml)?;
        working_parts.insert(part.name.clone(), updated_xml);
        modified_order.insert(part.name.clone());
    }

    // Step 4: Optionally re-sync remaining previews (renumbering numeric [2] -> [1], updating bib).
    if opts.sync_previews {
        let combined_refs: Vec<(&str, &str)> = parsed_parts
            .iter()
            .map(|p| {
                let xml = working_parts
                    .get(&p.name)
                    .map(String::as_str)
                    .unwrap_or(p.xml.as_str());
                (p.name.as_str(), xml)
            })
            .collect();
        let style_mode = opts
            .style_mode
            .unwrap_or_else(|| infer_preview_style_from_parts(&combined_refs));
        report.style = Some(style_mode);
        let has_bib = combined_refs
            .iter()
            .any(|(name, xml)| *name != "word/styles.xml" && xml.contains("ADDIN ZOTERO_BIBL"));
        let (synced_updates, sync_rep) = sync_zotero_citation_previews_in_parts_with_options(
            &combined_refs,
            style_mode,
            SyncPreviewOptions {
                with_bib: has_bib,
                ..Default::default()
            },
        )?;
        report.previews_updated = sync_rep.fields_updated + sync_rep.bib_entries_updated;
        for (name, xml) in synced_updates {
            working_parts.insert(name.clone(), xml);
            modified_order.insert(name);
        }
    }

    // Step 5: Validate all modified parts and collect output in input order.
    let mut updated_parts = Vec::new();
    for p in &parsed_parts {
        if modified_order.contains(&p.name)
            && let Some(final_xml) = working_parts.get(&p.name)
        {
            verify_well_formed_xml(final_xml)?;
            if !p.is_style_part {
                let idx = DocumentIndex::parse(final_xml)?;
                let val = validate_citations(final_xml, &idx);
                if !val.is_ok() {
                    return Err(CiteError::BibParse(format!(
                        "post-remove citation validation failed in {}: {}",
                        p.name, val.errors[0].message
                    )));
                }
            }
            updated_parts.push((p.name.clone(), final_xml.clone()));
        }
    }

    Ok((updated_parts, report))
}

fn payload_wants_super(payload: &Value, field_slice: &str) -> bool {
    payload
        .get("properties")
        .and_then(|p| p.get("formattedCitation"))
        .and_then(|v| v.as_str())
        .is_some_and(|s| s.contains(r"\super"))
        || has_live_superscript(field_slice)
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
        let (mut nature_parts, nature_rep) = sync_zotero_citation_previews_in_parts_with_opts(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::NatureNumeric,
            false,
        )
        .unwrap();
        let nature_doc = nature_parts.pop().unwrap().1;
        assert_eq!(nature_rep.fields_scanned, 3);
        assert_eq!(nature_rep.fields_updated, 3);
        assert_eq!(nature_rep.unique_references, 3);
        let n_idx = DocumentIndex::parse(&nature_doc).unwrap();
        assert!(validate_citations(&nature_doc, &n_idx).is_ok());
        assert_eq!(n_idx.fields[0].display_text, "1");
        assert_eq!(n_idx.fields[1].display_text, "1\u{2013}3");
        assert_eq!(n_idx.fields[2].display_text, "1,3");

        // Author-Year sync -> (Smith & Coumou, 2024), (Smith & Coumou, 2024; Hu, 2018; Taylor et al., 2021)
        let (mut ay_parts, ay_rep) = sync_zotero_citation_previews_in_parts_with_opts(
            &[("word/document.xml", &nature_doc)],
            PreviewCiteStyle::AuthorYear,
            false,
        )
        .unwrap();
        let ay_doc = ay_parts.pop().unwrap().1;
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
        let mut_res = mutate_zotero_citation_items_with_opts(
            &ay_doc,
            "cidC",
            &[ResolvedCitationItem {
                spec: CitationItemSpec {
                    key: e2.key.clone(),
                    ..Default::default()
                },
                entry: e2,
            }],
            &["K1".to_string()],
            &[],
            &RunStyle::default(),
            false,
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
        let en1 = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;Author&gt;Lee&lt;/Author&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>(Lee)</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:ins w:id="5" w:author="Reviewer" w:date="2026-11-30T00:00:00Z">{f1}{en1}</w:ins></w:p></w:body></w:document>"#
        );
        let idx = DocumentIndex::parse(&doc).unwrap();
        let hazards = detect_zotero_track_changes_hazards(&doc, &idx);
        assert_eq!(hazards.len(), 2);
        assert_eq!(hazards[0].citation_id.as_deref(), Some("cid1"));
        assert!(hazards[0].reason.contains("zotero"));
        assert_eq!(hazards[1].citation_id, None);
        assert!(hazards[1].reason.contains("endnote"));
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
        let mutated = mutate_zotero_citation_items_with_opts(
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
            false,
        )
        .unwrap();
        assert_eq!(
            mutated.display_text,
            "(see 2024, p. 12; cf. Fig. 2; Hu, 2018, chap. 3)"
        );

        let idx2 = DocumentIndex::parse(&mutated.updated_doc_xml).unwrap();
        assert!(validate_citations(&mutated.updated_doc_xml, &idx2).is_ok());

        // Update K2 attributes in-place via update_specs while K1 stays untouched
        let updated = mutate_zotero_citation_items_with_opts(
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
            false,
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
        let bib_upd = mutate_zotero_citation_items_with_opts(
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
            false,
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
        let (mut gbt_parts, gbt_rep) = sync_zotero_citation_previews_in_parts_with_opts(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::Gbt7714Numeric,
            true,
        )
        .unwrap();
        let gbt_doc = gbt_parts.pop().unwrap().1;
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
        let (_, gbt_noop) = sync_zotero_citation_previews_in_parts_with_opts(
            &[("word/document.xml", &gbt_doc)],
            PreviewCiteStyle::Gbt7714Numeric,
            true,
        )
        .unwrap();
        assert_eq!(gbt_noop.fields_updated, 0);
        assert_eq!(gbt_noop.bib_entries_updated, 0);

        // IEEE numeric (non-superscript, [1], [1]–[3], [1], [3])
        let (mut ieee_parts, ieee_rep) = sync_zotero_citation_previews_in_parts_with_opts(
            &[("word/document.xml", &gbt_doc)],
            PreviewCiteStyle::IeeeNumeric,
            true,
        )
        .unwrap();
        let ieee_doc = ieee_parts.pop().unwrap().1;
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
        let (mut gbt_ay_parts, gbt_ay_rep) = sync_zotero_citation_previews_in_parts_with_opts(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::Gbt7714AuthorYear,
            true,
        )
        .unwrap();
        let gbt_ay_doc = gbt_ay_parts.pop().unwrap().1;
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
        let (mut apa_parts, apa_rep) = sync_zotero_citation_previews_in_parts_with_opts(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::Apa7,
            true,
        )
        .unwrap();
        let apa_doc = apa_parts.pop().unwrap().1;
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
        let mutated = mutate_zotero_citation_items_with_opts(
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
            false,
        )
        .unwrap()
        .updated_doc_xml;

        // Cross-paragraph merge MUST fail cleanly
        let cross_err = merge_zotero_citation_fields_in_parts(
            &[("word/document.xml", &mutated)],
            &CiteMergeOptions {
                field_ids: vec!["cid1".to_string(), "cid3".to_string()],
                adjacent: false,
                style_mode: Some(PreviewCiteStyle::NatureNumeric),
            },
        );
        assert!(cross_err.is_err());

        // Same-paragraph merge by citationID preserves locator/prefix/suppress-author & dedups DOI
        let (mut merged_parts, rep) = merge_zotero_citation_fields_in_parts(
            &[("word/document.xml", &mutated)],
            &CiteMergeOptions {
                field_ids: vec!["cid1".to_string(), "cid2".to_string()],
                adjacent: false,
                style_mode: Some(PreviewCiteStyle::NatureNumeric),
            },
        )
        .unwrap();
        let merged_doc = merged_parts.pop().unwrap().1;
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

        let (mut merged_parts, rep) = merge_zotero_citation_fields_in_parts(
            &[("word/document.xml", &doc)],
            &CiteMergeOptions {
                field_ids: Vec::new(),
                adjacent: true,
                style_mode: Some(PreviewCiteStyle::NatureNumeric),
            },
        )
        .unwrap();
        let merged_doc = merged_parts.pop().unwrap().1;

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

        let (mut updated_parts, rep) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: true,
                ..Default::default()
            },
        )
        .unwrap();
        let updated = updated_parts.pop().unwrap().1;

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
    fn snap_to_grid_helpers_ignore_ppr_change_and_mc_fallback_and_handle_self_closing_ppr() {
        let ppr_with_change = concat!(
            r#"<w:pPr><w:pStyle w:val="Bibliography"/>"#,
            r#"<w:pPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr><w:snapToGrid w:val="1"/><w:spacing w:line="240"/></w:pPr></w:pPrChange>"#,
            r#"</w:pPr>"#,
        );
        let updated_ppr = ensure_ppr_snap_to_grid_zero(ppr_with_change);
        let snap_pos = updated_ppr.find(r#"<w:snapToGrid w:val="0"/>"#).unwrap();
        let change_pos = updated_ppr.find("<w:pPrChange").unwrap();
        assert!(snap_pos < change_pos);
        verify_well_formed_xml(&updated_ppr).unwrap();

        let self_closing = ensure_ppr_snap_to_grid_zero(r#"<w:pPr w:rsidR="0012"/>"#);
        assert_eq!(
            self_closing,
            r#"<w:pPr w:rsidR="0012"><w:snapToGrid w:val="0"/></w:pPr>"#
        );

        let para_xml = concat!(
            r#"<w:p><mc:AlternateContent><mc:Choice Requires="w14"><w:r><w:t>x</w:t></w:r></mc:Choice>"#,
            r#"<mc:Fallback><w:p><w:pPr><w:snapToGrid w:val="1"/></w:pPr></w:p></mc:Fallback></mc:AlternateContent>"#,
            r#"<w:r><w:t>body</w:t></w:r></w:p>"#,
        );
        let mut patches = PatchSet::new();
        patch_para_snap_to_grid_zero(
            para_xml,
            ByteSpan {
                start: 0,
                end: para_xml.len(),
            },
            para_xml.len(),
            &mut patches,
        );
        let patched_para = patches.apply(para_xml).unwrap();
        assert!(patched_para.starts_with(r#"<w:p><w:pPr><w:snapToGrid w:val="0"/></w:pPr>"#));
        verify_well_formed_xml(&patched_para).unwrap();

        let styles = concat!(
            r#"<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<w:style w:type="paragraph" w:styleId="Bibliography"><w:name w:val="Bibliography"/>"#,
            r#"<w:pPr><w:pPrChange w:id="2" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:pPr><w:snapToGrid w:val="1"/></w:pPr></w:pPrChange></w:pPr>"#,
            r#"<w:tblStylePr w:type="firstRow"><w:pPr><w:snapToGrid w:val="1"/></w:pPr></w:tblStylePr>"#,
            r#"</w:style></w:styles>"#,
        );
        let updated_styles = patch_bibliography_style_snap_to_grid(styles).unwrap();
        assert!(updated_styles.contains(r#"<w:pPr><w:snapToGrid w:val="0"/><w:pPrChange"#));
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

        let (mut updated_parts, _) = sync_zotero_citation_previews_in_parts_with_opts(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::Apa7,
            false,
        )
        .unwrap();
        let updated = updated_parts.pop().unwrap().1;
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

        let (mut gbt_parts, _) = sync_zotero_citation_previews_in_parts_with_opts(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::Gbt7714Numeric,
            false,
        )
        .unwrap();
        let gbt_doc = gbt_parts.pop().unwrap().1;
        let g_idx = DocumentIndex::parse(&gbt_doc).unwrap();
        assert_eq!(g_idx.fields[0].display_text, "[1, p. 42]");
        assert_eq!(g_idx.fields[1].display_text, "[see 2, sec. 3]");
        assert_eq!(g_idx.fields[2].display_text, "[1, p. 5, Fig. 2]");
        assert_eq!(g_idx.fields[3].display_text, "[1,2]");

        let (mut ieee_parts, _) = sync_zotero_citation_previews_in_parts_with_opts(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::IeeeNumeric,
            false,
        )
        .unwrap();
        let ieee_doc = ieee_parts.pop().unwrap().1;
        let i_idx = DocumentIndex::parse(&ieee_doc).unwrap();
        assert_eq!(i_idx.fields[0].display_text, "[1, p. 42]");
        assert_eq!(i_idx.fields[1].display_text, "[see 2, sec. 3]");
        assert_eq!(i_idx.fields[2].display_text, "[1, p. 5, Fig. 2]");
        assert_eq!(i_idx.fields[3].display_text, "[1], [2]");

        let (mut nat_parts, _) = sync_zotero_citation_previews_in_parts_with_opts(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::NatureNumeric,
            false,
        )
        .unwrap();
        let nat_doc = nat_parts.pop().unwrap().1;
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

        let (mut num_parts, num_rep) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: true,
                ..Default::default()
            },
        )
        .unwrap();
        let num_doc = num_parts.pop().unwrap().1;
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

        let (mut ay_parts, ay_rep) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::Gbt7714AuthorYear,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: true,
                ..Default::default()
            },
        )
        .unwrap();
        let ay_doc = ay_parts.pop().unwrap().1;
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
        let (mut one_parts, one_rep) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &doc_one)],
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: false,
                ..Default::default()
            },
        )
        .unwrap();
        let one_updated = one_parts.pop().unwrap().1;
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
        let (mut upper_parts, _) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: true,
                author_case: AuthorCase::Upper,
            },
        )
        .unwrap();
        let upper_doc = upper_parts.pop().unwrap().1;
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
        let (mut title_parts, _) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                bilingual: true,
                author_case: AuthorCase::Title,
            },
        )
        .unwrap();
        let title_doc = title_parts.pop().unwrap().1;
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

        // 1. mutate_zotero_citation_items_with_opts rejects Track Changes field
        let ins_doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:ins w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z">{f1}</w:ins></w:p></w:body></w:document>"#
        );
        let mut_err = mutate_zotero_citation_items_with_opts(
            &ins_doc,
            "cidTC1",
            &[ResolvedCitationItem {
                spec: CitationItemSpec {
                    key: e2.key.clone(),
                    ..Default::default()
                },
                entry: e2.clone(),
            }],
            &[],
            &[],
            &RunStyle::default(),
            false,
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

    #[test]
    fn renders_csl_inline_html_to_ooxml_rtf_and_strips_strictly() {
        let style = RunStyle::default();

        // Supported CSL tags, nested stack, and CSS span attributes
        let html = concat!(
            "<b><i>BoldItalic</i></b> ",
            "<em>Emph</em> <strong>Strong</strong> ",
            "CO<sub>2</sub> H<sup>+</sup> ",
            "<sc>Nasa</sc> ",
            r#"<span class="nocase">DNA</span> "#,
            r#"<span style="font-variant: small-caps">Isotope</span> "#,
            r#"<span style="font-style: italic; font-weight: bold; vertical-align: super">Note</span>"#
        );
        let xml = csl_html_to_ooxml_runs(html, &style, false);
        let wrapped = format!(
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{xml}</w:p></w:body></w:document>"#
        );
        verify_well_formed_xml(&wrapped).unwrap();
        assert!(xml.contains("<w:b/><w:bCs/><w:i/><w:iCs/>"));
        assert!(xml.contains(r#"<w:vertAlign w:val="subscript"/>"#));
        assert!(xml.contains(r#"<w:vertAlign w:val="superscript"/>"#));
        assert!(xml.contains("<w:smallCaps/>"));
        assert_eq!(
            strip_csl_inline_html(html),
            "BoldItalic Emph Strong CO2 H+ Nasa DNA Isotope Note"
        );

        let rtf = csl_html_to_rtf_with_base("<i>see</i> CO<sub>2</sub> &amp; {test}", false);
        assert_eq!(rtf, r"\i see\i0{} CO\sub 2\nosupersub{} & \{test\}");

        // HTML entities decoded once before XML escaping (never double-decoded!)
        let ent =
            "A &amp; B &amp;lt; C &lt; 0.05 &#x2013; &#8212; &nbsp;&quot;q&quot; &apos;s&apos;";
        let ent_plain = strip_csl_inline_html(ent);
        assert_eq!(
            ent_plain,
            "A & B &lt; C < 0.05 \u{2013} \u{2014} \u{00A0}\"q\" 's'"
        );
        let ent_xml = csl_html_to_ooxml_runs(ent, &style, false);
        assert!(ent_xml.contains("A &amp; B &amp;lt; C &lt; 0.05"));

        // Strict literal '<' preservation for math, comparisons, unknown tags, and unbalanced tags
        let literal =
            "p < 0.01, T < 25 °C, a < b > c, <unknown>x</unknown>, </i>orphan, <i>unclosed";
        assert_eq!(strip_csl_inline_html(literal), literal);
        let lit_xml = csl_html_to_ooxml_runs(literal, &style, false);
        assert!(!lit_xml.contains("<w:i/>"));
        assert!(lit_xml.contains("p &lt; 0.01"));
        assert!(lit_xml.contains("&lt;unknown&gt;x&lt;/unknown&gt;"));
        assert!(lit_xml.contains("&lt;/i&gt;orphan"));
        assert!(lit_xml.contains("&lt;i&gt;unclosed"));

        // End-to-end sync_zotero_citation_previews_in_parts_with_options with inline HTML in prefix + title
        let mut entry = sample_entry("HTML1", &["Smith"], "2024");
        entry.title = "Rising CO<sub>2</sub> in <i>Escherichia coli</i> with p < 0.01".to_string();
        entry.csl_json["title"] = json!(entry.title);
        let field = ZoteroLiveBuilder::build_field_xml_with_specs(
            "cidHtml1",
            &[ResolvedCitationItem {
                entry,
                spec: CitationItemSpec {
                    key: "HTML1".to_string(),
                    prefix: Some("<i>see</i> ".to_string()),
                    ..Default::default()
                },
            }],
            "?",
            false,
            &style,
        )
        .unwrap();
        let bibl = build_zotero_bib_field_xml(&style);
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{field}</w:p><w:p>{bibl}</w:p></w:body></w:document>"#
        );
        let (parts_out, rep) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::Apa7,
            SyncPreviewOptions {
                with_bib: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.fields_updated, 1);
        assert_eq!(rep.bib_entries_updated, 1);
        let synced = &parts_out[0].1;
        let idx = DocumentIndex::parse(synced).unwrap();
        assert!(validate_citations(synced, &idx).is_ok());
        assert_eq!(idx.fields[0].display_text, "(see Smith, 2024)");
        assert!(synced.contains(
            r#"<w:i/><w:iCs/><w:sz w:val="24"/><w:szCs w:val="24"/></w:rPr><w:t>see</w:t>"#
        ));
        assert!(synced.contains(r#"<w:vertAlign w:val="subscript"/></w:rPr><w:t>2</w:t>"#));
        assert!(synced.contains("p &lt; 0.01"));
        assert!(
            idx.fields[1]
                .display_text
                .contains("Rising CO2 in Escherichia coli with p < 0.01")
        );
        let payload: Value =
            serde_json::from_str(extract_zotero_json_slice(&idx.fields[0].instr_text).unwrap())
                .unwrap();
        assert_eq!(payload["properties"]["plainCitation"], "(see Smith, 2024)");
        assert_eq!(
            payload["properties"]["formattedCitation"],
            r"(\i see\i0{} Smith, 2024)"
        );

        // Second sync is strictly idempotent
        let (again, rep2) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", synced)],
            PreviewCiteStyle::Apa7,
            SyncPreviewOptions {
                with_bib: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(again.is_empty());
        assert_eq!(rep2.fields_updated, 0);
        assert_eq!(rep2.bib_entries_updated, 0);
    }

    #[test]
    fn renders_author_suffixes_particles_and_literals_across_styles() {
        let make_custom_entry = |key: &str, authors: Value, year: &str| BibEntry {
            key: key.to_string(),
            uri: format!("http://zotero.org/users/999/items/{key}"),
            title: format!("Study {key}"),
            first_author: "Author".to_string(),
            year: year.to_string(),
            csl_json: json!({
                "id": key,
                "type": "article-journal",
                "title": format!("Study {key}"),
                "author": authors,
                "container-title": "Nature",
                "issued": { "date-parts": [[year.parse::<i64>().unwrap_or(2020)]] }
            }),
        };

        let e_lee = make_custom_entry(
            "LEE3",
            json!([{ "family": "Lee", "given": "Robert B.", "suffix": "III" }]),
            "2020",
        );
        let e_van = make_custom_entry(
            "VAN1",
            json!([{ "family": "Beethoven", "given": "Ludwig", "non-dropping-particle": "van" }]),
            "1808",
        );
        let e_org = make_custom_entry(
            "ORG1",
            json!([{ "literal": "World Health Organization" }]),
            "2021",
        );

        let f_lee = ZoteroLiveBuilder::build_field_xml("cLee", &[e_lee], "?", false).unwrap();
        let f_van = ZoteroLiveBuilder::build_field_xml("cVan", &[e_van], "?", false).unwrap();
        let f_org = ZoteroLiveBuilder::build_field_xml("cOrg", &[e_org], "?", false).unwrap();
        let bibl = build_zotero_bib_field_xml(&RunStyle::default());
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{f_lee}{f_van}{f_org}</w:p><w:p>{bibl}</w:p></w:body></w:document>"#
        );

        // GB/T 7714: LEE R B, III; VAN BEETHOVEN L; World Health Organization (literal preserved verbatim)
        let (gbt_out, _) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::Gbt7714Numeric,
            SyncPreviewOptions {
                with_bib: true,
                ..Default::default()
            },
        )
        .unwrap();
        let gbt_idx = DocumentIndex::parse(&gbt_out[0].1).unwrap();
        let gbt_bib = &gbt_idx.fields[3].display_text;
        assert!(gbt_bib.contains("[1] LEE R B, III."), "gbt_bib={gbt_bib}");
        assert!(
            gbt_bib.contains("[2] VAN BEETHOVEN L."),
            "gbt_bib={gbt_bib}"
        );
        assert!(
            gbt_bib.contains("[3] World Health Organization."),
            "gbt_bib={gbt_bib}"
        );

        // APA 7: in-text omits suffix/given; bibliography has Lee, R. B., III & van Beethoven, L.
        let (apa_out, _) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::Apa7,
            SyncPreviewOptions {
                with_bib: true,
                ..Default::default()
            },
        )
        .unwrap();
        let apa_idx = DocumentIndex::parse(&apa_out[0].1).unwrap();
        assert_eq!(apa_idx.fields[0].display_text, "(Lee, 2020)");
        assert_eq!(apa_idx.fields[1].display_text, "(van Beethoven, 1808)");
        assert_eq!(
            apa_idx.fields[2].display_text,
            "(World Health Organization, 2021)"
        );
        let apa_bib = &apa_idx.fields[3].display_text;
        assert!(
            apa_bib.contains("Lee, R. B., III (2020)."),
            "apa_bib={apa_bib}"
        );
        assert!(
            apa_bib.contains("van Beethoven, L. (1808)."),
            "apa_bib={apa_bib}"
        );
        assert!(
            apa_bib.contains("World Health Organization (2021)."),
            "apa_bib={apa_bib}"
        );

        // IEEE: R. B. Lee, III & L. van Beethoven
        let (ieee_out, _) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::IeeeNumeric,
            SyncPreviewOptions {
                with_bib: true,
                ..Default::default()
            },
        )
        .unwrap();
        let ieee_idx = DocumentIndex::parse(&ieee_out[0].1).unwrap();
        let ieee_bib = &ieee_idx.fields[3].display_text;
        assert!(
            ieee_bib.contains("[1] R. B. Lee, III,"),
            "ieee_bib={ieee_bib}"
        );
        assert!(
            ieee_bib.contains("[2] L. van Beethoven,"),
            "ieee_bib={ieee_bib}"
        );
        assert!(
            ieee_bib.contains("[3] World Health Organization,"),
            "ieee_bib={ieee_bib}"
        );

        // Nature: Lee, R. B., III
        let (nat_out, _) = sync_zotero_citation_previews_in_parts_with_options(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::NatureNumeric,
            SyncPreviewOptions {
                with_bib: true,
                ..Default::default()
            },
        )
        .unwrap();
        let nat_idx = DocumentIndex::parse(&nat_out[0].1).unwrap();
        let nat_bib = &nat_idx.fields[3].display_text;
        assert!(nat_bib.contains("1. Lee, R. B., III."), "nat_bib={nat_bib}");

        // Bilingual original-author token with comma suffix
        assert_eq!(
            format_original_author_token("Lee, Robert B., III", AuthorCase::Upper).as_deref(),
            Some("LEE R B, III")
        );
    }

    #[test]
    fn removes_citations_across_parts_cleaning_brefs_whitespace_and_tracking() {
        let e1 = sample_entry("K1", &["Smith"], "2020");
        let e2 = sample_entry("K2", &["Jones"], "2021");
        let e3 = sample_entry("K3", &["Lee"], "2022");

        // 1. mutate_zotero_citation_items_with_opts: allow_delete=false errors, allow_delete=true deletes sole key
        let f1_sole =
            ZoteroLiveBuilder::build_field_xml("cidSole", &[e1.clone()], "[1]", true).unwrap();
        let sole_doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t xml:space="preserve">Claim </w:t></w:r>{f1_sole}<w:r><w:t>.</w:t></w:r></w:p></w:body></w:document>"#
        );
        let err = mutate_zotero_citation_items_with_opts(
            &sole_doc,
            "cidSole",
            &[],
            &["K1".to_string()],
            &[],
            &RunStyle::default(),
            false,
        )
        .unwrap_err();
        assert!(matches!(err, CiteError::EmptyEntries));
        let del_res = mutate_zotero_citation_items_with_opts(
            &sole_doc,
            "cidSole",
            &[],
            &["K1".to_string()],
            &[],
            &RunStyle::default(),
            true,
        )
        .unwrap();
        assert!(del_res.item_keys.is_empty());
        let sole_idx = DocumentIndex::parse(&del_res.updated_doc_xml).unwrap();
        assert_eq!(sole_idx.fields.len(), 0);
        assert_eq!(sole_idx.paragraphs[0].plain_text, "Claim.");

        // 2. Multi-part removal across body + footnotes, fldSimple, ZOTERO_BREF_* cleanup, _GoBack/_Ref preservation, whitespace, and numeric renumbering
        let f_k1 =
            ZoteroLiveBuilder::build_field_xml("cidBody1", &[e1.clone()], "[1]", true).unwrap();
        let f_k2 =
            ZoteroLiveBuilder::build_field_xml("cidBody2", &[e2.clone()], "[2]", true).unwrap();
        let f_k1_k2 = ZoteroLiveBuilder::build_field_xml(
            "cidMulti",
            &[e1.clone(), e2.clone()],
            "[1,2]",
            true,
        )
        .unwrap();
        let f_k3 =
            ZoteroLiveBuilder::build_field_xml("cidFoot3", &[e3.clone()], "[3]", true).unwrap();
        let bibl = build_zotero_bib_field_xml(&RunStyle::default());

        let simple_instr = escape_xml_attr(
            r#" ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"cidSimple","properties":{"plainCitation":"[1]"},"citationItems":[{"id":"K1","uris":["http://zotero.org/users/999/items/K1"],"itemData":{"id":"K1","type":"article-journal","title":"Title K1","author":[{"family":"Smith"}],"issued":{"date-parts":[[2020]]}}}]} "#,
        );
        let fld_simple = format!(
            r#"<w:fldSimple w:instr="{simple_instr}"><w:r><w:t>[1]</w:t></w:r></w:fldSimple>"#
        );

        let body_xml = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:bookmarkStart w:id="1" w:name="_RefKeep1"/><w:bookmarkStart w:id="2" w:name="ZOTERO_BREF_rm1"/><w:r><w:t xml:space="preserve">First text </w:t></w:r>{f_k1}<w:bookmarkEnd w:id="2"/><w:r><w:t>.</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">Mid word </w:t></w:r>{fld_simple}<w:r><w:t xml:space="preserve"> next.</w:t></w:r></w:p>"#,
                r#"<w:p><w:bookmarkStart w:id="3" w:name="ZOTERO_BREF_keep2"/>{f_k2}<w:bookmarkEnd w:id="3"/><w:r><w:t xml:space="preserve"> survives.</w:t></w:r></w:p>"#,
                r#"<w:p><w:r><w:t xml:space="preserve">Mixed </w:t></w:r>{f_k1_k2}<w:r><w:t>.</w:t></w:r><w:bookmarkStart w:id="0" w:name="_GoBack"/><w:bookmarkEnd w:id="0"/></w:p>"#,
                r#"<w:p>{bibl}</w:p>"#,
                r#"</w:body></w:document>"#
            ),
            f_k1 = f_k1,
            fld_simple = fld_simple,
            f_k2 = f_k2,
            f_k1_k2 = f_k1_k2,
            bibl = bibl,
        );
        let fn_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="1"><w:p>{f_k3}<w:r><w:t xml:space="preserve"> note tail.</w:t></w:r></w:p></w:footnote></w:footnotes>"#
        );

        let (updated_parts, rem_rep) = remove_zotero_citation_fields(
            &[
                ("word/document.xml", &body_xml),
                ("word/footnotes.xml", &fn_xml),
            ],
            &CiteRemoveOptions {
                field_ids: Vec::new(),
                keys: vec!["K1".to_string(), "K3".to_string()],
                track: false,
                author: None,
                sync_previews: true,
                style_mode: Some(PreviewCiteStyle::Gbt7714Numeric),
                trim_whitespace: true,
            },
        )
        .unwrap();

        assert_eq!(rem_rep.fields_removed, 3); // cidBody1, cidSimple, cidFoot3
        assert_eq!(rem_rep.fields_shrunk, 1); // cidMulti shrunk to K2 only
        assert_eq!(rem_rep.bookmarks_removed, 1); // ZOTERO_BREF_rm1

        let new_body = &updated_parts
            .iter()
            .find(|(n, _)| n == "word/document.xml")
            .unwrap()
            .1;
        let new_fn = &updated_parts
            .iter()
            .find(|(n, _)| n == "word/footnotes.xml")
            .unwrap()
            .1;
        verify_well_formed_xml(new_body).unwrap();
        verify_well_formed_xml(new_fn).unwrap();

        let b_idx = DocumentIndex::parse(new_body).unwrap();
        assert!(validate_citations(new_body, &b_idx).is_ok());
        assert_eq!(b_idx.paragraphs[0].plain_text, "First text.");
        assert_eq!(b_idx.paragraphs[1].plain_text, "Mid word next.");
        assert_eq!(b_idx.paragraphs[2].plain_text, "[1] survives."); // renumbered [2] -> [1]
        assert_eq!(b_idx.paragraphs[3].plain_text, "Mixed [1].");
        assert!(!new_body.contains("ZOTERO_BREF_rm1"));
        assert!(new_body.contains("ZOTERO_BREF_keep2"));
        assert!(new_body.contains("_RefKeep1"));
        assert!(new_body.contains("_GoBack"));

        let f_idx = DocumentIndex::parse(new_fn).unwrap();
        assert!(validate_citations(new_fn, &f_idx).is_ok());
        assert_eq!(f_idx.paragraphs[0].plain_text, "note tail.");

        // 3. --track mode: deletes field codes & ZOTERO_BREF_* and wraps visible text in <w:del><w:r><w:delText>,
        //    plus direct excision inside same-author <w:ins>
        let f_t1 =
            ZoteroLiveBuilder::build_field_xml("cidTrk1", &[e1.clone()], "[1]", true).unwrap();
        let f_t2 =
            ZoteroLiveBuilder::build_field_xml("cidTrk2", &[e2.clone()], "[2]", true).unwrap();
        let trk_doc = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
                r#"<w:p><w:bookmarkStart w:id="4" w:name="ZOTERO_BREF_trk1"/><w:r><w:t xml:space="preserve">Alpha </w:t></w:r>{f_t1}<w:bookmarkEnd w:id="4"/><w:r><w:t>.</w:t></w:r></w:p>"#,
                r#"<w:p><w:ins w:id="10" w:author="Editor" w:date="2026-01-01T00:00:00Z"><w:r><w:t xml:space="preserve">Beta </w:t></w:r>{f_t2}</w:ins><w:r><w:t>.</w:t></w:r></w:p>"#,
                r#"</w:body></w:document>"#
            ),
            f_t1 = f_t1,
            f_t2 = f_t2,
        );
        let (trk_out, trk_rep) = remove_zotero_citation_fields(
            &[("word/document.xml", &trk_doc)],
            &CiteRemoveOptions {
                field_ids: vec!["cidTrk1".to_string(), "cidTrk2".to_string()],
                keys: Vec::new(),
                track: true,
                author: Some("Editor".to_string()),
                sync_previews: true,
                style_mode: Some(PreviewCiteStyle::Gbt7714Numeric),
                trim_whitespace: true,
            },
        )
        .unwrap();
        assert_eq!(trk_rep.fields_removed, 2);
        assert_eq!(trk_rep.tracked_deletions, 1); // cidTrk1 wrapped in <w:del>, cidTrk2 directly excised from same-author <w:ins>
        assert_eq!(trk_rep.bookmarks_removed, 1);
        let trk_xml = &trk_out[0].1;
        verify_well_formed_xml(trk_xml).unwrap();
        let trk_idx = DocumentIndex::parse(trk_xml).unwrap();
        assert!(validate_citations(trk_xml, &trk_idx).is_ok());
        assert_eq!(trk_idx.fields.len(), 0);
        assert!(!trk_xml.contains("ZOTERO_BREF_trk1"));
        assert!(trk_xml.contains(r#"<w:del w:id="11" w:author="Editor""#));
        assert!(trk_xml.contains("<w:delText>[1]</w:delText>"));
        assert_eq!(trk_idx.paragraphs[0].final_text, "Alpha .");
        assert_eq!(trk_idx.paragraphs[0].original_text, "Alpha [1].");
        assert!(!trk_xml.contains("cidTrk2"));
    }

    #[test]
    fn sync_previews_with_csl_renders_superscript_italic_bold_bib_and_preserves_ignorable() {
        let csl_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<style xmlns="http://purl.org/net/xbiblio/csl" class="in-text" version="1.0" default-locale="en-US">
  <info>
    <title>Custom Nature</title>
    <id>http://www.zotero.org/styles/custom-nature</id>
    <category citation-format="numeric"/>
  </info>
  <macro name="author">
    <names variable="author">
      <name name-as-sort-order="all" sort-separator=", " initialize-with=". " and="symbol" delimiter=", " delimiter-precedes-last="never"/>
    </names>
  </macro>
  <citation collapse="citation-number">
    <sort><key variable="citation-number"/></sort>
    <layout vertical-align="sup" delimiter=",">
      <text variable="citation-number"/>
    </layout>
  </citation>
  <bibliography second-field-align="flush">
    <layout suffix=".">
      <text variable="citation-number" suffix="."/>
      <group delimiter=". ">
        <text macro="author"/>
        <text variable="title"/>
        <group delimiter=", ">
          <text variable="container-title" font-style="italic"/>
          <text variable="volume" font-weight="bold"/>
          <text variable="page"/>
        </group>
        <date variable="issued" prefix="(" suffix=")">
          <date-part name="year"/>
        </date>
      </group>
    </layout>
  </bibliography>
</style>"#;
        let compiled = CompiledCslStyle::parse_xml_with_path(csl_xml, None).unwrap();

        let e1 = BibEntry {
            key: "K1".to_string(),
            uri: "http://zotero.org/users/1/items/K1".to_string(),
            title: "Energy Budget".to_string(),
            first_author: "Smith".to_string(),
            year: "2023".to_string(),
            csl_json: json!({
                "id": "K1",
                "type": "article-journal",
                "title": "Energy Budget",
                "author": [{ "family": "Smith", "given": "Alice" }],
                "container-title": "Nature",
                "volume": "620",
                "page": "100-110",
                "issued": { "date-parts": [[2023]] }
            }),
        };
        let e2 = BibEntry {
            key: "K2".to_string(),
            uri: "http://zotero.org/users/1/items/K2".to_string(),
            title: "Jet Stream".to_string(),
            first_author: "Doe".to_string(),
            year: "2024".to_string(),
            csl_json: json!({
                "id": "K2",
                "type": "article-journal",
                "title": "Jet Stream",
                "author": [{ "family": "Doe", "given": "Bob" }],
                "container-title": "Science",
                "volume": "385",
                "page": "20-25",
                "issued": { "date-parts": [[2024]] }
            }),
        };
        let e3 = BibEntry {
            key: "K3".to_string(),
            uri: "http://zotero.org/users/1/items/K3".to_string(),
            title: "Monsoon Shift".to_string(),
            first_author: "Lee".to_string(),
            year: "2024".to_string(),
            csl_json: json!({
                "id": "K3",
                "type": "article-journal",
                "title": "Monsoon Shift",
                "author": [{ "family": "Lee", "given": "Chris" }],
                "container-title": "Nat. Geosci.",
                "volume": "17",
                "page": "50-55",
                "issued": { "date-parts": [[2024]] }
            }),
        };

        let f1 = ZoteroLiveBuilder::build_field_xml("cid1", &[e1, e2, e3], "?", false).unwrap();
        let bibl = concat!(
            r#"<w:p><w:pPr><w:pStyle w:val="Bibliography"/></w:pPr>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText xml:space="preserve"> ADDIN ZOTERO_BIBL {"uncited":[]} CSL_BIBLIOGRAPHY </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>placeholder</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r></w:p>"#,
        );
        let doc_xml = format!(
            concat!(
                r#"<?xml version="1.0" encoding="UTF-8"?>"#,
                r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" "#,
                r#"xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" "#,
                r#"xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" "#,
                r#"mc:Ignorable="w14">"#,
                r#"<w:body><w:docGrid w:linePitch="312"/>"#,
                r#"<w:p><w:r><w:t>Results</w:t></w:r>{f1}<w:r><w:t>.</w:t></w:r></w:p>"#,
                r#"{bibl}"#,
                r#"<w:sectPr/></w:body></w:document>"#,
            ),
            f1 = f1,
            bibl = bibl,
        );

        let (updated, rep) = sync_zotero_citation_previews_in_parts_with_csl(
            &[("word/document.xml", &doc_xml)],
            &compiled,
            SyncPreviewOptions {
                with_bib: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rep.engine.as_deref(), Some("csl-1.0.2"));
        assert_eq!(
            rep.csl_id.as_deref(),
            Some("http://www.zotero.org/styles/custom-nature")
        );
        assert!(rep.warnings.is_empty(), "{:?}", rep.warnings);
        assert_eq!(rep.fields_updated, 1);
        assert_eq!(rep.unique_references, 3);
        assert_eq!(rep.bib_entries_updated, 3);
        assert_eq!(rep.changes[0].after, "1\u{2013}3");

        let out_xml = &updated[0].1;
        verify_well_formed_xml(out_xml).unwrap();
        let idx = DocumentIndex::parse(out_xml).unwrap();
        assert!(idx.ignorable_ok);
        assert!(validate_citations(out_xml, &idx).is_ok());
        assert!(out_xml.contains(r#"w:val="superscript""#));
        assert!(out_xml.contains("<w:i/>"));
        assert!(out_xml.contains("<w:b/>"));
        assert!(out_xml.contains(r#"<w:snapToGrid w:val="0"/>"#));
    }

    #[test]
    fn collapse_empty_ins_wrappers_preserves_nested_content_and_avoids_overlapping_deletes() {
        let nested_keep = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:ins w:id="1" w:author="A" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:ins w:id="2" w:author="B" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:r><w:t>Keep me</w:t></w:r>"#,
            r#"</w:ins></w:ins>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let kept = collapse_empty_ins_wrappers(nested_keep).unwrap();
        assert_eq!(kept, nested_keep);
        assert!(kept.contains(r#"<w:ins w:id="1""#));
        assert!(kept.contains(r#"<w:ins w:id="2""#));
        assert!(kept.contains("Keep me"));

        let nested_empty = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>"#,
            r#"<w:r><w:t>Before</w:t></w:r>"#,
            r#"<w:ins w:id="10" w:author="A" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:ins w:id="11" w:author="B" w:date="2026-01-01T00:00:00Z"></w:ins>"#,
            r#"<w:ins w:id="12" w:author="C" w:date="2026-01-01T00:00:00Z"/>"#,
            r#"</w:ins>"#,
            r#"<w:ins w:id="20" w:author="A" w:date="2026-01-01T00:00:00Z">"#,
            r#"<w:ins w:id="21" w:author="B" w:date="2026-01-01T00:00:00Z"></w:ins>"#,
            r#"<w:r><w:t>Survive</w:t></w:r>"#,
            r#"</w:ins>"#,
            r#"</w:p></w:body></w:document>"#,
        );
        let collapsed = collapse_empty_ins_wrappers(nested_empty).unwrap();
        verify_well_formed_xml(&collapsed).unwrap();
        assert!(!collapsed.contains(r#"w:id="10""#));
        assert!(!collapsed.contains(r#"w:id="11""#));
        assert!(!collapsed.contains(r#"w:id="12""#));
        assert!(collapsed.contains(r#"w:id="20""#));
        assert!(!collapsed.contains(r#"w:id="21""#));
        assert!(collapsed.contains("Before"));
        assert!(collapsed.contains("Survive"));

        let structural_ins = concat!(
            r#"<?xml version="1.0" encoding="UTF-8"?>"#,
            r#"<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>"#,
            r#"<w:p><w:pPr><w:rPr><w:ins w:id="30" w:author="A" w:date="2026-01-01T00:00:00Z"/></w:rPr>"#,
            r#"<w:pPrChange w:id="31" w:author="A" w:date="2026-01-01T00:00:00Z"><w:pPr><w:rPr><w:ins w:id="32" w:author="A" w:date="2026-01-01T00:00:00Z"/></w:rPr></w:pPr></w:pPrChange></w:pPr>"#,
            r#"<w:r><w:t>Para</w:t></w:r></w:p>"#,
            r#"<w:tbl><w:tr><w:trPr><w:ins w:id="33" w:author="A" w:date="2026-01-01T00:00:00Z"/></w:trPr><w:tc><w:p><w:r><w:t>Cell</w:t></w:r></w:p></w:tc></w:tr></w:tbl>"#,
            r#"</w:body></w:document>"#,
        );
        let preserved = collapse_empty_ins_wrappers(structural_ins).unwrap();
        assert_eq!(preserved, structural_ins);
    }

    #[test]
    fn cleanup_marked_paragraph_isolates_p_depth_fallback_and_rpr_change() {
        let marker_body = "wordx-cite-del-marker";
        let para_xml = concat!(
            r#"<w:p>"#,
            r#"<w:r><w:rPr><w:b/><w:rPrChange w:id="1" w:author="Ed" w:date="2026-01-01T00:00:00Z"><w:rPr><w:i/></w:rPr></w:rPrChange></w:rPr><w:t xml:space="preserve">Lead </w:t></w:r>"#,
            r#"<!--wordx-cite-del-marker-->"#,
            r#"<w:r><w:t>.</w:t></w:r>"#,
            r#"<w:r><w:drawing><mc:AlternateContent><mc:Choice Requires="wps"><w:txbxContent>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Box  </w:t></w:r><!--wordx-cite-del-marker--><w:r><w:t>  keep</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></mc:Choice><mc:Fallback><w:pict><v:textbox><w:txbxContent>"#,
            r#"<w:p><w:r><w:t xml:space="preserve">Fb  </w:t></w:r><!--wordx-cite-del-marker--><w:r><w:t>  keep</w:t></w:r></w:p>"#,
            r#"</w:txbxContent></v:textbox></w:pict></mc:Fallback></mc:AlternateContent></w:drawing></w:r>"#,
            r#"</w:p>"#,
        );
        let cleaned = cleanup_marked_paragraph(para_xml, marker_body).unwrap();
        verify_well_formed_xml(&cleaned).unwrap();
        // Outer paragraph marker removed and trailing space before '.' trimmed;
        // inner textbox Choice & Fallback markers/spaces untouched at outer p_depth == 1.
        assert!(cleaned.contains(r#"<w:t>Lead</w:t></w:r><w:r><w:t>.</w:t>"#));
        assert!(cleaned.contains(
            r#"<w:t xml:space="preserve">Box  </w:t></w:r><!--wordx-cite-del-marker-->"#
        ));
        assert!(
            cleaned.contains(
                r#"<w:t xml:space="preserve">Fb  </w:t></w:r><!--wordx-cite-del-marker-->"#
            )
        );
        assert!(cleaned.contains(r#"<w:rPrChange w:id="1""#));
    }

    #[test]
    fn sync_zotero_previews_preserves_interleaved_comments_and_bookmarks() {
        let e1 = sample_entry("K1", &["Smith"], "2024");
        let e2 = sample_entry("K2", &["Lee"], "2025");

        let f1 = ZoteroLiveBuilder::build_field_xml("cidMk1", &[e1], "?", false).unwrap();
        let field_rpr = RunBuilder::from_style("", &RunStyle::default()).build_rpr_xml();
        let begin_marker = format!(r#"<w:r>{field_rpr}<w:fldChar w:fldCharType="begin"/></w:r>"#);
        let sep_marker = format!(r#"<w:r>{field_rpr}<w:fldChar w:fldCharType="separate"/></w:r>"#);
        let end_marker = format!(r#"<w:r>{field_rpr}<w:fldChar w:fldCharType="end"/></w:r>"#);

        let f1_marked = f1
            .replacen(
                &begin_marker,
                &format!(r#"{begin_marker}<w:commentRangeStart w:id="7"/><w:bookmarkStart w:id="1" w:name="_RefInstr"/>"#),
                1,
            )
            .replacen(
                &sep_marker,
                &format!(r#"<w:commentRangeEnd w:id="7"/><w:r><w:commentReference w:id="7"/></w:r>{sep_marker}<w:commentRangeStart w:id="8"/>"#),
                1,
            )
            .replacen(
                &end_marker,
                &format!(r#"<w:bookmarkEnd w:id="1"/><w:commentRangeEnd w:id="8"/><w:r><w:commentReference w:id="8"/></w:r>{end_marker}"#),
                1,
            );

        let simple_payload = json!({
            "citationID": "cidMk2",
            "properties": {
                "formattedCitation": "stale",
                "plainCitation": "stale"
            },
            "citationItems": [{
                "id": e2.uri,
                "uris": [e2.uri],
                "itemData": e2.csl_json
            }]
        })
        .to_string();
        let simple_instr = format!(
            " ADDIN ZOTERO_ITEM CSL_CITATION {} ",
            simple_payload.replace('"', "&quot;")
        );
        let f2_simple = format!(
            concat!(
                r#"<w:fldSimple w:instr="{instr}">"#,
                r#"<w:commentRangeStart w:id="9"/>"#,
                r#"<w:bookmarkStart w:id="2" w:name="_RefSimple"/>"#,
                r#"<w:r><w:t>stale</w:t></w:r>"#,
                r#"<w:bookmarkEnd w:id="2"/>"#,
                r#"<w:commentRangeEnd w:id="9"/>"#,
                r#"<w:r><w:commentReference w:id="9"/></w:r>"#,
                r#"</w:fldSimple>"#,
            ),
            instr = simple_instr,
        );

        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{f1_marked}<w:r><w:t xml:space="preserve"> and </w:t></w:r>{f2_simple}</w:p></w:body></w:document>"#
        );

        let (updated_parts, rep) = sync_zotero_citation_previews_in_parts_with_opts(
            &[("word/document.xml", &doc)],
            PreviewCiteStyle::NatureNumeric,
            false,
        )
        .unwrap();
        assert_eq!(rep.fields_updated, 2);
        let updated = &updated_parts[0].1;
        verify_well_formed_xml(updated).unwrap();

        let idx = DocumentIndex::parse(updated).unwrap();
        assert!(validate_citations(updated, &idx).is_ok());
        assert_eq!(idx.fields.len(), 2);
        assert_eq!(idx.fields[0].display_text, "1");
        assert_eq!(idx.fields[1].display_text, "2");

        for expected_marker in [
            r#"<w:commentRangeStart w:id="7"/>"#,
            r#"<w:commentRangeEnd w:id="7"/>"#,
            r#"<w:commentReference w:id="7"/>"#,
            r#"<w:commentRangeStart w:id="8"/>"#,
            r#"<w:commentRangeEnd w:id="8"/>"#,
            r#"<w:commentReference w:id="8"/>"#,
            r#"<w:commentRangeStart w:id="9"/>"#,
            r#"<w:commentRangeEnd w:id="9"/>"#,
            r#"<w:commentReference w:id="9"/>"#,
            r#"<w:bookmarkStart w:id="1" w:name="_RefInstr"/>"#,
            r#"<w:bookmarkEnd w:id="1"/>"#,
            r#"<w:bookmarkStart w:id="2" w:name="_RefSimple"/>"#,
            r#"<w:bookmarkEnd w:id="2"/>"#,
        ] {
            assert!(
                updated.contains(expected_marker),
                "missing preserved marker {expected_marker} in {updated}"
            );
        }

        // Verify idempotency after marker-preserving sync.
        let (re_parts, re_rep) = sync_zotero_citation_previews_in_parts_with_opts(
            &[("word/document.xml", updated)],
            PreviewCiteStyle::NatureNumeric,
            false,
        )
        .unwrap();
        assert!(re_parts.is_empty());
        assert_eq!(re_rep.fields_updated, 0);
    }

    #[test]
    fn merge_and_remove_scale_with_300_citations_and_brefs() {
        const PAIR_COUNT: usize = 150;
        const FIELD_COUNT: usize = PAIR_COUNT * 2;

        let field_rpr = RunBuilder::from_style("", &RunStyle::default()).build_rpr_xml();
        let begin_marker = format!(r#"<w:r>{field_rpr}<w:fldChar w:fldCharType="begin"/></w:r>"#);
        let end_marker = format!(r#"<w:r>{field_rpr}<w:fldChar w:fldCharType="end"/></w:r>"#);

        let mut body_runs = String::with_capacity(FIELD_COUNT * 1024);
        let mut remove_field_ids = Vec::with_capacity(FIELD_COUNT);
        for pair_idx in 0..PAIR_COUNT {
            for side in 0..2 {
                let idx = pair_idx * 2 + side;
                let key = format!("SCALEK{idx:03}");
                let cid = format!("scaleCid{idx:03}");
                let author = format!("Author{idx:03}");
                let year = format!("{}", 1900 + (idx % 125));
                let entry = sample_entry(&key, &[&author], &year);
                let field_xml = ZoteroLiveBuilder::build_field_xml(
                    &cid,
                    &[entry],
                    &format!("[{}]", idx + 1),
                    false,
                )
                .unwrap();
                let bm_id = idx + 1;
                if side == 0 {
                    // Start tag outside before field0, end tag inside field0 so gap between field0 and field1 is empty.
                    let marked = field_xml.replacen(
                        &end_marker,
                        &format!(r#"<w:bookmarkEnd w:id="{bm_id}"/>{end_marker}"#),
                        1,
                    );
                    body_runs.push_str(&format!(
                        r#"<w:bookmarkStart w:id="{bm_id}" w:name="ZOTERO_BREF_SCALE_{idx:03}"/>{marked}"#
                    ));
                } else {
                    // Start tag inside field1, end tag outside after field1 so extra_bm_deletes is exercised on merge and remove.
                    let marked = field_xml.replacen(
                        &begin_marker,
                        &format!(
                            r#"{begin_marker}<w:bookmarkStart w:id="{bm_id}" w:name="ZOTERO_BREF_SCALE_{idx:03}"/>"#
                        ),
                        1,
                    );
                    body_runs.push_str(&format!(r#"{marked}<w:bookmarkEnd w:id="{bm_id}"/>"#));
                }
                remove_field_ids.push(cid);
            }
            body_runs.push_str(r#"<w:r><w:t xml:space="preserve"> sentence gap. </w:t></w:r>"#);
        }
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{body_runs}</w:p></w:body></w:document>"#
        );

        let merge_start = std::time::Instant::now();
        let (merged_parts, merge_rep) = merge_zotero_citation_fields_in_parts(
            &[("word/document.xml", &doc)],
            &CiteMergeOptions {
                adjacent: true,
                style_mode: Some(PreviewCiteStyle::NatureNumeric),
                ..Default::default()
            },
        )
        .unwrap();
        let merge_elapsed = merge_start.elapsed();
        assert_eq!(merge_rep.groups_merged, PAIR_COUNT);
        assert_eq!(merge_rep.fields_absorbed, PAIR_COUNT);
        assert_eq!(merged_parts.len(), 1);
        verify_well_formed_xml(&merged_parts[0].1).unwrap();
        let merged_idx = DocumentIndex::parse(&merged_parts[0].1).unwrap();
        assert!(validate_citations(&merged_parts[0].1, &merged_idx).is_ok());

        // Remove 290 of the 300 citations so both surviving-field overlap checks
        // and exclusive ZOTERO_BREF_* bookmark deletions are exercised at scale.
        let remove_start = std::time::Instant::now();
        let (removed_parts, remove_rep) = remove_zotero_citation_fields(
            &[("word/document.xml", &doc)],
            &CiteRemoveOptions {
                field_ids: remove_field_ids[..FIELD_COUNT - 10].to_vec(),
                sync_previews: false,
                trim_whitespace: false,
                ..Default::default()
            },
        )
        .unwrap();
        let remove_elapsed = remove_start.elapsed();
        assert_eq!(remove_rep.fields_removed, FIELD_COUNT - 10);
        assert_eq!(remove_rep.bookmarks_removed, FIELD_COUNT - 10);
        assert_eq!(removed_parts.len(), 1);
        verify_well_formed_xml(&removed_parts[0].1).unwrap();
        let removed_idx = DocumentIndex::parse(&removed_parts[0].1).unwrap();
        assert!(validate_citations(&removed_parts[0].1, &removed_idx).is_ok());

        eprintln!(
            "[scaling-300] merge_150_pairs={:.2}ms remove_290_of_300={:.2}ms total={:.2}ms",
            merge_elapsed.as_secs_f64() * 1000.0,
            remove_elapsed.as_secs_f64() * 1000.0,
            (merge_elapsed + remove_elapsed).as_secs_f64() * 1000.0,
        );

        let max_total = if cfg!(debug_assertions) {
            std::time::Duration::from_secs(15)
        } else {
            std::time::Duration::from_secs(2)
        };
        assert!(
            merge_elapsed + remove_elapsed < max_total,
            "300-citation merge + remove exceeded budget {max_total:?}: merge={merge_elapsed:?}, remove={remove_elapsed:?}"
        );
    }

    fn make_test_field_span(
        index: usize,
        start: usize,
        end: usize,
        instr_text: &str,
        display_text: &str,
    ) -> wordx_span::FieldSpan {
        wordx_span::FieldSpan {
            index,
            begin_run_span: ByteSpan { start, end: start },
            separate_run_span: None,
            end_run_span: Some(ByteSpan { start: end, end }),
            full_span: ByteSpan { start, end },
            para_idx: Some(0),
            end_para_idx: Some(0),
            instr_text: instr_text.to_string(),
            display_text: display_text.to_string(),
            fld_data: None,
            balanced: true,
            in_revision: false,
        }
    }

    #[test]
    fn field_span_index_handles_nested_and_boundary_non_zotero_fields() {
        let fields = vec![
            make_test_field_span(0, 10, 100, " OUTER ", "outer"),
            make_test_field_span(1, 20, 50, " INNER ", "inner"),
            make_test_field_span(2, 60, 60, " ZERO ", ""),
            make_test_field_span(3, 120, 140, " TAIL ", "tail"),
        ];
        let index = FieldSpanIndex::build(&fields);

        // Exhaustive parity check against the O(F) brute-force predicate.
        for gap_start in [0, 5, 10, 15, 20, 50, 60, 61, 100, 120, 140, 150] {
            for gap_end in [0, 10, 49, 50, 60, 99, 100, 119, 140, 150] {
                let expected = fields
                    .iter()
                    .any(|f| f.full_span.start >= gap_start && f.full_span.end <= gap_end);
                assert_eq!(
                    index.has_field_within(gap_start, gap_end),
                    expected,
                    "mismatch for gap [{gap_start}, {gap_end}]"
                );
            }
        }

        // End-to-end check: a nested non-Zotero field between two Zotero citations
        // must prevent adjacent-mode merging.
        let e1 = sample_entry("NF1", &["Alpha"], "2023");
        let e2 = sample_entry("NF2", &["Beta"], "2024");
        let f1 = ZoteroLiveBuilder::build_field_xml("cidNf1", &[e1], "[1]", false).unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml("cidNf2", &[e2], "[2]", false).unwrap();
        let nested_non_zotero = concat!(
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> IF 1 = 1 "</w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="begin"/></w:r>"#,
            r#"<w:r><w:instrText> PAGE </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t>1</w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
            r#"<w:r><w:instrText>" "" </w:instrText></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="separate"/></w:r>"#,
            r#"<w:r><w:t></w:t></w:r>"#,
            r#"<w:r><w:fldChar w:fldCharType="end"/></w:r>"#,
        );
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{f1}{nested_non_zotero}{f2}</w:p></w:body></w:document>"#
        );
        let (updated, rep) = merge_zotero_citation_fields_in_parts(
            &[("word/document.xml", &doc)],
            &CiteMergeOptions {
                adjacent: true,
                style_mode: Some(PreviewCiteStyle::NatureNumeric),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(updated.is_empty());
        assert_eq!(rep.groups_merged, 0);
    }

    #[test]
    fn post_sync_citation_index_preserves_first_match_and_fallback_order() {
        let mut idx = DocumentIndex::parse(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body/></w:document>"#,
        )
        .unwrap();
        idx.fields = vec![
            make_test_field_span(
                0,
                0,
                10,
                r#" ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"dupCid","citationItems":[]} "#,
                "first-dup",
            ),
            make_test_field_span(
                1,
                10,
                20,
                r#" ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"dupCid","citationItems":[]} "#,
                "second-dup",
            ),
            make_test_field_span(
                2,
                20,
                30,
                r#" ADDIN ZOTERO_ITEM CSL_CITATION {"citationItems":[]} "#,
                "no-cid-field",
            ),
            make_test_field_span(
                3,
                30,
                40,
                r#" ADDIN ZOTERO_ITEM CSL_CITATION {"citationID":"esc\"Cid","citationItems":[]} "#,
                "escaped-cid",
            ),
        ];

        let ps = PostSyncCitationIndex::build(&idx);
        assert_eq!(ps.resolve_display_text(Some("dupCid"), 1), "first-dup");
        assert_eq!(ps.resolve_display_text(Some("missingCid"), 0), "");
        assert_eq!(ps.resolve_display_text(None, 2), "no-cid-field");
        assert_eq!(ps.resolve_display_text(None, 99), "");
        assert_eq!(ps.resolve_display_text(Some("esc\"Cid"), 0), "escaped-cid");
    }

    #[test]
    fn bref_field_index_classifies_shared_exclusive_and_boundary_bookmarks() {
        let mut idx = DocumentIndex::parse(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body/></w:document>"#,
        )
        .unwrap();
        // Field 0 (surviving): [10, 30)
        // Field 1 (removed):   [40, 60)
        idx.fields = vec![
            make_test_field_span(0, 10, 30, " SURV ", "[1]"),
            make_test_field_span(1, 40, 60, " REM ", "[2]"),
        ];
        idx.bookmarks = vec![
            // Shared across surviving field 0 and removed field 1 -> must survive.
            wordx_span::BookmarkSpan {
                id: "1".to_string(),
                name: "ZOTERO_BREF_SHARED".to_string(),
                para_idx: Some(0),
                start_span: ByteSpan { start: 15, end: 20 },
                end_span: Some(ByteSpan { start: 55, end: 62 }),
            },
            // Exclusive to removed field 1, with both tags outside [40, 60) -> removed + extra deletes.
            wordx_span::BookmarkSpan {
                id: "2".to_string(),
                name: "ZOTERO_BREF_EXCL".to_string(),
                para_idx: Some(0),
                start_span: ByteSpan { start: 35, end: 40 },
                end_span: Some(ByteSpan { start: 60, end: 65 }),
            },
            // Non-Zotero bookmark -> ignored.
            wordx_span::BookmarkSpan {
                id: "3".to_string(),
                name: "_RefOther".to_string(),
                para_idx: Some(0),
                start_span: ByteSpan { start: 42, end: 44 },
                end_span: Some(ByteSpan { start: 50, end: 52 }),
            },
            // Touches surviving field 0 ONLY at boundary 30 (strict overlap is false) and
            // touches removed field 1 at inclusive boundary 40 -> exclusive to removed field 1.
            wordx_span::BookmarkSpan {
                id: "4".to_string(),
                name: "ZOTERO_BREF_BOUNDARY".to_string(),
                para_idx: Some(0),
                start_span: ByteSpan { start: 30, end: 32 },
                end_span: Some(ByteSpan { start: 38, end: 40 }),
            },
        ];

        let removed_set: HashSet<usize> = [1usize].into_iter().collect();
        let bref_idx = BrefFieldIndex::build(&idx, &removed_set);
        let mut extra_deletes = Vec::new();
        let (surviving_ids, removed_ids, removed_count) =
            bref_idx.collect_for_field(&idx.fields[1], &mut extra_deletes);

        assert_eq!(surviving_ids, ["1".to_string()].into_iter().collect());
        assert_eq!(
            removed_ids,
            ["2".to_string(), "4".to_string()].into_iter().collect()
        );
        assert_eq!(removed_count, 2);
        assert_eq!(
            extra_deletes,
            vec![
                ByteSpan { start: 30, end: 32 },
                ByteSpan { start: 38, end: 40 },
                ByteSpan { start: 35, end: 40 },
                ByteSpan { start: 60, end: 65 },
            ]
        );
    }

    #[test]
    fn apply_extra_bookmark_deletes_handles_overlapping_occupied_and_duplicate_spans() {
        let source = "0123456789abcdefghijABCDEFGHIJ";
        let initial_occupied = vec![
            ByteSpan { start: 10, end: 15 },
            ByteSpan { start: 2, end: 6 },
            ByteSpan { start: 6, end: 10 },
        ];
        let candidates = vec![
            ByteSpan { start: 0, end: 2 },   // free -> delete
            ByteSpan { start: 0, end: 2 },   // duplicate -> ignored
            ByteSpan { start: 1, end: 3 },   // overlaps (0,2) and (2,6) -> skipped
            ByteSpan { start: 4, end: 8 },   // overlaps (2,6)/(6,10) -> skipped
            ByteSpan { start: 15, end: 18 }, // free -> delete
            ByteSpan { start: 16, end: 20 }, // overlaps newly added (15,18) -> skipped
            ByteSpan { start: 18, end: 21 }, // touches (15,18) -> free -> delete
            ByteSpan { start: 6, end: 6 }, // zero-length between touching (2,6) & (6,10) -> no strict overlap
        ];

        let mut occupied = initial_occupied.clone();
        let mut patches = PatchSet::new();
        apply_extra_bookmark_deletes(candidates.clone(), &mut occupied, &mut patches);
        let fast_result = patches.apply(source).unwrap();

        // Brute-force reference matching original semantics.
        let mut ref_candidates = candidates;
        ref_candidates.sort_by_key(|s| (s.start, s.end));
        ref_candidates.dedup();
        let mut ref_occupied = initial_occupied;
        let mut ref_patches = PatchSet::new();
        for sp in ref_candidates {
            if !ref_occupied.iter().any(|o| spans_overlap_bytes(*o, sp)) {
                ref_patches.delete(sp);
                ref_occupied.push(sp);
            }
        }
        let ref_result = ref_patches.apply(source).unwrap();

        assert_eq!(fast_result, ref_result);
        assert_eq!(fast_result, "23456789abcdeBCDEFGHIJ");
    }
}
