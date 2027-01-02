use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use wordx_span::DocumentIndex;

use crate::CiteError;
use crate::detect::{CitationKind, classify_instr, extract_zotero_json_slice};
use crate::endnote::{extract_4digit_year, parse_endnote_en_cite_field, strip_doi_prefix};

/// Output bibliography serialization format for `export_embedded_citations_in_parts`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BibExportFormat {
    Bibtex,
    Ris,
    CslJson,
}

/// Summary and formatted bibliography output produced by `export_embedded_citations_in_parts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportedBibReport {
    pub format: BibExportFormat,
    pub fields_scanned: usize,
    pub raw_entries_found: usize,
    pub unique_entries: usize,
    #[serde(default)]
    pub duplicates_collapsed: usize,
    pub zotero_entries: usize,
    pub endnote_entries: usize,
    pub keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub content: String,
}

/// Parses `"bib"|"bibtex"`, `"ris"`, or `"json"|"csl-json"|"csl_json"|"csljson"`.
pub fn parse_bib_export_format(raw: &str) -> Result<BibExportFormat, CiteError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bib" | "bibtex" => Ok(BibExportFormat::Bibtex),
        "ris" => Ok(BibExportFormat::Ris),
        "json" | "csl-json" | "csl_json" | "csljson" => Ok(BibExportFormat::CslJson),
        other => Err(CiteError::BibParse(format!(
            "unknown bibliography export format '{other}' (expected bib|ris|json)"
        ))),
    }
}

#[derive(Clone, Copy)]
enum EntrySource {
    Zotero,
    EndNote,
}

struct ExtractedEntry {
    source: EntrySource,
    csl: Map<String, Value>,
    source_uri: Option<String>,
    explicit_key: Option<String>,
    zotero_key: Option<String>,
}

struct MergedEntry {
    csl: Map<String, Value>,
    explicit_key: Option<String>,
    doi_norm: Option<String>,
    zotero_key: Option<String>,
    collapsed_zotero_keys: HashSet<String>,
}

enum DedupReason {
    Doi(String),
    Uri,
    TitleYear(String),
}

fn deduplicate_entries(
    extracted: Vec<ExtractedEntry>,
    warnings: &mut Vec<String>,
) -> (Vec<MergedEntry>, usize) {
    let mut merged: Vec<MergedEntry> = Vec::new();
    let mut by_doi: HashMap<String, usize> = HashMap::new();
    let mut by_uri: HashMap<String, usize> = HashMap::new();
    let mut by_ty: HashMap<String, usize> = HashMap::new();
    let mut duplicates_collapsed = 0usize;

    for entry in extracted {
        let doi_norm = extract_norm_doi(&entry.csl);
        let uri_norm = entry
            .source_uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let ty_norm = extract_norm_title_year(&entry.csl);

        let match_info = doi_norm
            .as_ref()
            .and_then(|d| {
                by_doi
                    .get(d)
                    .copied()
                    .map(|idx| (idx, DedupReason::Doi(d.clone())))
            })
            .or_else(|| {
                uri_norm
                    .as_ref()
                    .and_then(|u| by_uri.get(u).copied().map(|idx| (idx, DedupReason::Uri)))
            })
            .or_else(|| {
                ty_norm.as_ref().and_then(|ty| {
                    let idx = by_ty.get(ty).copied()?;
                    // Never merge two distinct non-empty DOIs even if title+year collide.
                    if let (Some(d_new), Some(d_old)) =
                        (doi_norm.as_deref(), merged[idx].doi_norm.as_deref())
                        && d_new != d_old
                    {
                        return None;
                    }
                    Some((idx, DedupReason::TitleYear(ty.clone())))
                })
            });

        if let Some((idx, reason)) = match_info {
            merge_csl_maps(&mut merged[idx].csl, &entry.csl);
            if merged[idx].explicit_key.is_none() {
                merged[idx].explicit_key = entry.explicit_key;
            }
            if merged[idx].doi_norm.is_none()
                && let Some(d) = doi_norm
            {
                by_doi.insert(d.clone(), idx);
                merged[idx].doi_norm = Some(d);
            }
            if let Some(u) = uri_norm {
                by_uri.entry(u).or_insert(idx);
            }
            if let Some(ty) = ty_norm {
                by_ty.entry(ty).or_insert(idx);
            }
            match (merged[idx].zotero_key.clone(), entry.zotero_key) {
                (None, Some(new_k)) => {
                    merged[idx].zotero_key = Some(new_k);
                }
                (Some(existing_k), Some(new_k)) if new_k != existing_k => {
                    let reason_desc = match reason {
                        DedupReason::Doi(d) => Some(format!("identical normalized DOI '{d}'")),
                        DedupReason::TitleYear(ty) => {
                            Some(format!("identical normalized title+year '{ty}'"))
                        }
                        DedupReason::Uri => None,
                    };
                    if let Some(desc) = reason_desc
                        && merged[idx].collapsed_zotero_keys.insert(new_k.clone())
                    {
                        duplicates_collapsed += 1;
                        warnings.push(format!(
                            "Collapsed duplicate Zotero item '{new_k}' into '{existing_k}' ({desc}); unique_entries reflects merged bibliography entries rather than distinct Zotero keys"
                        ));
                    }
                }
                _ => {}
            }
        } else {
            let idx = merged.len();
            if let Some(ref d) = doi_norm {
                by_doi.insert(d.clone(), idx);
            }
            if let Some(u) = uri_norm {
                by_uri.insert(u, idx);
            }
            if let Some(ty) = ty_norm {
                by_ty.insert(ty, idx);
            }
            merged.push(MergedEntry {
                csl: entry.csl,
                explicit_key: entry.explicit_key,
                doi_norm,
                zotero_key: entry.zotero_key,
                collapsed_zotero_keys: HashSet::new(),
            });
        }
    }

    (merged, duplicates_collapsed)
}

