use std::collections::{BTreeSet, HashMap};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordx_span::{ByteSpan, DocumentIndex, PatchSet, RunBuilder, RunStyle, escape_xml_text};

use crate::CiteError;
use crate::backend::{BibEntry, CitationItemSpec, ResolvedCitationItem, resolved_item_to_citation_item};
use crate::detect::{CitationKind, classify_instr, extract_zotero_json_slice};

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
                if matches!(e.name().as_ref(), b"w:ins" | b"w:del") {
                    return true;
                }
            }
            Ok(Event::End(ref e)) => {
                if matches!(e.name().as_ref(), b"w:ins" | b"w:del") {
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
        || field.full_span.slice(doc_xml).contains(r#"w:val="superscript""#);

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
    let (mut updated_parts, mut report) = sync_zotero_citation_previews_in_parts_with_opts(
        &[("word/document.xml", doc_xml)],
        style_mode,
        with_bib,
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
    let mut ref_to_num: HashMap<String, usize> = HashMap::new();
    let mut unique_refs: Vec<UniqueRef> = Vec::new();
    let mut next_num = 1usize;

    for (part_idx, &(_, xml)) in parts.iter().enumerate() {
        let index = DocumentIndex::parse(xml)?;
        for field in index.fields {
            match classify_instr(&field.instr_text) {
                CitationKind::ZoteroItem => {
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

    let year_disambig = build_year_disambiguation(&unique_refs, style_mode);
    let fields_scanned = parsed_fields.len();
    let unique_references = ref_to_num.len();
    let mut part_patches: Vec<PatchSet> = (0..parts.len()).map(|_| PatchSet::new()).collect();
    let mut changes = Vec::new();

    for mut pf in parsed_fields {
        let part_name = parts[pf.part_idx].0;
        let part_xml = parts[pf.part_idx].1;
        let (new_label, superscript) = match style_mode {
            PreviewCiteStyle::NatureNumeric => {
                let nums: BTreeSet<usize> = pf
                    .items
                    .iter()
                    .filter_map(|item| ref_to_num.get(&canonical_item_key(item)).copied())
                    .collect();
                (format_nature_numbers(&nums), true)
            }
            PreviewCiteStyle::Gbt7714Numeric => {
                let nums: BTreeSet<usize> = pf
                    .items
                    .iter()
                    .filter_map(|item| ref_to_num.get(&canonical_item_key(item)).copied())
                    .collect();
                let inner = format_nature_numbers(&nums);
                let label = if inner.is_empty() {
                    String::new()
                } else {
                    format!("[{inner}]")
                };
                (label, true)
            }
            PreviewCiteStyle::IeeeNumeric => {
                let nums: BTreeSet<usize> = pf
                    .items
                    .iter()
                    .filter_map(|item| ref_to_num.get(&canonical_item_key(item)).copied())
                    .collect();
                (format_ieee_numbers(&nums), false)
            }
            PreviewCiteStyle::AuthorYear
            | PreviewCiteStyle::Gbt7714AuthorYear
            | PreviewCiteStyle::Apa7 => (
                format_author_year_items_with_style(&pf.items, style_mode, &year_disambig),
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
            let citation_id = pf
                .payload
                .get("citationID")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let run_style = extract_field_run_style(pf.field.full_span.slice(part_xml));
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
    if with_bib && !bib_fields.is_empty() {
        let bib_lines = format_bibliography_entries(&unique_refs, style_mode, &year_disambig);
        for bf in bib_fields {
            let (Some(sep), Some(end)) = (bf.field.separate_run_span, bf.field.end_run_span) else {
                continue;
            };
            let part_xml = parts[bf.part_idx].1;
            let run_style = extract_field_run_style(bf.field.full_span.slice(part_xml));
            let rpr = RunBuilder::from_style("", &run_style).build_rpr_xml();
            let same_para = bf.field.para_idx == bf.field.end_para_idx;
            let replacement_xml = if bib_lines.is_empty() {
                if same_para {
                    RunBuilder::from_style(" ", &run_style).build_xml()
                } else {
                    "</w:p><w:p>".to_string()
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
                let joiner = if same_para {
                    format!("<w:r>{rpr}<w:br/></w:r>")
                } else {
                    "</w:p><w:p>".to_string()
                };
                runs.join(&joiner)
            };
            if sep.end <= end.start && &part_xml[sep.end..end.start] != replacement_xml {
                part_patches[bf.part_idx].replace(
                    ByteSpan {
                        start: sep.end,
                        end: end.start,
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
        if !patches.is_empty() {
            let updated = patches.apply(parts[idx].1)?;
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
                obj.entry("label".to_string()).or_insert_with(|| json!("page"));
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
        if let Some(first_uri) = uris.iter().find_map(|u| u.as_str()).filter(|s| !s.is_empty()) {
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

/// Formats CSL `citationItems[]` in author-year style:
/// `([prefix][Author, ]year[, <abbrev_label> locator][suffix]; ...)`.
pub fn format_author_year_items(items: &[Value]) -> String {
    format_author_year_items_with_style(items, PreviewCiteStyle::AuthorYear, &HashMap::new())
}

fn format_author_year_items_with_style(
    items: &[Value],
    style: PreviewCiteStyle,
    year_disambig: &HashMap<String, String>,
) -> String {
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let mut buf = String::new();
        if let Some(pfx) = item
            .get("prefix")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
        {
            buf.push_str(pfx);
            if !pfx.ends_with(char::is_whitespace) {
                buf.push(' ');
            }
        }

        let suppress_author = item
            .get("suppress-author")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let key = canonical_item_key(item);
        let year = year_disambig
            .get(&key)
            .cloned()
            .unwrap_or_else(|| extract_year_label(item));
        if suppress_author {
            buf.push_str(&year);
        } else {
            let author = extract_author_label_for_style(item, style);
            buf.push_str(&format!("{author}, {year}"));
        }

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
            buf.push_str(&format!(", {} {loc}", abbrev_locator_label(raw_label)));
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
                buf.push(' ');
            }
            buf.push_str(sfx);
        }

        entries.push(buf);
    }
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

fn build_year_disambiguation(
    unique_refs: &[UniqueRef],
    style: PreviewCiteStyle,
) -> HashMap<String, String> {
    if !matches!(
        style,
        PreviewCiteStyle::Apa7 | PreviewCiteStyle::Gbt7714AuthorYear | PreviewCiteStyle::AuthorYear
    ) {
        return HashMap::new();
    }
    let mut groups: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (idx, u) in unique_refs.iter().enumerate() {
        let author = extract_author_label_for_style(&u.item, style);
        let year = extract_year_label(&u.item);
        groups.entry((author, year)).or_default().push(idx);
    }
    let mut map = HashMap::new();
    for ((_, base_year), mut indices) in groups {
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
            map.insert(unique_refs[idx].key.clone(), labeled);
        }
    }
    map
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

fn format_gbt_author(a: &ParsedAuthor) -> String {
    if a.is_cjk {
        a.in_text_name()
    } else if a.given.is_empty() {
        a.family.to_ascii_uppercase()
    } else {
        format!(
            "{} {}",
            a.family.to_ascii_uppercase(),
            format_initials(&a.given, false)
        )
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

fn format_bib_authors(authors: &[ParsedAuthor], style: PreviewCiteStyle) -> String {
    if authors.is_empty() {
        return "Unknown".to_string();
    }
    let is_cjk = authors.iter().any(|a| a.is_cjk);
    match style {
        PreviewCiteStyle::Gbt7714Numeric | PreviewCiteStyle::Gbt7714AuthorYear => {
            let shown: Vec<String> = authors.iter().take(3).map(format_gbt_author).collect();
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
                    _ => format!("{}, and {}", list[..list.len() - 1].join(", "), list[list.len() - 1]),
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
                format!("{}, & {}", list[..list.len() - 1].join(", "), list[list.len() - 1])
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
                _ => format!("{}, & {}", list[..list.len() - 1].join(", "), list[list.len() - 1]),
            }
        }
    }
}

fn format_bibliography_entries(
    unique_refs: &[UniqueRef],
    style: PreviewCiteStyle,
    year_disambig: &HashMap<String, String>,
) -> Vec<String> {
    let mut ordered: Vec<&UniqueRef> = unique_refs.iter().collect();
    if matches!(
        style,
        PreviewCiteStyle::AuthorYear | PreviewCiteStyle::Gbt7714AuthorYear | PreviewCiteStyle::Apa7
    ) {
        ordered.sort_by(|a, b| {
            let aa = extract_author_label_for_style(&a.item, style).to_ascii_lowercase();
            let ab = extract_author_label_for_style(&b.item, style).to_ascii_lowercase();
            let ya = year_disambig
                .get(&a.key)
                .cloned()
                .unwrap_or_else(|| extract_year_label(&a.item));
            let yb = year_disambig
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
            let author_str = format_bib_authors(&authors, style);
            let title = extract_title(&u.item);
            let year = year_disambig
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
                    let mut out = format!("[{}] {author_str}. {title}{marker}.", u.first_num);
                    if !container.is_empty() {
                        out.push_str(&format!(" {container}, {year}"));
                    } else {
                        out.push_str(&format!(" {year}"));
                    }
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
                PreviewCiteStyle::Gbt7714AuthorYear => {
                    let mut out = format!("{author_str}, {year}. {title}{marker}.");
                    if !container.is_empty() {
                        out.push_str(&format!(" {container}"));
                    }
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

pub(crate) fn update_payload_properties(payload: &mut Value, display_text: &str, superscript: bool) {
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
    let mut style = RunStyle::default();
    let mut reader = Reader::from_str(field_xml);
    let mut in_rpr = false;
    let mut saw_east_asia = false;
    let mut found_any_font = false;
    let mut found_size = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) => match e.name().as_ref() {
                b"w:rPr" => in_rpr = true,
                b"w:rFonts" if in_rpr => parse_rfonts(e, &mut style, &mut found_any_font, &mut saw_east_asia),
                b"w:sz" if in_rpr => parse_sz(e, &mut style, &mut found_size),
                b"w:color" if in_rpr => parse_color(e, &mut style),
                _ => {}
            },
            Ok(Event::Empty(ref e)) if in_rpr => match e.name().as_ref() {
                b"w:rFonts" => parse_rfonts(e, &mut style, &mut found_any_font, &mut saw_east_asia),
                b"w:sz" => parse_sz(e, &mut style, &mut found_size),
                b"w:color" => parse_color(e, &mut style),
                _ => {}
            },
            Ok(Event::End(ref e)) if e.name().as_ref() == b"w:rPr" => {
                in_rpr = false;
                if found_any_font || found_size {
                    break;
                }
            }
            _ => {}
        }
    }

    if found_any_font && !saw_east_asia {
        style.east_asia_font = None;
    }
    style
}

fn parse_rfonts(
    e: &quick_xml::events::BytesStart<'_>,
    style: &mut RunStyle,
    found_any: &mut bool,
    saw_east_asia: &mut bool,
) {
    for attr in e.attributes().flatten() {
        let val = String::from_utf8_lossy(&attr.value).into_owned();
        match attr.key.as_ref() {
            b"w:ascii" | b"w:hAnsi" if !val.is_empty() => {
                style.font = val;
                *found_any = true;
            }
            b"w:eastAsia" if !val.is_empty() => {
                style.east_asia_font = Some(val);
                *saw_east_asia = true;
            }
            _ => {}
        }
    }
}

fn parse_sz(
    e: &quick_xml::events::BytesStart<'_>,
    style: &mut RunStyle,
    found_size: &mut bool,
) {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == b"w:val" {
            if let Ok(v) = String::from_utf8_lossy(&attr.value).parse::<u16>() {
                style.size_half_pt = v;
                *found_size = true;
            }
        }
    }
}

fn parse_color(e: &quick_xml::events::BytesStart<'_>, style: &mut RunStyle) {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == b"w:val" {
            let val = String::from_utf8_lossy(&attr.value).into_owned();
            if !val.is_empty() && !val.eq_ignore_ascii_case("auto") {
                style.color = Some(val);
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
        let e1 = sample_entry("K1", &["Chemke", "Coumou"], "2024");
        let e2 = sample_entry("K2", &["Hu"], "2018");
        let e3 = sample_entry("K3", &["Smith", "Jones", "Lee"], "2021");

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

        // Author-Year sync -> (Chemke & Coumou, 2024), (Chemke & Coumou, 2024; Hu, 2018; Smith et al., 2021)
        let (ay_doc, ay_rep) =
            sync_zotero_citation_previews(&nature_doc, PreviewCiteStyle::AuthorYear).unwrap();
        assert_eq!(ay_rep.fields_updated, 3);
        let ay_idx = DocumentIndex::parse(&ay_doc).unwrap();
        assert!(validate_citations(&ay_doc, &ay_idx).is_ok());
        assert_eq!(ay_idx.fields[0].display_text, "(Chemke & Coumou, 2024)");
        assert_eq!(
            ay_idx.fields[1].display_text,
            "(Chemke & Coumou, 2024; Hu, 2018; Smith et al., 2021)"
        );
        assert_eq!(
            ay_idx.fields[2].display_text,
            "(Chemke & Coumou, 2024; Smith et al., 2021)"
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
        assert_eq!(mut_res.display_text, "(Smith et al., 2021; Hu, 2018)");
        let m_idx = DocumentIndex::parse(&mut_res.updated_doc_xml).unwrap();
        assert!(validate_citations(&mut_res.updated_doc_xml, &m_idx).is_ok());
    }

    #[test]
    fn detects_track_changes_touching_zotero_fields() {
        let e1 = sample_entry("K1", &["Chemke"], "2024");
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
        let e1 = sample_entry("K1", &["Chemke"], "2024");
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
            key: "Chemke2024".to_string(),
            uri: "urn:wordx:bibtex:Chemke2024".to_string(),
            title: "Hadley".to_string(),
            first_author: "Chemke".to_string(),
            year: "2024".to_string(),
            csl_json: json!({
                "id": "urn:wordx:bibtex:Chemke2024",
                "type": "article-journal",
                "author": [{ "family": "Chemke" }],
                "issued": { "date-parts": [[2024]] }
            }),
        };
        let bib_field = ZoteroLiveBuilder::build_field_xml_with_specs(
            "cidBib",
            &[ResolvedCitationItem {
                entry: bib_entry,
                spec: CitationItemSpec {
                    key: "Chemke2024".to_string(),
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
                key: "Chemke2024".to_string(),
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
            first_author: authors.first().map(|a| a.0).unwrap_or("Unknown").to_string(),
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
            &[("Chemke", "Rei")],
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
        let f3 = ZoteroLiveBuilder::build_field_xml(
            "cid3",
            &[e1.clone(), e3.clone()],
            "?",
            false,
        )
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
        assert_eq!(i_idx.fields[0].display_text, "[1]");
        assert_eq!(i_idx.fields[1].display_text, "[1]\u{2013}[3]");
        assert_eq!(i_idx.fields[2].display_text, "[1], [3]");
        assert!(!i_idx.fields[0].full_span.slice(&ieee_doc).contains("superscript"));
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
        assert_eq!(g_idx.fields[0].display_text, "(张三, 李四, 2024; 王五 等, 2023)");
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
            "(Smith, 2024b; Smith, 2024a; Smith & Jones, 2022)"
        );
        assert!(apa_doc.contains("Smith, J. (2024a). Arctic Amplification Dataset."));
        assert!(apa_doc.contains("Smith, J. (2024b). Zonal Winds."));
    }
}
