use std::collections::{HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use wordx_span::{ByteSpan, DocumentIndex, PatchSet, escape_xml_text, verify_well_formed_xml};

use crate::CiteError;
use crate::detect::{CitationKind, classify_instr, extract_zotero_json_slice};
use crate::validate::validate_citations;
use crate::zotero_db::{normalize_doi_value, parse_zotero_extra};

/// Fields merged from input CSL-JSON items into embedded `citationItems[i].itemData`.
const SYNCABLE_ITEMDATA_FIELDS: &[&str] = &[
    "language",
    "author",
    "title",
    "container-title",
    "issued",
    "volume",
    "issue",
    "page",
    "DOI",
    "note",
    "type",
];

/// Options controlling [`sync_zotero_itemdata_in_parts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncItemDataOptions {
    /// Return staged XML parts even when `dry_run` is `true` so `--dry-run --diff` previews work
    /// (gating disk writes upstream).
    #[serde(default)]
    pub dry_run: bool,
    /// Rewrite live Zotero DB URIs (`users/<uid>/items/<KEY>` or `groups/<gid>/items/<KEY>`)
    /// on synced citation items (or all items when `csl_json_items` is empty) to
    /// `http://zotero.org/users/local/0/items/<KEY>` so Zotero Refresh uses embedded `itemData`.
    #[serde(default)]
    pub detach_stale_uris: bool,
    /// Specific item IDs, keys, or full URIs whose live Zotero DB URIs should be detached
    /// to `http://zotero.org/users/local/0/items/<KEY>`.
    #[serde(default)]
    pub detach_uris: Vec<String>,
}

/// Per-citation-item update summary emitted in [`SyncItemDataReport::results`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncItemDataEntryResult {
    pub part: String,
    pub field_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub para_idx: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citation_id: Option<String>,
    pub item_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_by: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields_changed: Vec<String>,
    #[serde(default)]
    pub uri_detached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_uri: Option<String>,
}

/// Summary report returned by [`sync_zotero_itemdata_in_parts`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncItemDataReport {
    pub fields_scanned: usize,
    pub fields_updated: usize,
    pub items_updated: usize,
    pub uris_detached: usize,
    pub dry_run: bool,
    pub results: Vec<SyncItemDataEntryResult>,
}

fn strip_zotero_host_prefix(uri: &str) -> Option<&str> {
    let trimmed = uri.trim();
    let after_scheme = if trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
    {
        &trimmed[7..]
    } else if trimmed
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        &trimmed[8..]
    } else {
        return None;
    };

    if after_scheme
        .get(..11)
        .is_some_and(|p| p.eq_ignore_ascii_case("zotero.org/"))
    {
        Some(&after_scheme[11..])
    } else if after_scheme
        .get(..15)
        .is_some_and(|p| p.eq_ignore_ascii_case("www.zotero.org/"))
    {
        Some(&after_scheme[15..])
    } else {
        None
    }
}

/// Rewrites a live Zotero item URI (`http(s)://zotero.org/users/<uid>/items/<KEY>`,
/// `groups/<gid>/items/<KEY>`, or non-zero `users/local/<localKey>/items/<KEY>`) to
/// `http://zotero.org/users/local/0/items/<KEY>`. Returns `None` if already detached
/// (`users/local/0/items/<KEY>`) or not a live Zotero URI.
pub(crate) fn rewrite_live_zotero_uri_to_local(uri: &str) -> Option<String> {
    let path = strip_zotero_host_prefix(uri)?;
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    match segs.as_slice() {
        ["users", uid, "items", key]
            if !uid.is_empty() && !uid.eq_ignore_ascii_case("local") && !key.is_empty() =>
        {
            Some(format!("http://zotero.org/users/local/0/items/{key}"))
        }
        ["users", local_kw, local_id, "items", key]
            if local_kw.eq_ignore_ascii_case("local")
                && !local_id.is_empty()
                && *local_id != "0"
                && !key.is_empty() =>
        {
            Some(format!("http://zotero.org/users/local/0/items/{key}"))
        }
        ["groups", gid, "items", key] if !gid.is_empty() && !key.is_empty() => {
            Some(format!("http://zotero.org/users/local/0/items/{key}"))
        }
        _ => None,
    }
}