/// Scans multiple OOXML parts (`word/document.xml`, `word/footnotes.xml`, `word/endnotes.xml`)
/// in order, extracts embedded Zotero `itemData` and EndNote `<record>` payloads, deduplicates
/// identical references, and serializes them to `.bib`, `.ris`, or CSL-JSON.
pub fn export_embedded_citations_in_parts(
    parts: &[(&str, &str)],
    format: BibExportFormat,
) -> Result<ExportedBibReport, CiteError> {
    let mut fields_scanned = 0usize;
    let mut zotero_entries = 0usize;
    let mut endnote_entries = 0usize;
    let mut warnings = Vec::new();
    let mut extracted = Vec::new();

    for &(part_name, xml) in parts {
        let index = DocumentIndex::parse(xml)?;
        for field in index.fields {
            match classify_instr(&field.instr_text) {
                CitationKind::ZoteroItem => {
                    fields_scanned += 1;
                    extract_zotero_field(
                        part_name,
                        field.index,
                        &field.instr_text,
                        &mut extracted,
                        &mut warnings,
                    );
                }
                CitationKind::EndNoteCite => {
                    fields_scanned += 1;
                    extract_endnote_field(
                        part_name,
                        field.index,
                        &field.instr_text,
                        field.fld_data.as_deref(),
                        &mut extracted,
                        &mut warnings,
                    );
                }
                _ => {}
            }
        }
    }

    for entry in &extracted {
        match entry.source {
            EntrySource::Zotero => zotero_entries += 1,
            EntrySource::EndNote => endnote_entries += 1,
        }
    }
    let raw_entries_found = extracted.len();

    let (mut merged, duplicates_collapsed) = deduplicate_entries(extracted, &mut warnings);

    let mut used_keys: HashSet<String> = HashSet::new();
    let mut keys = Vec::with_capacity(merged.len());
    for entry in &mut merged {
        let key = assign_unique_key(&entry.csl, entry.explicit_key.as_deref(), &mut used_keys);
        keys.push(key);
    }

    let content = match format {
        BibExportFormat::Bibtex => serialize_bibtex(&merged, &keys),
        BibExportFormat::Ris => serialize_ris(&merged, &keys),
        BibExportFormat::CslJson => serialize_csl_json(&merged, &keys)?,
    };

    Ok(ExportedBibReport {
        format,
        fields_scanned,
        raw_entries_found,
        unique_entries: merged.len(),
        duplicates_collapsed,
        zotero_entries,
        endnote_entries,
        keys,
        warnings,
        content,
    })
}

fn extract_zotero_field(
    part_name: &str,
    field_index: usize,
    instr_text: &str,
    out: &mut Vec<ExtractedEntry>,
    warnings: &mut Vec<String>,
) {
    let Some(json_str) = extract_zotero_json_slice(instr_text) else {
        warnings.push(format!(
            "{part_name} field #{field_index}: missing Zotero CSL_CITATION JSON payload"
        ));
        return;
    };
    let payload: Value = match serde_json::from_str(json_str) {
        Ok(v) => v,
        Err(err) => {
            warnings.push(format!(
                "{part_name} field #{field_index}: invalid Zotero JSON ({err})"
            ));
            return;
        }
    };
    let Some(items) = payload.get("citationItems").and_then(|v| v.as_array()) else {
        warnings.push(format!(
            "{part_name} field #{field_index}: missing Zotero 'citationItems' array"
        ));
        return;
    };

    for item in items {
        let source_uri = item
            .get("uris")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.iter().find_map(|u| u.as_str()))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());

        let Some(data_obj) = item.get("itemData").and_then(|v| v.as_object()) else {
            warnings.push(format!(
                "{part_name} field #{field_index}: Zotero item{} missing embedded itemData",
                source_uri
                    .as_deref()
                    .map(|u| format!(" ({u})"))
                    .unwrap_or_default()
            ));
            continue;
        };

        let explicit_key = derive_zotero_explicit_key(data_obj, source_uri.as_deref());
        let zotero_key =
            extract_zotero_item_key(data_obj, source_uri.as_deref(), explicit_key.as_deref());
        out.push(ExtractedEntry {
            source: EntrySource::Zotero,
            csl: data_obj.clone(),
            source_uri,
            explicit_key,
            zotero_key,
        });
    }
}

