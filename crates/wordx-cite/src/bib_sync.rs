use std::collections::{BTreeSet, HashMap};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordx_span::{DocumentIndex, PatchSet, RunBuilder, RunStyle, escape_xml_text};

use crate::CiteError;
use crate::backend::BibEntry;
use crate::detect::{CitationKind, classify_instr, extract_zotero_json_slice};

/// Offline citation preview formatting mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewCiteStyle {
    NatureNumeric,
    AuthorYear,
}

/// A single citation field updated during `sync_zotero_citation_previews`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncPreviewItem {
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

fn contains_revision_tag(xml_fragment: &str) -> bool {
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

    for entry in append_entries {
        let already_present = items
            .iter()
            .any(|item| citation_item_matches_entry(item, entry));
        if !already_present {
            items.push(bib_entry_to_citation_item(entry, items.len() + 1));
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
    let index = DocumentIndex::parse(doc_xml)?;

    struct ParsedField<'a> {
        field: &'a wordx_span::FieldSpan,
        payload: Value,
        items: Vec<Value>,
    }

    let mut parsed_fields = Vec::new();
    let mut ref_to_num: HashMap<String, usize> = HashMap::new();
    let mut next_num = 1usize;

    for field in &index.fields {
        if classify_instr(&field.instr_text) != CitationKind::ZoteroItem {
            continue;
        }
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
            ref_to_num.entry(key).or_insert_with(|| {
                let num = next_num;
                next_num += 1;
                num
            });
        }

        parsed_fields.push(ParsedField {
            field,
            payload,
            items,
        });
    }

    let fields_scanned = parsed_fields.len();
    let unique_references = ref_to_num.len();
    let mut patches = PatchSet::new();
    let mut changes = Vec::new();

    for mut pf in parsed_fields {
        let (new_label, superscript) = match style_mode {
            PreviewCiteStyle::NatureNumeric => {
                let nums: BTreeSet<usize> = pf
                    .items
                    .iter()
                    .filter_map(|item| ref_to_num.get(&canonical_item_key(item)).copied())
                    .collect();
                (format_nature_numbers(&nums), true)
            }
            PreviewCiteStyle::AuthorYear => (format_author_year_items(&pf.items), false),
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
            .slice(doc_xml)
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
            let run_style = extract_field_run_style(pf.field.full_span.slice(doc_xml));
            update_payload_properties(&mut pf.payload, &new_label, superscript);
            let rebuilt =
                build_field_xml_from_payload(&pf.payload, &new_label, superscript, &run_style)?;
            patches.replace(pf.field.full_span, rebuilt);
            changes.push(SyncPreviewItem {
                field_index: pf.field.index,
                citation_id,
                before: pf.field.display_text.clone(),
                after: new_label,
            });
        }
    }

    let fields_updated = changes.len();
    let updated_doc_xml = if patches.is_empty() {
        doc_xml.to_string()
    } else {
        patches.apply(doc_xml)?
    };

    Ok((
        updated_doc_xml,
        SyncPreviewReport {
            style: style_mode,
            fields_scanned,
            fields_updated,
            unique_references,
            changes,
        },
    ))
}

fn bib_entry_to_citation_item(entry: &BibEntry, fallback_id: usize) -> Value {
    let item_id = entry
        .csl_json
        .get("id")
        .cloned()
        .unwrap_or_else(|| json!(fallback_id));
    let mut item_data = entry.csl_json.clone();
    if let Some(obj) = item_data.as_object_mut() {
        obj.entry("id".to_string()).or_insert_with(|| item_id.clone());
    }
    json!({
        "id": item_id,
        "uris": [entry.uri],
        "itemData": item_data,
    })
}

fn citation_item_matches_any_key(item: &Value, keys: &[String]) -> bool {
    if let Some(uris) = item.get("uris").and_then(|v| v.as_array()) {
        for uri in uris {
            if let Some(u) = uri.as_str() {
                let tail = u.rsplit('/').next().unwrap_or("");
                if keys.iter().any(|k| k == u || (!tail.is_empty() && k == tail)) {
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
        if !id_str.is_empty() && keys.iter().any(|k| k == &id_str) {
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

fn format_nature_numbers(nums: &BTreeSet<usize>) -> String {
    let ordered: Vec<usize> = nums.iter().copied().collect();
    if ordered.is_empty() {
        return String::new();
    }
    let mut parts = Vec::new();
    let mut i = 0usize;
    while i < ordered.len() {
        let start = ordered[i];
        let mut end = start;
        while i + 1 < ordered.len() && ordered[i + 1] == end + 1 {
            i += 1;
            end = ordered[i];
        }
        let span_len = end - start + 1;
        if span_len >= 3 {
            parts.push(format!("{start}\u{2013}{end}"));
        } else if span_len == 2 {
            parts.push(start.to_string());
            parts.push(end.to_string());
        } else {
            parts.push(start.to_string());
        }
        i += 1;
    }
    parts.join(",")
}

fn format_author_year_items(items: &[Value]) -> String {
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let author = extract_author_label(item);
        let year = extract_year_label(item);
        let base = format!("{author}, {year}");
        if let Some(loc) = item.get("locator").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
            let label = item
                .get("label")
                .and_then(|v| v.as_str())
                .unwrap_or("p.");
            entries.push(format!("{base}, {label} {}", loc.trim()));
        } else {
            entries.push(base);
        }
    }
    format!("({})", entries.join("; "))
}

fn extract_author_label(item: &Value) -> String {
    let data = item.get("itemData").unwrap_or(item);
    let authors = data
        .get("author")
        .or_else(|| data.get("editor"))
        .and_then(|v| v.as_array());
    let Some(arr) = authors else {
        return data
            .get("container-title-short")
            .or_else(|| data.get("container-title"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Unknown")
            .to_string();
    };

    let names: Vec<String> = arr
        .iter()
        .filter_map(|a| {
            a.get("family")
                .and_then(|v| v.as_str())
                .or_else(|| a.get("literal").and_then(|v| v.as_str()))
                .or_else(|| a.get("name").and_then(|v| v.as_str()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .collect();

    match names.len() {
        0 => "Unknown".to_string(),
        1 => names[0].clone(),
        2 => format!("{} & {}", names[0], names[1]),
        _ => format!("{} et al.", names[0]),
    }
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

fn update_payload_properties(payload: &mut Value, display_text: &str, superscript: bool) {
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

fn build_field_xml_from_payload(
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

fn extract_field_run_style(field_xml: &str) -> RunStyle {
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
}