/// Returns `true` when `uri` binds to a live Zotero user/group library rather than
/// the detached `users/local/0/items/<KEY>` namespace.
pub(crate) fn is_live_zotero_uri(uri: &str) -> bool {
    rewrite_live_zotero_uri_to_local(uri).is_some()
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

fn normalize_title_for_match(raw: &str) -> String {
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

fn value_as_trimmed_id_string(val: &Value) -> Option<String> {
    match val {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

struct CslLookup<'a> {
    items: &'a [Value],
    by_id: HashMap<String, usize>,
    by_key: HashMap<String, usize>,
    by_doi: HashMap<String, usize>,
    by_title: HashMap<String, usize>,
}

impl<'a> CslLookup<'a> {
    fn build(items: &'a [Value]) -> Self {
        let mut by_id = HashMap::with_capacity(items.len());
        let mut by_key = HashMap::with_capacity(items.len());
        let mut by_doi = HashMap::with_capacity(items.len());
        let mut by_title = HashMap::with_capacity(items.len());

        for (idx, item) in items.iter().enumerate() {
            if let Some(id_str) = item.get("id").and_then(value_as_trimmed_id_string) {
                by_id.entry(id_str.clone()).or_insert(idx);
                if let Some(tail) = extract_item_key_from_uri(&id_str)
                    && tail != id_str
                {
                    by_key.entry(tail.to_string()).or_insert(idx);
                }
                if item.get("id").is_some_and(|v| v.is_string()) {
                    by_key.entry(id_str).or_insert(idx);
                }
            }

            for key_field in ["key", "citation-key", "uri"] {
                if let Some(s) = item
                    .get(key_field)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    by_key.entry(s.to_string()).or_insert(idx);
                    if let Some(tail) = extract_item_key_from_uri(s)
                        && tail != s
                    {
                        by_key.entry(tail.to_string()).or_insert(idx);
                    }
                }
            }
            if let Some(uris) = item.get("uris").and_then(|v| v.as_array()) {
                for u in uris
                    .iter()
                    .filter_map(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    by_key.entry(u.to_string()).or_insert(idx);
                    if let Some(tail) = extract_item_key_from_uri(u) {
                        by_key.entry(tail.to_string()).or_insert(idx);
                    }
                }
            }

            if let Some(raw_doi) = item
                .get("DOI")
                .or_else(|| item.get("doi"))
                .and_then(|v| v.as_str())
            {
                let norm = normalize_doi_value(raw_doi);
                if !norm.is_empty() {
                    by_doi.entry(norm).or_insert(idx);
                }
            }

            for extra_field in ["note", "extra"] {
                if let Some(raw_extra) = item.get(extra_field).and_then(|v| v.as_str()) {
                    let meta = parse_zotero_extra(raw_extra);
                    if let Some(ck) = meta.citation_key {
                        by_key.entry(ck).or_insert(idx);
                    }
                    if let Some(d) = meta.doi {
                        let norm = normalize_doi_value(&d);
                        if !norm.is_empty() {
                            by_doi.entry(norm).or_insert(idx);
                        }
                    }
                }
            }

            if let Some(raw_title) = item.get("title").and_then(|v| v.as_str()) {
                let norm = normalize_title_for_match(raw_title);
                if !norm.is_empty() {
                    by_title.entry(norm).or_insert(idx);
                }
            }
        }

        Self {
            items,
            by_id,
            by_key,
            by_doi,
            by_title,
        }
    }

    fn find_match(&self, citation_item: &Value) -> Option<(&'a Value, &'static str)> {
        let item_data = citation_item.get("itemData");

        // 1. Match by id
        if let Some(id_str) = citation_item.get("id").and_then(value_as_trimmed_id_string)
            && let Some(&idx) = self.by_id.get(&id_str)
        {
            return Some((&self.items[idx], "id"));
        }
        if let Some(id_str) = item_data
            .and_then(|d| d.get("id"))
            .and_then(value_as_trimmed_id_string)
            && let Some(&idx) = self.by_id.get(&id_str)
        {
            return Some((&self.items[idx], "id"));
        }

        // 2. Match by key (uris, uri, id, itemData.key, itemData.citation-key)
        if let Some(uris) = citation_item.get("uris").and_then(|v| v.as_array()) {
            for u in uris
                .iter()
                .filter_map(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if let Some(&idx) = self.by_key.get(u).or_else(|| self.by_id.get(u)) {
                    return Some((&self.items[idx], "key"));
                }
                if let Some(k) = extract_item_key_from_uri(u)
                    && let Some(&idx) = self.by_key.get(k).or_else(|| self.by_id.get(k))
                {
                    return Some((&self.items[idx], "key"));
                }
            }
        }
        if let Some(u) = citation_item
            .get("uri")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(&idx) = self.by_key.get(u).or_else(|| self.by_id.get(u)) {
                return Some((&self.items[idx], "key"));
            }
            if let Some(k) = extract_item_key_from_uri(u)
                && let Some(&idx) = self.by_key.get(k).or_else(|| self.by_id.get(k))
            {
                return Some((&self.items[idx], "key"));
            }
        }
        if let Some(id_str) = citation_item.get("id").and_then(value_as_trimmed_id_string) {
            if let Some(&idx) = self.by_key.get(&id_str) {
                return Some((&self.items[idx], "key"));
            }
            if let Some(k) = extract_item_key_from_uri(&id_str)
                && let Some(&idx) = self.by_key.get(k).or_else(|| self.by_id.get(k))
            {
                return Some((&self.items[idx], "key"));
            }
        }
        if let Some(d) = item_data {
            for kf in ["key", "citation-key"] {
                if let Some(k) = d
                    .get(kf)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && let Some(&idx) = self.by_key.get(k).or_else(|| self.by_id.get(k))
                {
                    return Some((&self.items[idx], "key"));
                }
            }
        }

        // 3. Match by DOI
        if let Some(raw_doi) = item_data
            .and_then(|d| d.get("DOI").or_else(|| d.get("doi")))
            .and_then(|v| v.as_str())
        {
            let norm = normalize_doi_value(raw_doi);
            if !norm.is_empty()
                && let Some(&idx) = self.by_doi.get(&norm)
            {
                return Some((&self.items[idx], "DOI"));
            }
        }

        // 4. Match by normalized title
        if let Some(raw_title) = item_data
            .and_then(|d| d.get("title"))
            .and_then(|v| v.as_str())
        {
            let norm = normalize_title_for_match(raw_title);
            if !norm.is_empty()
                && let Some(&idx) = self.by_title.get(&norm)
            {
                return Some((&self.items[idx], "title"));
            }
        }

        None
    }
}

fn is_provided_value(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Bool(_) | Value::Number(_) => true,
    }
}