fn extract_zotero_item_key(
    data: &Map<String, Value>,
    source_uri: Option<&str>,
    explicit_key: Option<&str>,
) -> Option<String> {
    fn key_from_uri(uri: &str) -> Option<String> {
        let trimmed = uri.trim();
        if trimmed.is_empty() {
            return None;
        }
        let tail = if trimmed.starts_with("urn:") {
            trimmed.rsplit(':').next()
        } else {
            trimmed.rsplit('/').next()
        };
        tail.map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    if let Some(uri) = source_uri
        && let Some(k) = key_from_uri(uri)
    {
        return Some(k);
    }
    if let Some(id_str) = data.get("id").and_then(|v| v.as_str())
        && let Some(k) = key_from_uri(id_str)
    {
        return Some(k);
    }
    explicit_key.map(str::to_string)
}

fn derive_zotero_explicit_key(
    data: &Map<String, Value>,
    source_uri: Option<&str>,
) -> Option<String> {
    if let Some(k) = data
        .get("citation-key")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(k.to_string());
    }
    if let Some(uri) = source_uri
        && let Some(k) = uri
            .strip_prefix("urn:wordx:bibtex:")
            .or_else(|| uri.strip_prefix("urn:wordx:ris:"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return Some(k.to_string());
    }
    if let Some(id_str) = data
        .get("id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(k) = id_str
            .strip_prefix("urn:wordx:bibtex:")
            .or_else(|| id_str.strip_prefix("urn:wordx:ris:"))
        {
            return Some(k.to_string());
        }
        if !id_str.contains('/') && !id_str.contains(' ') {
            return Some(id_str.to_string());
        }
    }
    None
}

fn extract_endnote_field(
    part_name: &str,
    field_index: usize,
    instr_text: &str,
    fld_data: Option<&str>,
    out: &mut Vec<ExtractedEntry>,
    warnings: &mut Vec<String>,
) {
    match parse_endnote_en_cite_field(instr_text, fld_data) {
        Ok(parsed) => {
            if parsed.cites.is_empty() && (instr_text.contains("<EndNote") || fld_data.is_some()) {
                warnings.push(format!(
                    "{part_name} field #{field_index}: EndNote field contained no extractable <Cite> metadata"
                ));
                return;
            }
            for cite in parsed.cites {
                if let Some((csl, source_uri)) = cite.to_csl_map() {
                    out.push(ExtractedEntry {
                        source: EntrySource::EndNote,
                        csl,
                        source_uri,
                        explicit_key: None,
                        zotero_key: None,
                    });
                }
            }
        }
        Err(err) => {
            warnings.push(format!("{part_name} field #{field_index}: {err}"));
        }
    }
}

fn extract_norm_doi(csl: &Map<String, Value>) -> Option<String> {
    csl.get("DOI")
        .or_else(|| csl.get("doi"))
        .and_then(|v| v.as_str())
        .map(strip_doi_prefix)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
}

fn extract_norm_title_year(csl: &Map<String, Value>) -> Option<String> {
    let title = csl
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())?;
    let norm_title: String = title
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    if norm_title.is_empty() {
        return None;
    }
    let year = extract_csl_year(csl).unwrap_or_default();
    if year.is_empty() {
        return None;
    }
    Some(format!("{norm_title}::{year}"))
}

fn extract_csl_year(csl: &Map<String, Value>) -> Option<String> {
    if let Some(issued) = csl.get("issued") {
        if let Some(dp) = issued
            .get("date-parts")
            .and_then(|v| v.as_array())
            .and_then(|outer| outer.first())
            .and_then(|inner| inner.as_array())
            .and_then(|parts| parts.first())
        {
            match dp {
                Value::Number(n) => return Some(n.to_string()),
                Value::String(s) if !s.trim().is_empty() => return Some(s.trim().to_string()),
                _ => {}
            }
        }
        if let Some(lit) = issued.get("literal").and_then(|v| v.as_str())
            && let Some(y) = extract_4digit_year(lit)
        {
            return Some(y);
        }
    }
    if let Some(y) = csl.get("year") {
        match y {
            Value::Number(n) => return Some(n.to_string()),
            Value::String(s) if !s.trim().is_empty() => return Some(s.trim().to_string()),
            _ => {}
        }
    }
    None
}

fn merge_csl_maps(target: &mut Map<String, Value>, incoming: &Map<String, Value>) {
    for (k, v) in incoming {
        let missing = match target.get(k) {
            None => true,
            Some(Value::Null) => true,
            Some(Value::String(s)) => s.trim().is_empty(),
            Some(Value::Array(a)) => a.is_empty(),
            _ => false,
        };
        if missing {
            target.insert(k.clone(), v.clone());
        }
    }
}

fn first_author_key_prefix(csl: &Map<String, Value>) -> String {
    if let Some(arr) = csl
        .get("author")
        .or_else(|| csl.get("editor"))
        .and_then(|v| v.as_array())
        && let Some(first) = arr.first()
    {
        let raw = first
            .get("family")
            .or_else(|| first.get("literal"))
            .or_else(|| first.get("name"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let alpha: String = raw.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
        if !alpha.is_empty() {
            return alpha;
        }
    }
    "Ref".to_string()
}

fn sanitize_bibtex_key(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':' | '.'))
        .collect()
}

fn assign_unique_key(
    csl: &Map<String, Value>,
    explicit: Option<&str>,
    used: &mut HashSet<String>,
) -> String {
    let base = explicit
        .map(sanitize_bibtex_key)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            let prefix = first_author_key_prefix(csl);
            let year = extract_csl_year(csl).unwrap_or_default();
            format!("{prefix}{year}")
        });
    let base = if base.is_empty() {
        "Ref".to_string()
    } else {
        base
    };

    let mut candidate = base.clone();
    let mut n = 2usize;
    while used.contains(&candidate) {
        candidate = format!("{base}_{n}");
        n += 1;
    }
    used.insert(candidate.clone());
    candidate
}

fn str_or_num(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        }
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn format_csl_authors_list_impl(csl: &Map<String, Value>, is_bibtex: bool) -> Vec<String> {
    let Some(arr) = csl
        .get("author")
        .or_else(|| csl.get("editor"))
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|a| {
            let fam = a
                .get("family")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let ndp = a
                .get("non-dropping-particle")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let giv = a
                .get("given")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let sfx = a
                .get("suffix")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match fam {
                Some(f) => {
                    let full_fam = match ndp {
                        Some(p) => format!("{p} {f}"),
                        None => f.to_string(),
                    };
                    if is_bibtex {
                        match (sfx, giv) {
                            (Some(s), Some(g)) => Some(format!("{full_fam}, {s}, {g}")),
                            (Some(s), None) => Some(format!("{full_fam}, {s},")),
                            (None, Some(g)) => Some(format!("{full_fam}, {g}")),
                            (None, None) => Some(full_fam),
                        }
                    } else {
                        match (giv, sfx) {
                            (Some(g), Some(s)) => Some(format!("{full_fam}, {g}, {s}")),
                            (Some(g), None) => Some(format!("{full_fam}, {g}")),
                            (None, Some(s)) => Some(format!("{full_fam}, , {s}")),
                            (None, None) => Some(full_fam),
                        }
                    }
                }
                None => a
                    .get("literal")
                    .or_else(|| a.get("name"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        if is_bibtex {
                            let escaped = s.replace('{', r"\{").replace('}', r"\}");
                            format!("{{{escaped}}}")
                        } else {
                            s.to_string()
                        }
                    }),
            }
        })
        .collect()
}

fn format_csl_authors_bibtex(csl: &Map<String, Value>) -> Vec<String> {
    format_csl_authors_list_impl(csl, true)
}

fn format_csl_authors_ris(csl: &Map<String, Value>) -> Vec<String> {
    format_csl_authors_list_impl(csl, false)
}

fn sanitize_bibtex_field_val(val: &str) -> String {
    // Strip unmatched braces so read_bibtex_value brace depth always balances cleanly.
    let mut depth = 0isize;
    for ch in val.chars() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth < 0 {
                    break;
                }
            }
            _ => {}
        }
    }
    if depth == 0 {
        val.to_string()
    } else {
        val.chars().filter(|&c| c != '{' && c != '}').collect()
    }
}

fn csl_type_to_bibtex(csl_type: &str) -> &'static str {
    match csl_type.trim() {
        "article-journal" | "article" | "article-magazine" | "article-newspaper" => "article",
        "book" => "book",
        "chapter" => "incollection",
        "paper-conference" => "inproceedings",
        "thesis" => "phdthesis",
        "report" => "techreport",
        "webpage" | "post-weblog" | "software" | "dataset" => "misc",
        _ => "article",
    }
}

fn csl_type_to_ris(csl_type: &str) -> &'static str {
    match csl_type.trim() {
        "article-journal" | "article" | "article-magazine" | "article-newspaper" => "JOUR",
        "book" => "BOOK",
        "chapter" => "CHAP",
        "paper-conference" => "CONF",
        "thesis" => "THES",
        "report" => "RPRT",
        "webpage" | "post-weblog" | "software" | "dataset" => "ELEC",
        _ => "JOUR",
    }
}

fn serialize_bibtex(entries: &[MergedEntry], keys: &[String]) -> String {
    let mut out = String::new();
    for (idx, (entry, key)) in entries.iter().zip(keys.iter()).enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let csl_type = entry
            .csl
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("article-journal");
        let bib_type = csl_type_to_bibtex(csl_type);
        let mut fields: Vec<(&str, String)> = Vec::new();

        let authors = format_csl_authors_bibtex(&entry.csl);
        if !authors.is_empty() {
            fields.push(("author", authors.join(" and ")));
        }
        if let Some(title) = str_or_num(entry.csl.get("title")) {
            fields.push((
                "title",
                format!("{{{}}}", sanitize_bibtex_field_val(&title)),
            ));
        }
        if let Some(container) = str_or_num(entry.csl.get("container-title")) {
            let fname = if matches!(csl_type, "paper-conference" | "chapter") {
                "booktitle"
            } else {
                "journal"
            };
            fields.push((fname, container));
        }
        if let Some(short_j) = str_or_num(entry.csl.get("container-title-short")) {
            fields.push(("shortjournal", short_j));
        }
        if let Some(year) = extract_csl_year(&entry.csl) {
            fields.push(("year", year));
        }
        if let Some(vol) = str_or_num(entry.csl.get("volume")) {
            fields.push(("volume", vol));
        }
        if let Some(issue) = str_or_num(entry.csl.get("issue")) {
            fields.push(("number", issue));
        }
        if let Some(pages) = str_or_num(entry.csl.get("page")) {
            fields.push(("pages", pages));
        }
        if let Some(publisher) = str_or_num(entry.csl.get("publisher")) {
            fields.push(("publisher", publisher));
        }
        if let Some(doi) = str_or_num(entry.csl.get("DOI").or_else(|| entry.csl.get("doi"))) {
            fields.push(("doi", strip_doi_prefix(&doi)));
        }
        if let Some(url) = str_or_num(entry.csl.get("URL").or_else(|| entry.csl.get("url"))) {
            fields.push(("url", url));
        }

        out.push_str(&format!("@{bib_type}{{{key},\n"));
        for (f_idx, (fname, val)) in fields.iter().enumerate() {
            let safe = if *fname == "title" {
                val.clone()
            } else {
                sanitize_bibtex_field_val(val)
            };
            let comma = if f_idx + 1 < fields.len() { "," } else { "" };
            out.push_str(&format!("  {fname} = {{{safe}}}{comma}\n"));
        }
        out.push_str("}\n");
    }
    out
}