fn merge_csl_fields_into_item_data(citation_item: &mut Value, src: &Value) -> Vec<String> {
    let mut changed = Vec::new();
    let Some(ci_obj) = citation_item.as_object_mut() else {
        return changed;
    };

    let mut pending: Vec<(&'static str, Value)> = Vec::new();
    for &field in SYNCABLE_ITEMDATA_FIELDS {
        let candidate = if field == "DOI" {
            src.get("DOI").or_else(|| src.get("doi"))
        } else {
            src.get(field)
        };
        let Some(new_val) = candidate.filter(|v| is_provided_value(v)) else {
            continue;
        };
        let cur_val = ci_obj.get("itemData").and_then(|d| d.get(field));
        if cur_val != Some(new_val) {
            pending.push((field, new_val.clone()));
        }
    }

    if pending.is_empty() {
        return changed;
    }

    let item_data = ci_obj
        .entry("itemData".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    if !item_data.is_object() {
        *item_data = Value::Object(Map::new());
    }
    if let Some(data_obj) = item_data.as_object_mut() {
        for (field, new_val) in pending {
            data_obj.insert(field.to_string(), new_val);
            changed.push(field.to_string());
        }
    }

    changed
}

fn item_matches_detach_targets(citation_item: &Value, targets: &HashSet<&str>) -> bool {
    if targets.is_empty() {
        return false;
    }
    if let Some(uris) = citation_item.get("uris").and_then(|v| v.as_array()) {
        for u in uris.iter().filter_map(|v| v.as_str()).map(str::trim) {
            if targets.contains(u) {
                return true;
            }
            if let Some(k) = extract_item_key_from_uri(u)
                && targets.contains(k)
            {
                return true;
            }
        }
    }
    if let Some(u) = citation_item
        .get("uri")
        .and_then(|v| v.as_str())
        .map(str::trim)
    {
        if targets.contains(u) {
            return true;
        }
        if let Some(k) = extract_item_key_from_uri(u)
            && targets.contains(k)
        {
            return true;
        }
    }
    if let Some(id_str) = citation_item.get("id").and_then(value_as_trimmed_id_string) {
        if targets.contains(id_str.as_str()) {
            return true;
        }
        if let Some(k) = extract_item_key_from_uri(&id_str)
            && targets.contains(k)
        {
            return true;
        }
    }
    if let Some(d) = citation_item.get("itemData") {
        if let Some(id_str) = d.get("id").and_then(value_as_trimmed_id_string)
            && targets.contains(id_str.as_str())
        {
            return true;
        }
        for kf in ["key", "citation-key"] {
            if let Some(k) = d.get(kf).and_then(|v| v.as_str()).map(str::trim)
                && targets.contains(k)
            {
                return true;
            }
        }
    }
    false
}

fn detach_citation_item_uris(citation_item: &mut Value) -> Option<(String, String)> {
    let obj = citation_item.as_object_mut()?;
    let mut first_old: Option<String> = None;
    let mut first_new: Option<String> = None;
    let mut outer_id_rewritten = false;
    let mut inner_id_rewritten = false;

    if let Some(uris_val) = obj.get_mut("uris")
        && let Some(arr) = uris_val.as_array_mut()
    {
        let mut new_arr: Vec<Value> = Vec::with_capacity(arr.len());
        let mut seen: HashSet<String> = HashSet::new();
        let mut changed = false;
        for entry in arr.iter() {
            if let Some(u) = entry.as_str() {
                if let Some(detached) = rewrite_live_zotero_uri_to_local(u) {
                    if first_old.is_none() {
                        first_old = Some(u.trim().to_string());
                        first_new = Some(detached.clone());
                    }
                    changed = true;
                    if seen.insert(detached.clone()) {
                        new_arr.push(Value::String(detached));
                    }
                    continue;
                }
                if seen.insert(u.to_string()) {
                    new_arr.push(entry.clone());
                }
            } else {
                new_arr.push(entry.clone());
            }
        }
        if changed {
            *arr = new_arr;
        }
    }

    if let Some(uri_val) = obj.get_mut("uri")
        && let Some(u) = uri_val.as_str()
        && let Some(detached) = rewrite_live_zotero_uri_to_local(u)
    {
        if first_old.is_none() {
            first_old = Some(u.trim().to_string());
            first_new = Some(detached.clone());
        }
        *uri_val = Value::String(detached);
    }

    if let Some(id_val) = obj.get_mut("id")
        && let Some(s) = id_val.as_str()
        && let Some(detached) = rewrite_live_zotero_uri_to_local(s)
    {
        if first_old.is_none() {
            first_old = Some(s.trim().to_string());
            first_new = Some(detached.clone());
        }
        *id_val = Value::String(detached);
        outer_id_rewritten = true;
    }

    if let Some(item_data) = obj.get_mut("itemData").and_then(|v| v.as_object_mut())
        && let Some(id_val) = item_data.get_mut("id")
        && let Some(s) = id_val.as_str()
        && let Some(detached) = rewrite_live_zotero_uri_to_local(s)
    {
        if first_old.is_none() {
            first_old = Some(s.trim().to_string());
            first_new = Some(detached.clone());
        }
        *id_val = Value::String(detached);
        inner_id_rewritten = true;
    }

    let (Some(old_u), Some(new_u)) = (first_old, first_new) else {
        return None;
    };

    // Keep citationItems[i].id and itemData.id consistent when detaching.
    if outer_id_rewritten && !inner_id_rewritten {
        if let Some(outer_id) = obj.get("id").cloned()
            && let Some(item_data) = obj.get_mut("itemData").and_then(|v| v.as_object_mut())
        {
            item_data.insert("id".to_string(), outer_id);
        }
    } else if inner_id_rewritten && !outer_id_rewritten {
        if let Some(inner_id) = obj
            .get("itemData")
            .and_then(|d| d.as_object())
            .and_then(|d| d.get("id"))
            .cloned()
        {
            obj.insert("id".to_string(), inner_id);
        }
    } else {
        let outer_id = obj.get("id").cloned();
        let inner_id = obj
            .get("itemData")
            .and_then(|d| d.as_object())
            .and_then(|d| d.get("id"))
            .cloned();
        match (outer_id, inner_id) {
            (None, Some(id_v)) => {
                obj.insert("id".to_string(), id_v);
            }
            (Some(id_v), None) => {
                if let Some(item_data) = obj.get_mut("itemData").and_then(|v| v.as_object_mut()) {
                    item_data.insert("id".to_string(), id_v);
                }
            }
            (None, None) => {
                let fallback_id = Value::String(new_u.clone());
                obj.insert("id".to_string(), fallback_id.clone());
                if let Some(item_data) = obj.get_mut("itemData").and_then(|v| v.as_object_mut()) {
                    item_data.insert("id".to_string(), fallback_id);
                }
            }
            (Some(_), Some(_)) => {}
        }
    }

    Some((old_u, new_u))
}

fn strip_rpr_change(rpr_xml: &str) -> String {
    if !rpr_xml.contains("rPrChange") {
        return rpr_xml.to_string();
    }
    let mut reader = Reader::from_str(rpr_xml);
    reader.config_mut().trim_text(false);
    let mut rpr_change_depth = 0usize;
    let mut change_start = 0usize;
    let mut delete_spans: Vec<ByteSpan> = Vec::new();
    let mut has_other_child = false;

    loop {
        let ev_start = reader.buffer_position() as usize;
        let ev = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(e) => e,
        };
        let ev_end = reader.buffer_position() as usize;
        match ev {
            Event::Start(ref e) if e.name().as_ref() == "w:rPrChange" => {
                if rpr_change_depth == 0 {
                    change_start = ev_start;
                }
                rpr_change_depth += 1;
            }
            Event::Empty(ref e) if e.name().as_ref() == "w:rPrChange" => {
                if rpr_change_depth == 0 {
                    delete_spans.push(ByteSpan {
                        start: ev_start,
                        end: ev_end,
                    });
                }
            }
            Event::End(ref e) if e.name().as_ref() == "w:rPrChange" => {
                if rpr_change_depth > 0 {
                    rpr_change_depth -= 1;
                    if rpr_change_depth == 0 {
                        delete_spans.push(ByteSpan {
                            start: change_start,
                            end: ev_end,
                        });
                    }
                }
            }
            Event::Start(ref e) | Event::Empty(ref e)
                if rpr_change_depth == 0 && e.name().as_ref() != "w:rPr" =>
            {
                has_other_child = true;
            }
            _ => {}
        }
    }

    if !has_other_child {
        return String::new();
    }
    if delete_spans.is_empty() {
        return rpr_xml.to_string();
    }
    let mut out = String::with_capacity(rpr_xml.len());
    let mut cursor = 0usize;
    for sp in delete_spans {
        if sp.start >= cursor && sp.end <= rpr_xml.len() {
            out.push_str(&rpr_xml[cursor..sp.start]);
            cursor = sp.end;
        }
    }
    out.push_str(&rpr_xml[cursor..]);
    out
}

fn build_chunked_zotero_instr_runs(full_instr: &str, rpr_xml: &str) -> String {
    let chars: Vec<char> = full_instr.chars().collect();
    let chunks: Vec<&[char]> = chars.chunks(512).collect();
    let tail_rpr = if chunks.len() > 1 {
        strip_rpr_change(rpr_xml)
    } else {
        String::new()
    };
    let mut out = String::with_capacity(full_instr.len() + 128);
    for (idx, chunk) in chunks.iter().enumerate() {
        let s: String = chunk.iter().collect();
        let escaped = escape_xml_text(&s);
        let space_attr = if s.starts_with(' ') || s.ends_with(' ') {
            r#" xml:space="preserve""#
        } else {
            ""
        };
        out.push_str("<w:r>");
        out.push_str(if idx == 0 { rpr_xml } else { &tail_rpr });
        out.push_str("<w:instrText");
        out.push_str(space_attr);
        out.push('>');
        out.push_str(&escaped);
        out.push_str("</w:instrText></w:r>");
    }
    out
}

fn fld_char_type_attr(e: &quick_xml::events::BytesStart<'_>) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == "w:fldCharType" {
            return Some(
                attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                    .map(|c| c.into_owned())
                    .unwrap_or_else(|_| attr.value.to_string()),
            );
        }
    }
    None
}