fn serialize_ris(entries: &[MergedEntry], keys: &[String]) -> String {
    let mut out = String::new();
    for (idx, (entry, key)) in entries.iter().zip(keys.iter()).enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        let csl_type = entry
            .csl
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("article-journal");
        out.push_str(&format!("TY  - {}\n", csl_type_to_ris(csl_type)));
        out.push_str(&format!("ID  - {key}\n"));
        for author in format_csl_authors_ris(&entry.csl) {
            out.push_str(&format!("AU  - {author}\n"));
        }
        if let Some(title) = str_or_num(entry.csl.get("title")) {
            out.push_str(&format!("TI  - {title}\n"));
        }
        if let Some(container) = str_or_num(entry.csl.get("container-title")) {
            out.push_str(&format!("JO  - {container}\n"));
        }
        if let Some(year) = extract_csl_year(&entry.csl) {
            out.push_str(&format!("PY  - {year}\n"));
        }
        if let Some(vol) = str_or_num(entry.csl.get("volume")) {
            out.push_str(&format!("VL  - {vol}\n"));
        }
        if let Some(issue) = str_or_num(entry.csl.get("issue")) {
            out.push_str(&format!("IS  - {issue}\n"));
        }
        if let Some(pages) = str_or_num(entry.csl.get("page")) {
            let sep = if pages.contains('\u{2013}') {
                '\u{2013}'
            } else {
                '-'
            };
            if let Some((sp, ep)) = pages.split_once(sep) {
                let sp_t = sp.trim();
                let ep_t = ep.trim();
                if !sp_t.is_empty() {
                    out.push_str(&format!("SP  - {sp_t}\n"));
                }
                if !ep_t.is_empty() {
                    out.push_str(&format!("EP  - {ep_t}\n"));
                }
            } else {
                out.push_str(&format!("SP  - {pages}\n"));
            }
        }
        if let Some(publisher) = str_or_num(entry.csl.get("publisher")) {
            out.push_str(&format!("PB  - {publisher}\n"));
        }
        if let Some(doi) = str_or_num(entry.csl.get("DOI").or_else(|| entry.csl.get("doi"))) {
            out.push_str(&format!("DO  - {}\n", strip_doi_prefix(&doi)));
        }
        if let Some(url) = str_or_num(entry.csl.get("URL").or_else(|| entry.csl.get("url"))) {
            out.push_str(&format!("UR  - {url}\n"));
        }
        out.push_str("ER  - \n");
    }
    out
}