/// Scans `[region.start..region.end)` for pure `<w:r>` runs carrying `<w:instrText>`
/// (outside `<w:del>`, `<w:moveFrom>`, `<mc:Fallback>`, `<w:txbxContent>`, and nested fields),
/// returning each run's absolute `ByteSpan` and optional raw `<w:rPr>...</w:rPr>` XML slice.
/// Any interleaved comment anchors, bookmarks, or non-instr runs remain untouched outside these spans.
fn collect_instr_run_spans<'a>(
    xml: &'a str,
    region: ByteSpan,
) -> Result<Vec<(ByteSpan, Option<&'a str>)>, CiteError> {
    let slice = region.slice(xml);
    let mut reader = Reader::from_str(slice);
    reader.config_mut().trim_text(false);

    let mut runs = Vec::new();
    let mut fallback_depth = 0usize;
    let mut del_depth = 0usize;
    let mut txbx_depth = 0usize;
    let mut nested_simple_depth = 0usize;
    let mut nested_fld_depth = 0usize;

    let mut run_depth = 0usize;
    let mut run_start = 0usize;
    let mut run_has_instr = false;
    let mut run_has_non_instr_content = false;
    let mut rpr_depth = 0usize;
    let mut rpr_start = 0usize;
    let mut run_rpr: Option<&'a str> = None;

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
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth += 1;
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qname == "w:txbxContent" {
                    txbx_depth += 1;
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                if matches!(qname, "w:del" | "w:moveFrom") {
                    del_depth += 1;
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }
                if qname == "w:fldSimple" {
                    if run_depth == 1 && rpr_depth == 0 {
                        run_has_non_instr_content = true;
                    }
                    nested_simple_depth += 1;
                    continue;
                }
                if nested_simple_depth > 0 {
                    continue;
                }
                match qname {
                    "w:r" if nested_fld_depth == 0 => {
                        if run_depth == 0 {
                            run_depth = 1;
                            run_start = ev_start;
                            run_has_instr = false;
                            run_has_non_instr_content = false;
                            rpr_depth = 0;
                            run_rpr = None;
                        } else {
                            run_depth += 1;
                            if rpr_depth == 0 {
                                run_has_non_instr_content = true;
                            }
                        }
                    }
                    "w:rPr" if run_depth == 1 => {
                        if rpr_depth == 0 {
                            rpr_start = ev_start;
                        }
                        rpr_depth += 1;
                    }
                    "w:instrText" if run_depth == 1 && rpr_depth == 0 && nested_fld_depth == 0 => {
                        run_has_instr = true;
                    }
                    "w:fldChar" if rpr_depth == 0 => {
                        if run_depth == 1 {
                            run_has_non_instr_content = true;
                        }
                        match fld_char_type_attr(e).as_deref() {
                            Some("begin") => nested_fld_depth += 1,
                            Some("end") => nested_fld_depth = nested_fld_depth.saturating_sub(1),
                            _ => {}
                        }
                    }
                    _ if run_depth == 1 && rpr_depth == 0 => {
                        run_has_non_instr_content = true;
                    }
                    _ => {}
                }
            }
            Event::Empty(ref e) => {
                if fallback_depth > 0 || txbx_depth > 0 || del_depth > 0 || nested_simple_depth > 0
                {
                    continue;
                }
                match e.name().as_ref() {
                    "w:rPr" if run_depth == 1 && rpr_depth == 0 => {
                        run_rpr = Some(&slice[ev_start..ev_end]);
                    }
                    "w:instrText" if run_depth == 1 && rpr_depth == 0 && nested_fld_depth == 0 => {
                        run_has_instr = true;
                    }
                    "w:fldChar" if rpr_depth == 0 => {
                        if run_depth == 1 {
                            run_has_non_instr_content = true;
                        }
                        match fld_char_type_attr(e).as_deref() {
                            Some("begin") => nested_fld_depth += 1,
                            Some("end") => nested_fld_depth = nested_fld_depth.saturating_sub(1),
                            _ => {}
                        }
                    }
                    _ if run_depth == 1 && rpr_depth == 0 => {
                        run_has_non_instr_content = true;
                    }
                    _ => {}
                }
            }
            Event::End(ref e) => {
                let qn = e.name();
                let qname = qn.as_ref();
                if qname == "mc:Fallback" {
                    fallback_depth = fallback_depth.saturating_sub(1);
                    continue;
                }
                if fallback_depth > 0 {
                    continue;
                }
                if qname == "w:txbxContent" {
                    txbx_depth = txbx_depth.saturating_sub(1);
                    continue;
                }
                if txbx_depth > 0 {
                    continue;
                }
                if matches!(qname, "w:del" | "w:moveFrom") {
                    del_depth = del_depth.saturating_sub(1);
                    continue;
                }
                if del_depth > 0 {
                    continue;
                }
                if qname == "w:fldSimple" {
                    nested_simple_depth = nested_simple_depth.saturating_sub(1);
                    continue;
                }
                if nested_simple_depth > 0 {
                    continue;
                }
                match qname {
                    "w:rPr" if run_depth == 1 && rpr_depth > 0 => {
                        rpr_depth -= 1;
                        if rpr_depth == 0 {
                            run_rpr = Some(&slice[rpr_start..ev_end]);
                        }
                    }
                    "w:r" if run_depth > 0 => {
                        if run_depth == 1 {
                            if run_has_instr && !run_has_non_instr_content && nested_fld_depth == 0
                            {
                                runs.push((
                                    ByteSpan {
                                        start: region.start + run_start,
                                        end: region.start + ev_end,
                                    },
                                    run_rpr,
                                ));
                            }
                            run_depth = 0;
                            rpr_depth = 0;
                        } else {
                            run_depth -= 1;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Ok(runs)
}

/// Surgically updates embedded `citationItems[i].itemData` (and optionally detaches live
/// Zotero user/group URIs to `http://zotero.org/users/local/0/items/<KEY>`) across all
/// `ADDIN ZOTERO_ITEM` fields in `parts` using [`PatchSet`].
///
/// Leaves `citationID`, `properties`, display runs, comment anchors, and the `<w:document>`
/// root tag completely untouched, and is strictly idempotent (zero patches when no fields change).
pub fn sync_zotero_itemdata_in_parts(
    parts: &[(&str, &str)],
    csl_json_items: &[Value],
    opts: &SyncItemDataOptions,
) -> Result<(Vec<(String, String)>, SyncItemDataReport), CiteError> {
    let lookup = CslLookup::build(csl_json_items);
    let detach_targets: HashSet<&str> = opts
        .detach_uris
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();

    let mut report = SyncItemDataReport {
        dry_run: opts.dry_run,
        ..Default::default()
    };
    let mut updated_parts = Vec::new();

    for &(part_name, xml) in parts {
        let index = DocumentIndex::parse(xml)?;
        let mut patches = PatchSet::new();

        for field in &index.fields {
            if classify_instr(&field.instr_text) != CitationKind::ZoteroItem {
                continue;
            }
            report.fields_scanned += 1;
            if !field.balanced {
                continue;
            }
            let Some(json_slice) = extract_zotero_json_slice(&field.instr_text) else {
                continue;
            };
            let Ok(mut payload) = serde_json::from_str::<Value>(json_slice) else {
                continue;
            };
            let citation_id = payload
                .get("citationID")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            let Some(items_arr) = payload
                .get_mut("citationItems")
                .and_then(|v| v.as_array_mut())
            else {
                continue;
            };

            let mut field_changed = false;
            let mut field_items_updated = 0usize;
            let mut field_uris_detached = 0usize;
            let mut field_results = Vec::new();

            for (item_index, item) in items_arr.iter_mut().enumerate() {
                let matched = lookup.find_match(item);
                let matched_by = matched.map(|(_, how)| how.to_string());
                let fields_changed = if let Some((csl_src, _)) = matched {
                    merge_csl_fields_into_item_data(item, csl_src)
                } else {
                    Vec::new()
                };

                let should_detach = (opts.detach_stale_uris
                    && (matched.is_some() || csl_json_items.is_empty()))
                    || item_matches_detach_targets(item, &detach_targets);

                let detached_pair = if should_detach {
                    detach_citation_item_uris(item)
                } else {
                    None
                };
                let uri_detached = detached_pair.is_some();

                if !fields_changed.is_empty() || uri_detached {
                    field_changed = true;
                    field_items_updated += 1;
                    if uri_detached {
                        field_uris_detached += 1;
                    }
                    let (old_uri, new_uri) = match detached_pair {
                        Some((o, n)) => (Some(o), Some(n)),
                        None => (None, None),
                    };
                    field_results.push(SyncItemDataEntryResult {
                        part: part_name.to_string(),
                        field_index: field.index,
                        para_idx: field.para_idx,
                        citation_id: citation_id.clone(),
                        item_index,
                        matched_by,
                        fields_changed,
                        uri_detached,
                        old_uri,
                        new_uri,
                    });
                }
            }

            if !field_changed {
                continue;
            }

            let Some(instr_region_end) = field
                .separate_run_span
                .map(|s| s.start)
                .or_else(|| field.end_run_span.map(|e| e.start))
            else {
                continue;
            };
            if field.begin_run_span.end > instr_region_end || instr_region_end > xml.len() {
                continue;
            }
            let instr_region = ByteSpan {
                start: field.begin_run_span.end,
                end: instr_region_end,
            };
            let instr_runs = collect_instr_run_spans(xml, instr_region)?;
            if instr_runs.is_empty() {
                continue;
            }

            report.fields_updated += 1;
            report.items_updated += field_items_updated;
            report.uris_detached += field_uris_detached;
            report.results.extend(field_results);

            let json_out = serde_json::to_string(&payload)?;
            let full_instr = format!(" ADDIN ZOTERO_ITEM CSL_CITATION {json_out} ");
            let first_rpr = instr_runs.iter().find_map(|(_, rpr)| *rpr).unwrap_or("");
            let rebuilt_instr = build_chunked_zotero_instr_runs(&full_instr, first_rpr);
            patches.replace(instr_runs[0].0, rebuilt_instr);
            for &(span, _) in &instr_runs[1..] {
                patches.delete(span);
            }
        }

        if !patches.is_empty() {
            let updated_xml = patches.apply(xml)?;
            verify_well_formed_xml(&updated_xml)?;
            let updated_idx = DocumentIndex::parse(&updated_xml)?;
            let val = validate_citations(&updated_xml, &updated_idx);
            if !val.is_ok() {
                return Err(CiteError::BibParse(format!(
                    "post-sync itemData citation validation failed in {part_name}: {}",
                    val.errors[0].message
                )));
            }
            updated_parts.push((part_name.to_string(), updated_xml));
        }
    }

    Ok((updated_parts, report))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use crate::audit::{CitationAuditOptions, audit_citations_in_parts_with_options};
    use crate::backend::{BibEntry, ZoteroLiveBuilder};
    use crate::custom_props::ensure_zotero_prefs;

    fn make_entry(key: &str, uri: &str, title: &str, year: &str, id: i64) -> BibEntry {
        BibEntry {
            key: key.to_string(),
            uri: uri.to_string(),
            title: title.to_string(),
            first_author: "Zhang".to_string(),
            year: year.to_string(),
            csl_json: json!({
                "id": id,
                "type": "article-journal",
                "title": title,
                "author": [{ "family": "Zhang", "given": "San" }],
                "issued": { "date-parts": [[year.parse::<i64>().unwrap_or(2024)]] }
            }),
        }
    }

    fn wrap_doc(body: &str) -> String {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml" mc:Ignorable="w14"><w:body>{body}</w:body></w:document>"#
        )
    }

    #[test]
    fn syncs_itemdata_by_id_key_doi_title_preserves_anchors_root_display_and_is_idempotent() {
        let mut e_id = make_entry(
            "KEYID001",
            "http://zotero.org/users/123456/items/KEYID001",
            "First Synthetic Study",
            "2021",
            101,
        );
        e_id.csl_json["container-title"] = json!("Old Journal");

        let mut e_key = make_entry(
            "KEYLK002",
            "http://zotero.org/groups/998877/items/KEYLK002",
            "气候变化综合评估",
            "2022",
            102,
        );
        e_key.csl_json["author"] = json!([{ "family": "张", "given": "三" }]);

        let mut e_doi = make_entry(
            "KEYDO003",
            "http://zotero.org/users/123456/items/KEYDO003",
            "Ocean Fluxes",
            "2023",
            103,
        );
        e_doi.csl_json["DOI"] = json!("10.1000/test-doi-003");

        let e_title = make_entry(
            "KEYTT004",
            "http://zotero.org/users/123456/items/KEYTT004",
            "Atmospheric Wave Coupling.",
            "2020",
            104,
        );

        let f1 =
            ZoteroLiveBuilder::build_field_xml("cidSync1", &[e_id, e_key], "[1,2]", true).unwrap();
        let f2 = ZoteroLiveBuilder::build_field_xml("cidSync2", &[e_doi, e_title], "[3,4]", true)
            .unwrap();

        // Inject comment anchors inside the instruction area AND around the display run.
        let field_rpr = wordx_span::RunBuilder::from_style("", &wordx_span::RunStyle::default())
            .build_rpr_xml();
        let sep_marker = format!(r#"<w:r>{field_rpr}<w:fldChar w:fldCharType="separate"/></w:r>"#);
        let f1_with_comments = f1.replacen(
            &sep_marker,
            &format!(
                r#"<w:commentRangeStart w:id="7"/>{sep_marker}<w:commentRangeEnd w:id="7"/><w:r><w:commentReference w:id="7"/></w:r>"#
            ),
            1,
        );
        assert!(f1_with_comments.contains(r#"<w:commentRangeStart w:id="7"/>"#));

        let doc = wrap_doc(&format!(
            "<w:p><w:r><w:t>Body text</w:t></w:r>{f1_with_comments}<w:r><w:t xml:space=\"preserve\"> and</w:t></w:r>{f2}<w:r><w:t>.</w:t></w:r></w:p>"
        ));
        let orig_idx = DocumentIndex::parse(&doc).unwrap();
        let orig_root = orig_idx.root_open_tag_span.slice(&doc).to_string();

        let long_note = format!(
            "original-author: Zhao || Chunyan\noriginal-title: Comprehensive Climate Change Assessment {}\noriginal-container-title: Acta Physica Sinica",
            "Extended Subtitle ".repeat(25)
        );
        let csl_updates = vec![
            // 1. Match by numeric id
            json!({
                "id": 101,
                "language": "en",
                "container-title": "Journal of Synthetic Science",
                "volume": "42",
                "issue": "3",
                "page": "100-118",
                "type": "article-journal"
            }),
            // 2. Match by Zotero key (and triggers >512-char chunking)
            json!({
                "key": "KEYLK002",
                "language": "zh-CN",
                "author": [
                    { "family": "张", "given": "三" },
                    { "family": "李", "given": "四" }
                ],
                "note": long_note
            }),
            // 3. Match by DOI (case/prefix normalized)
            json!({
                "DOI": "https://doi.org/10.1000/TEST-DOI-003",
                "language": "en",
                "issued": { "date-parts": [[2024]] },
                "title": "Ocean Fluxes Revised"
            }),
            // 4. Match by normalized title
            json!({
                "title": "atmospheric  wave coupling",
                "language": "en",
                "DOI": "10.1000/title-matched-004"
            }),
        ];

        // Dry run returns staged XML parts for --diff preview while setting dry_run=true
        let dry_opts = SyncItemDataOptions {
            dry_run: true,
            detach_stale_uris: true,
            detach_uris: Vec::new(),
        };
        let (dry_parts, dry_rep) =
            sync_zotero_itemdata_in_parts(&[("word/document.xml", &doc)], &csl_updates, &dry_opts)
                .unwrap();
        assert_eq!(dry_parts.len(), 1);
        assert!(dry_rep.dry_run);
        assert_eq!(dry_rep.fields_scanned, 2);
        assert_eq!(dry_rep.fields_updated, 2);
        assert_eq!(dry_rep.items_updated, 4);
        assert_eq!(dry_rep.uris_detached, 4);

        // Live sync
        let live_opts = SyncItemDataOptions {
            dry_run: false,
            detach_stale_uris: true,
            detach_uris: Vec::new(),
        };
        let (updated_parts, rep) =
            sync_zotero_itemdata_in_parts(&[("word/document.xml", &doc)], &csl_updates, &live_opts)
                .unwrap();
        assert_eq!(updated_parts.len(), 1);
        assert!(!rep.dry_run);
        assert_eq!(rep.fields_updated, 2);
        assert_eq!(rep.items_updated, 4);
        assert_eq!(rep.uris_detached, 4);

        let matched_kinds: Vec<&str> = rep
            .results
            .iter()
            .filter_map(|r| r.matched_by.as_deref())
            .collect();
        assert_eq!(matched_kinds, vec!["id", "key", "DOI", "title"]);

        let updated_xml = &updated_parts[0].1;
        let idx = DocumentIndex::parse(updated_xml).unwrap();
        assert!(validate_citations(updated_xml, &idx).is_ok());

        // Root <w:document ...> preserved byte-for-byte
        assert_eq!(idx.root_open_tag_span.slice(updated_xml), orig_root);
        // Comment anchors preserved untouched
        assert!(updated_xml.contains(r#"<w:commentRangeStart w:id="7"/>"#));
        assert!(updated_xml.contains(r#"<w:commentRangeEnd w:id="7"/>"#));
        assert!(updated_xml.contains(r#"<w:commentReference w:id="7"/>"#));
        // Display runs preserved untouched
        assert_eq!(idx.fields[0].display_text, "[1,2]");
        assert_eq!(idx.fields[1].display_text, "[3,4]");

        // Verify 512-char chunking on field 0
        let mut instr_chunk_count = 0usize;
        let mut rest = idx.fields[0].full_span.slice(updated_xml);
        while let Some(pos) = rest.find("<w:instrText") {
            let gt = rest[pos..].find('>').unwrap() + pos + 1;
            let end = rest[gt..].find("</w:instrText>").unwrap() + gt;
            let raw_escaped = &rest[gt..end];
            // Unescaped content <= 512 chars
            let decoded = raw_escaped
                .replace("&quot;", "\"")
                .replace("&amp;", "&")
                .replace("&lt;", "<")
                .replace("&gt;", ">");
            assert!(decoded.chars().count() <= 512);
            instr_chunk_count += 1;
            rest = &rest[end + 14..];
        }
        assert!(instr_chunk_count >= 2);

        // Inspect updated JSON payloads: citationID & properties untouched, URIs detached, fields merged
        let p0: Value =
            serde_json::from_str(extract_zotero_json_slice(&idx.fields[0].instr_text).unwrap())
                .unwrap();
        assert_eq!(p0["citationID"], "cidSync1");
        assert_eq!(p0["properties"]["plainCitation"], "[1,2]");
        assert_eq!(
            p0["properties"]["formattedCitation"],
            r"\super [1,2]\nosupersub{}"
        );
        assert_eq!(
            p0["citationItems"][0]["uris"][0],
            "http://zotero.org/users/local/0/items/KEYID001"
        );
        assert_eq!(p0["citationItems"][0]["id"], 101);
        assert_eq!(p0["citationItems"][0]["itemData"]["id"], 101);
        assert_eq!(
            p0["citationItems"][0]["itemData"]["container-title"],
            "Journal of Synthetic Science"
        );
        assert_eq!(p0["citationItems"][0]["itemData"]["volume"], "42");
        assert_eq!(p0["citationItems"][0]["itemData"]["issue"], "3");
        assert_eq!(p0["citationItems"][0]["itemData"]["page"], "100-118");
        assert_eq!(
            p0["citationItems"][1]["uris"][0],
            "http://zotero.org/users/local/0/items/KEYLK002"
        );
        assert_eq!(p0["citationItems"][1]["itemData"]["language"], "zh-CN");
        assert_eq!(
            p0["citationItems"][1]["itemData"]["author"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        let p1: Value =
            serde_json::from_str(extract_zotero_json_slice(&idx.fields[1].instr_text).unwrap())
                .unwrap();
        assert_eq!(p1["citationID"], "cidSync2");
        assert_eq!(
            p1["citationItems"][0]["uris"][0],
            "http://zotero.org/users/local/0/items/KEYDO003"
        );
        assert_eq!(
            p1["citationItems"][0]["itemData"]["title"],
            "Ocean Fluxes Revised"
        );
        assert_eq!(
            p1["citationItems"][0]["itemData"]["issued"]["date-parts"][0][0],
            2024
        );
        assert_eq!(
            p1["citationItems"][1]["itemData"]["DOI"],
            "10.1000/title-matched-004"
        );

        // Second run MUST be strictly idempotent (zero patches)
        let (second_parts, rep2) = sync_zotero_itemdata_in_parts(
            &[("word/document.xml", updated_xml)],
            &csl_updates,
            &live_opts,
        )
        .unwrap();
        assert!(second_parts.is_empty());
        assert_eq!(rep2.fields_updated, 0);
        assert_eq!(rep2.items_updated, 0);
        assert_eq!(rep2.uris_detached, 0);
        assert!(rep2.results.is_empty());
    }

    #[test]
    fn selective_detach_uris_and_end_to_end_drift_resolution() {
        let mut embedded_entry = make_entry(
            "DRIFT001",
            "http://zotero.org/users/55555/items/DRIFT001",
            "区域气候变化研究",
            "2024",
            501,
        );
        embedded_entry.csl_json["language"] = json!("zh-CN");
        embedded_entry.csl_json["note"] = json!(
            "original-author: Zhao || Chunyan\noriginal-title: Regional Climate Change Study"
        );
        embedded_entry.csl_json["author"] = json!([
            { "family": "Zhao", "given": "Chunyan" },
            { "family": "Li", "given": "Si" }
        ]);

        let untouched_entry = make_entry(
            "KEEP0002",
            "http://zotero.org/users/55555/items/KEEP0002",
            "Stable Reference",
            "2023",
            502,
        );

        let f1 =
            ZoteroLiveBuilder::build_field_xml("cidD1", &[embedded_entry], "[1]", true).unwrap();
        let f2 =
            ZoteroLiveBuilder::build_field_xml("cidD2", &[untouched_entry.clone()], "[2]", true)
                .unwrap();
        let doc = wrap_doc(&format!("<w:p>{f1}{f2}</w:p>"));

        // Live DB entry lacks language & original-* and has ALL-CAPS author surname + different count
        let mut live_db_entry = make_entry(
            "DRIFT001",
            "http://zotero.org/users/55555/items/DRIFT001",
            "区域气候变化研究",
            "2024",
            501,
        );
        live_db_entry.csl_json["author"] = json!([{ "family": "ZHAO", "given": "Chunyan" }]);

        let (custom, _) = ensure_zotero_prefs(None, None, "sess_drift").unwrap();
        let lib = vec![live_db_entry, untouched_entry];

        // Audit with check_db_uri_drift=true detects ZOTERO_DB_URI_DRIFT on DRIFT001
        let pre_audit = audit_citations_in_parts_with_options(
            &[("word/document.xml", &doc)],
            Some(&custom),
            Some(&lib),
            None,
            CitationAuditOptions {
                check_db_uri_drift: true,
            },
        )
        .unwrap();
        let drift_hits: Vec<_> = pre_audit
            .findings
            .iter()
            .filter(|f| f.code == "ZOTERO_DB_URI_DRIFT")
            .collect();
        assert_eq!(drift_hits.len(), 1, "findings: {:?}", pre_audit.findings);
        assert_eq!(drift_hits[0].item_key.as_deref(), Some("DRIFT001"));

        // Selectively detach only DRIFT001 via detach_uris
        let (updated_parts, sync_rep) = sync_zotero_itemdata_in_parts(
            &[("word/document.xml", &doc)],
            &[],
            &SyncItemDataOptions {
                dry_run: false,
                detach_stale_uris: false,
                detach_uris: vec!["DRIFT001".to_string()],
            },
        )
        .unwrap();
        assert_eq!(sync_rep.fields_updated, 1);
        assert_eq!(sync_rep.uris_detached, 1);
        assert_eq!(
            sync_rep.results[0].new_uri.as_deref(),
            Some("http://zotero.org/users/local/0/items/DRIFT001")
        );

        let updated_xml = &updated_parts[0].1;
        // KEEP0002 must remain untouched on its live URI
        assert!(updated_xml.contains("http://zotero.org/users/55555/items/KEEP0002"));

        // Post-detach audit emits zero ZOTERO_DB_URI_DRIFT warnings
        let post_audit = audit_citations_in_parts_with_options(
            &[("word/document.xml", updated_xml)],
            Some(&custom),
            Some(&lib),
            None,
            CitationAuditOptions {
                check_db_uri_drift: true,
            },
        )
        .unwrap();
        assert!(
            !post_audit
                .findings
                .iter()
                .any(|f| f.code == "ZOTERO_DB_URI_DRIFT"),
            "unexpected drift after detach: {:?}",
            post_audit.findings
        );
    }

    #[test]
    fn detaches_live_uri_ids_consistently_and_preserves_non_zotero_urns() {
        let mut uri_id_entry = make_entry(
            "URIID09",
            "http://zotero.org/users/77777/items/URIID09",
            "Live URI ID Reference",
            "2024",
            9,
        );
        uri_id_entry.csl_json["id"] = json!("http://zotero.org/users/77777/items/URIID09");

        let urn_entry = make_entry(
            "BibKey10",
            "urn:wordx:bibtex:BibKey10",
            "BibTeX URN Reference",
            "2023",
            10,
        );

        let f1 = ZoteroLiveBuilder::build_field_xml(
            "cidUriId",
            &[uri_id_entry, urn_entry],
            "[1,2]",
            true,
        )
        .unwrap();
        let doc = wrap_doc(&format!("<w:p>{f1}</w:p>"));

        let (updated_parts, rep) = sync_zotero_itemdata_in_parts(
            &[("word/document.xml", &doc)],
            &[],
            &SyncItemDataOptions {
                dry_run: false,
                detach_stale_uris: true,
                detach_uris: Vec::new(),
            },
        )
        .unwrap();
        assert_eq!(rep.fields_updated, 1);
        assert_eq!(rep.items_updated, 1);
        assert_eq!(rep.uris_detached, 1);

        let updated_xml = &updated_parts[0].1;
        let idx = DocumentIndex::parse(updated_xml).unwrap();
        assert!(validate_citations(updated_xml, &idx).is_ok());
        let payload: Value =
            serde_json::from_str(extract_zotero_json_slice(&idx.fields[0].instr_text).unwrap())
                .unwrap();
        assert_eq!(
            payload["citationItems"][0]["uris"][0],
            "http://zotero.org/users/local/0/items/URIID09"
        );
        assert_eq!(
            payload["citationItems"][0]["id"],
            "http://zotero.org/users/local/0/items/URIID09"
        );
        assert_eq!(
            payload["citationItems"][0]["itemData"]["id"],
            "http://zotero.org/users/local/0/items/URIID09"
        );
        // Non-Zotero URN stays untouched
        assert_eq!(
            payload["citationItems"][1]["uris"][0],
            "urn:wordx:bibtex:BibKey10"
        );

        // Re-running is strictly idempotent
        let (again_parts, rep2) = sync_zotero_itemdata_in_parts(
            &[("word/document.xml", updated_xml)],
            &[],
            &SyncItemDataOptions {
                dry_run: false,
                detach_stale_uris: true,
                detach_uris: Vec::new(),
            },
        )
        .unwrap();
        assert!(again_parts.is_empty());
        assert_eq!(rep2.fields_updated, 0);
        assert_eq!(rep2.uris_detached, 0);
        assert_eq!(
            normalize_title_for_match("Rising CO<sub>2</sub> &amp; CH<sub>4</sub> (p &lt; 0.01)"),
            "rising co2 ch4 p 0 01"
        );
    }
}