fn serialize_csl_json(entries: &[MergedEntry], keys: &[String]) -> Result<String, CiteError> {
    let mut items = Vec::with_capacity(entries.len());
    for (entry, key) in entries.iter().zip(keys.iter()) {
        let mut clean = Map::new();
        clean.insert("id".to_string(), json!(key));
        for (k, v) in &entry.csl {
            if k == "id" || k.starts_with('_') {
                continue;
            }
            clean.insert(k.clone(), v.clone());
        }
        items.push(Value::Object(clean));
    }
    serde_json::to_string_pretty(&items).map_err(CiteError::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{BibEntry, ZoteroLiveBuilder};
    use crate::bib_file::{parse_bibtex, parse_ris};

    fn sample_zotero_entry(
        key: &str,
        family: &str,
        given: &str,
        title: &str,
        doi: &str,
    ) -> BibEntry {
        BibEntry {
            key: key.to_string(),
            uri: format!("http://zotero.org/users/999/items/{key}"),
            title: title.to_string(),
            first_author: family.to_string(),
            year: "2024".to_string(),
            csl_json: json!({
                "id": format!("http://zotero.org/users/999/items/{key}"),
                "type": "article-journal",
                "title": title,
                "author": [{ "family": family, "given": given }],
                "container-title": "Nature Climate Change",
                "volume": "14",
                "issue": "2",
                "page": "123-130",
                "DOI": doi,
                "issued": { "date-parts": [[2024]] }
            }),
        }
    }

    #[test]
    fn extracts_deduplicates_and_roundtrips_zotero_and_endnote_to_bib_ris_json() {
        let z1 = sample_zotero_entry(
            "KSMITH1",
            "Smith",
            "Alice",
            "Adaptive Mesh Contraction",
            "10.1038/s41558-024-0001",
        );
        let z2 = sample_zotero_entry(
            "KZHANG",
            "张三",
            "",
            "东亚季风演变特征",
            "10.1000/cma.2024.01",
        );
        let zf1 = ZoteroLiveBuilder::build_field_xml("c1", &[z1.clone(), z2], "1,2", true).unwrap();
        // Repeat z1 in footnote to ensure cross-part dedup
        let zf2 = ZoteroLiveBuilder::build_field_xml("c2", &[z1], "1", true).unwrap();

        // Real EndNote <record> field with one duplicate (matching z1 DOI!) + one distinct conference record
        let endnote_xml = concat!(
            "<w:r><w:fldChar w:fldCharType=\"begin\"/></w:r>",
            "<w:r><w:instrText xml:space=\"preserve\"> ADDIN EN.CITE &lt;EndNote&gt;",
            "&lt;Cite&gt;&lt;Author&gt;Smith&lt;/Author&gt;&lt;Year&gt;2024&lt;/Year&gt;&lt;RecNum&gt;41&lt;/RecNum&gt;",
            "&lt;record&gt;&lt;rec-number&gt;41&lt;/rec-number&gt;&lt;ref-type name=\"Journal Article\"&gt;17&lt;/ref-type&gt;",
            "&lt;contributors&gt;&lt;authors&gt;&lt;author&gt;Smith, Alice&lt;/author&gt;&lt;/authors&gt;&lt;/contributors&gt;",
            "&lt;titles&gt;&lt;title&gt;Adaptive Mesh Contraction&lt;/title&gt;&lt;secondary-title&gt;Nature Climate Change&lt;/secondary-title&gt;&lt;/titles&gt;",
            "&lt;electronic-resource-num&gt;https://doi.org/10.1038/s41558-024-0001&lt;/electronic-resource-num&gt;",
            "&lt;dates&gt;&lt;year&gt;2024&lt;/year&gt;&lt;/dates&gt;&lt;/record&gt;&lt;/Cite&gt;",
            "&lt;Cite&gt;&lt;Author&gt;Taylor&lt;/Author&gt;&lt;Year&gt;2023&lt;/Year&gt;&lt;RecNum&gt;72&lt;/RecNum&gt;",
            "&lt;record&gt;&lt;rec-number&gt;72&lt;/rec-number&gt;&lt;ref-type name=\"Conference Paper\"&gt;10&lt;/ref-type&gt;",
            "&lt;contributors&gt;&lt;authors&gt;&lt;author&gt;&lt;style face=\"normal\"&gt;Taylor, Bob&lt;/style&gt;&lt;/author&gt;",
            "&lt;author&gt;Jones, Carol&lt;/author&gt;&lt;/authors&gt;&lt;/contributors&gt;",
            "&lt;titles&gt;&lt;title&gt;Neural Weather Forecasting&lt;/title&gt;&lt;secondary-title&gt;ICML Proceedings&lt;/secondary-title&gt;&lt;/titles&gt;",
            "&lt;pages&gt;100-109&lt;/pages&gt;&lt;dates&gt;&lt;year&gt;2023&lt;/year&gt;&lt;/dates&gt;&lt;/record&gt;&lt;/Cite&gt;",
            "&lt;/EndNote&gt; </w:instrText></w:r>",
            "<w:r><w:fldChar w:fldCharType=\"separate\"/></w:r>",
            "<w:r><w:t>(Smith 2024; Taylor et al. 2023)</w:t></w:r>",
            "<w:r><w:fldChar w:fldCharType=\"end\"/></w:r>"
        );

        let doc_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{zf1}</w:p><w:tbl><w:tr><w:tc><w:p>{endnote_xml}</w:p></w:tc></w:tr></w:tbl></w:body></w:document>"#
        );
        let fn_xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:footnotes xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:footnote w:id="1"><w:p>{zf2}</w:p></w:footnote></w:footnotes>"#
        );

        let parts = [
            ("word/document.xml", doc_xml.as_str()),
            ("word/footnotes.xml", fn_xml.as_str()),
        ];

        // 1. BibTeX export & roundtrip parse_bibtex
        let bib_rep = export_embedded_citations_in_parts(&parts, BibExportFormat::Bibtex).unwrap();
        assert_eq!(bib_rep.fields_scanned, 3);
        assert_eq!(bib_rep.raw_entries_found, 5);
        assert_eq!(bib_rep.zotero_entries, 3);
        assert_eq!(bib_rep.endnote_entries, 2);
        assert_eq!(bib_rep.unique_entries, 3);
        assert_eq!(bib_rep.keys, vec!["Smith2024", "Ref2024", "Taylor2023"]);
        let parsed_bib = parse_bibtex(&bib_rep.content).unwrap();
        assert_eq!(parsed_bib.len(), 3);
        assert_eq!(parsed_bib[0].first_author, "Smith");
        assert_eq!(parsed_bib[2].csl_json["type"], "paper-conference");

        // 2. RIS export & roundtrip parse_ris
        let ris_rep = export_embedded_citations_in_parts(&parts, BibExportFormat::Ris).unwrap();
        assert_eq!(ris_rep.unique_entries, 3);
        let parsed_ris = parse_ris(&ris_rep.content).unwrap();
        assert_eq!(parsed_ris.len(), 3);
        assert_eq!(parsed_ris[2].csl_json["page"], "100-109");

        // 3. CSL-JSON export
        let json_rep =
            export_embedded_citations_in_parts(&parts, BibExportFormat::CslJson).unwrap();
        let parsed_json: Vec<Value> = serde_json::from_str(&json_rep.content).unwrap();
        assert_eq!(parsed_json.len(), 3);
        assert_eq!(parsed_json[0]["id"], "Smith2024");
        assert_eq!(parsed_json[1]["title"], "东亚季风演变特征");
    }

    #[test]
    fn endnote_title_year_dedup_and_key_collision_suffix() {
        let mut e1 = sample_zotero_entry("A1", "Smith", "Alice", "First Work", "");
        e1.csl_json["DOI"] = json!("");
        let mut e2 = sample_zotero_entry("A2", "Smith", "Alice", "Second Work", "");
        e2.csl_json["DOI"] = json!("");
        let zf = ZoteroLiveBuilder::build_field_xml("cid", &[e1, e2], "1,2", false).unwrap();
        let en_same_title = concat!(
            "<w:r><w:fldChar w:fldCharType=\"begin\"/></w:r>",
            "<w:r><w:instrText> ADDIN EN.CITE &lt;EndNote&gt;&lt;Cite&gt;&lt;record&gt;",
            "&lt;contributors&gt;&lt;authors&gt;&lt;author&gt;Smith, Alice&lt;/author&gt;&lt;/authors&gt;&lt;/contributors&gt;",
            "&lt;titles&gt;&lt;title&gt;First Work&lt;/title&gt;&lt;/titles&gt;",
            "&lt;dates&gt;&lt;year&gt;2024&lt;/year&gt;&lt;/dates&gt;&lt;/record&gt;&lt;/Cite&gt;&lt;/EndNote&gt; </w:instrText></w:r>",
            "<w:r><w:fldChar w:fldCharType=\"separate\"/></w:r>",
            "<w:r><w:t>(Smith 2024)</w:t></w:r>",
            "<w:r><w:fldChar w:fldCharType=\"end\"/></w:r>"
        );
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{zf}{en_same_title}</w:p></w:body></w:document>"#
        );
        let rep = export_embedded_citations_in_parts(
            &[("word/document.xml", &doc)],
            BibExportFormat::Bibtex,
        )
        .unwrap();
        assert_eq!(rep.raw_entries_found, 3);
        assert_eq!(rep.unique_entries, 2);
        assert_eq!(rep.keys, vec!["Smith2024", "Smith2024_2"]);
    }

    #[test]
    fn collapses_distinct_zotero_keys_sharing_doi_with_count_and_warning() {
        let e1 = sample_zotero_entry(
            "SYNKEY1",
            "Alpha",
            "Alice",
            "Synthetic Ocean Circulation Study",
            "10.1000/synthetic.2024.42",
        );
        let e2 = sample_zotero_entry(
            "SYNKEY2",
            "Alpha",
            "Alice",
            "Synthetic Ocean Circulation Study (Duplicate Record)",
            "https://doi.org/10.1000/SYNTHETIC.2024.42",
        );
        let zf1 = ZoteroLiveBuilder::build_field_xml("cdup1", &[e1], "[1]", true).unwrap();
        let zf2 = ZoteroLiveBuilder::build_field_xml("cdup2", &[e2], "[2]", true).unwrap();
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{zf1}{zf2}</w:p></w:body></w:document>"#
        );

        let rep = export_embedded_citations_in_parts(
            &[("word/document.xml", &doc)],
            BibExportFormat::Bibtex,
        )
        .unwrap();
        assert_eq!(rep.raw_entries_found, 2);
        assert_eq!(rep.unique_entries, 1);
        assert_eq!(rep.duplicates_collapsed, 1);
        assert_eq!(rep.warnings.len(), 1);
        assert!(
            rep.warnings[0].contains("SYNKEY2") && rep.warnings[0].contains("SYNKEY1"),
            "unexpected warning: {:?}",
            rep.warnings
        );
    }

    #[test]
    fn exports_author_suffix_and_particle_to_bibtex_and_ris_roundtrip() {
        let entry = BibEntry {
            key: "LEE2024".to_string(),
            uri: "http://zotero.org/users/1/items/LEE2024".to_string(),
            title: "Three Part Author".to_string(),
            first_author: "Lee".to_string(),
            year: "2024".to_string(),
            csl_json: json!({
                "id": "LEE2024",
                "type": "article-journal",
                "title": "Three Part Author",
                "author": [
                    { "family": "Lee", "given": "Robert B.", "suffix": "III" },
                    { "family": "Beethoven", "given": "Ludwig", "non-dropping-particle": "van", "suffix": "Jr." }
                ],
                "issued": { "date-parts": [[2024]] }
            }),
        };
        let zf = ZoteroLiveBuilder::build_field_xml("csfx", &[entry], "1", true).unwrap();
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{zf}</w:p></w:body></w:document>"#
        );

        let bib_rep = export_embedded_citations_in_parts(
            &[("word/document.xml", &doc)],
            BibExportFormat::Bibtex,
        )
        .unwrap();
        assert!(
            bib_rep
                .content
                .contains("Lee, III, Robert B. and van Beethoven, Jr., Ludwig"),
            "unexpected bibtex: {}",
            bib_rep.content
        );
        let parsed_bib = parse_bibtex(&bib_rep.content).unwrap();
        assert_eq!(parsed_bib[0].csl_json["author"][0]["suffix"], "III");
        assert_eq!(
            parsed_bib[0].csl_json["author"][1]["non-dropping-particle"],
            "van"
        );

        let ris_rep = export_embedded_citations_in_parts(
            &[("word/document.xml", &doc)],
            BibExportFormat::Ris,
        )
        .unwrap();
        assert!(ris_rep.content.contains("AU  - Lee, Robert B., III"));
        let parsed_ris = parse_ris(&ris_rep.content).unwrap();
        assert_eq!(parsed_ris[0].csl_json["author"][0]["suffix"], "III");
    }

    #[test]
    fn endnote_export_handles_suffix_corporate_cjk_and_html_titles() {
        let endnote_xml = concat!(
            "<w:r><w:fldChar w:fldCharType=\"begin\"/></w:r>",
            "<w:r><w:instrText xml:space=\"preserve\"> ADDIN EN.CITE &lt;EndNote&gt;",
            "&lt;Cite&gt;&lt;Author&gt;Doe&lt;/Author&gt;&lt;Year&gt;2024&lt;/Year&gt;&lt;RecNum&gt;88&lt;/RecNum&gt;",
            "&lt;record&gt;&lt;rec-number&gt;88&lt;/rec-number&gt;&lt;ref-type name=\"Journal Article\"&gt;17&lt;/ref-type&gt;",
            "&lt;contributors&gt;&lt;authors&gt;",
            "&lt;author&gt;Doe, Robert B., III&lt;/author&gt;",
            "&lt;author&gt;World Health Organization&lt;/author&gt;",
            "&lt;author&gt;World Health Organization,&lt;/author&gt;",
            "&lt;author&gt;Org,, Dept&lt;/author&gt;",
            "&lt;author&gt;李 四&lt;/author&gt;",
            "&lt;author&gt;张三&lt;/author&gt;",
            "&lt;/authors&gt;&lt;/contributors&gt;",
            "&lt;titles&gt;&lt;title&gt;CH&amp;lt;sub&amp;gt;4&amp;lt;/sub&amp;gt; and &amp;lt;i&amp;gt;in vivo&amp;lt;/i&amp;gt; warming (p &amp;lt; 0.01)&lt;/title&gt;&lt;/titles&gt;",
            "&lt;dates&gt;&lt;year&gt;2024&lt;/year&gt;&lt;/dates&gt;&lt;/record&gt;&lt;/Cite&gt;",
            "&lt;/EndNote&gt; </w:instrText></w:r>",
            "<w:r><w:fldChar w:fldCharType=\"separate\"/></w:r>",
            "<w:r><w:t>(Doe et al., 2024)</w:t></w:r>",
            "<w:r><w:fldChar w:fldCharType=\"end\"/></w:r>"
        );
        let doc = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p>{endnote_xml}</w:p></w:body></w:document>"#
        );

        let json_rep = export_embedded_citations_in_parts(
            &[("word/document.xml", &doc)],
            BibExportFormat::CslJson,
        )
        .unwrap();
        let parsed_json: Vec<Value> = serde_json::from_str(&json_rep.content).unwrap();
        assert_eq!(
            parsed_json[0]["title"],
            "CH4 and in vivo warming (p < 0.01)"
        );
        assert_eq!(
            parsed_json[0]["author"][0],
            json!({"family": "Doe", "given": "Robert B.", "suffix": "III"})
        );
        assert_eq!(
            parsed_json[0]["author"][1],
            json!({"literal": "World Health Organization"})
        );
        assert_eq!(
            parsed_json[0]["author"][2],
            json!({"literal": "World Health Organization"})
        );
        assert_eq!(parsed_json[0]["author"][3], json!({"literal": "Org, Dept"}));
        assert_eq!(
            parsed_json[0]["author"][4],
            json!({"family": "李", "given": "四"})
        );
        assert_eq!(parsed_json[0]["author"][5], json!({"literal": "张三"}));

        let bib_rep = export_embedded_citations_in_parts(
            &[("word/document.xml", &doc)],
            BibExportFormat::Bibtex,
        )
        .unwrap();
        assert!(bib_rep.content.contains("Doe, III, Robert B."));
        assert!(bib_rep.content.contains("World Health Organization"));
        assert!(bib_rep.content.contains("李, 四"));
        assert!(!bib_rep.content.contains("四, 李"));
        assert!(
            bib_rep
                .content
                .contains("CH4 and in vivo warming (p < 0.01)")
        );

        let ris_rep = export_embedded_citations_in_parts(
            &[("word/document.xml", &doc)],
            BibExportFormat::Ris,
        )
        .unwrap();
        assert!(ris_rep.content.contains("AU  - Doe, Robert B., III"));
        assert!(ris_rep.content.contains("AU  - 李, 四"));
        assert!(
            ris_rep
                .content
                .contains("TI  - CH4 and in vivo warming (p < 0.01)")
        );
    }
}
