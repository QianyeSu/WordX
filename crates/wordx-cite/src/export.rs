use std::collections::{HashMap, HashSet};

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use wordx_span::DocumentIndex;

use crate::CiteError;
use crate::detect::{CitationKind, classify_instr, extract_zotero_json_slice};

/// Output bibliography serialization format for `export_embedded_citations`.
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

/// Extracts embedded Zotero (`itemData`) and EndNote (`<record>`) references from a
/// single `word/document.xml` string and exports them in `format`.
pub fn export_embedded_citations(
    doc_xml: &str,
    format: BibExportFormat,
) -> Result<ExportedBibReport, CiteError> {
    export_embedded_citations_in_parts(&[("word/document.xml", doc_xml)], format)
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
}

struct MergedEntry {
    csl: Map<String, Value>,
    explicit_key: Option<String>,
    doi_norm: Option<String>,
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

    let mut merged: Vec<MergedEntry> = Vec::new();
    let mut by_doi: HashMap<String, usize> = HashMap::new();
    let mut by_uri: HashMap<String, usize> = HashMap::new();
    let mut by_ty: HashMap<String, usize> = HashMap::new();

    for entry in extracted {
        let doi_norm = extract_norm_doi(&entry.csl);
        let uri_norm = entry
            .source_uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let ty_norm = extract_norm_title_year(&entry.csl);

        let existing_idx = doi_norm
            .as_ref()
            .and_then(|d| by_doi.get(d).copied())
            .or_else(|| uri_norm.as_ref().and_then(|u| by_uri.get(u).copied()))
            .or_else(|| {
                ty_norm.as_ref().and_then(|ty| {
                    let idx = by_ty.get(ty).copied()?;
                    // Never merge two distinct non-empty DOIs even if title+year collide.
                    if let (Some(d_new), Some(d_old)) =
                        (doi_norm.as_deref(), merged[idx].doi_norm.as_deref())
                    {
                        if d_new != d_old {
                            return None;
                        }
                    }
                    Some(idx)
                })
            });

        if let Some(idx) = existing_idx {
            merge_csl_maps(&mut merged[idx].csl, &entry.csl);
            if merged[idx].explicit_key.is_none() {
                merged[idx].explicit_key = entry.explicit_key;
            }
            if merged[idx].doi_norm.is_none() {
                if let Some(d) = doi_norm {
                    by_doi.insert(d.clone(), idx);
                    merged[idx].doi_norm = Some(d);
                }
            }
            if let Some(u) = uri_norm {
                by_uri.entry(u).or_insert(idx);
            }
            if let Some(ty) = ty_norm {
                by_ty.entry(ty).or_insert(idx);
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
            });
        }
    }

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
        out.push(ExtractedEntry {
            source: EntrySource::Zotero,
            csl: data_obj.clone(),
            source_uri,
            explicit_key,
        });
    }
}

fn derive_zotero_explicit_key(data: &Map<String, Value>, source_uri: Option<&str>) -> Option<String> {
    if let Some(k) = data
        .get("citation-key")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(k.to_string());
    }
    if let Some(uri) = source_uri {
        if let Some(k) = uri
            .strip_prefix("urn:wordx:bibtex:")
            .or_else(|| uri.strip_prefix("urn:wordx:ris:"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(k.to_string());
        }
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

fn decode_basic_xml_entities(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn extract_endnote_field(
    part_name: &str,
    field_index: usize,
    instr_text: &str,
    out: &mut Vec<ExtractedEntry>,
    warnings: &mut Vec<String>,
) {
    let trimmed = instr_text.trim();
    let Some(after_prefix) = trimmed.strip_prefix("ADDIN EN.CITE").map(str::trim) else {
        return;
    };
    if after_prefix.is_empty() {
        return;
    }
    let xml_body = if !after_prefix.contains('<') && after_prefix.contains("&lt;") {
        decode_basic_xml_entities(after_prefix)
    } else {
        after_prefix.to_string()
    };

    #[derive(Default)]
    struct CiteCapture {
        cite_author: String,
        cite_year: String,
        cite_recnum: String,
        has_record: bool,
        rec_number: String,
        ref_type_attr: String,
        ref_type_num: String,
        authors: Vec<String>,
        cur_author: String,
        title: String,
        secondary_title: String,
        short_title: String,
        full_title: String,
        pages: String,
        volume: String,
        number: String,
        year: String,
        publisher: String,
        doi: String,
        url: String,
    }

    let mut reader = Reader::from_str(&xml_body);
    let mut stack: Vec<String> = Vec::new();
    let mut in_cite = false;
    let mut cite = CiteCapture::default();
    let mut parsed_any = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if name == "Cite" {
                    in_cite = true;
                    cite = CiteCapture::default();
                } else if in_cite {
                    if name == "record" {
                        cite.has_record = true;
                    } else if name == "author"
                        && stack.iter().any(|s| s == "authors")
                    {
                        cite.cur_author.clear();
                    } else if name == "ref-type" {
                        for attr in e.attributes().flatten() {
                            if attr.key.as_ref() == b"name" {
                                cite.ref_type_attr =
                                    String::from_utf8_lossy(&attr.value).trim().to_string();
                            }
                        }
                    }
                }
                stack.push(name);
            }
            Ok(Event::Empty(ref e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if in_cite && name == "ref-type" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"name" {
                            cite.ref_type_attr =
                                String::from_utf8_lossy(&attr.value).trim().to_string();
                        }
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if in_cite
                    && name == "author"
                    && stack.iter().any(|s| s == "authors")
                {
                    let a = cite.cur_author.trim().to_string();
                    if !a.is_empty() {
                        cite.authors.push(a);
                    }
                    cite.cur_author.clear();
                }
                if stack.last().is_some_and(|top| top == &name) {
                    stack.pop();
                }
                if name == "Cite" && in_cite {
                    in_cite = false;
                    if let Some(entry) = finalize_endnote_cite(&cite) {
                        out.push(entry);
                        parsed_any = true;
                    }
                }
            }
            Ok(Event::Text(ref e)) if in_cite => {
                let Ok(txt) = e.unescape() else {
                    continue;
                };
                if txt.is_empty() {
                    continue;
                }
                let in_record = stack.iter().any(|s| s == "record");
                if in_record {
                    if stack.iter().any(|s| s == "author")
                        && stack.iter().any(|s| s == "authors")
                    {
                        cite.cur_author.push_str(&txt);
                    } else if stack.iter().any(|s| s == "rec-number") {
                        cite.rec_number.push_str(&txt);
                    } else if stack.iter().any(|s| s == "ref-type") {
                        cite.ref_type_num.push_str(&txt);
                    } else if stack.iter().any(|s| s == "title") {
                        cite.title.push_str(&txt);
                    } else if stack.iter().any(|s| s == "secondary-title") {
                        cite.secondary_title.push_str(&txt);
                    } else if stack.iter().any(|s| s == "short-title") {
                        cite.short_title.push_str(&txt);
                    } else if stack.iter().any(|s| s == "full-title") {
                        cite.full_title.push_str(&txt);
                    } else if stack.iter().any(|s| s == "pages") {
                        cite.pages.push_str(&txt);
                    } else if stack.iter().any(|s| s == "volume") {
                        cite.volume.push_str(&txt);
                    } else if stack.iter().any(|s| s == "number") {
                        cite.number.push_str(&txt);
                    } else if stack.iter().any(|s| s == "year")
                        && stack.iter().any(|s| s == "dates")
                    {
                        cite.year.push_str(&txt);
                    } else if stack.iter().any(|s| s == "publisher") {
                        cite.publisher.push_str(&txt);
                    } else if stack.iter().any(|s| s == "electronic-resource-num") {
                        cite.doi.push_str(&txt);
                    } else if stack.iter().any(|s| s == "url") {
                        cite.url.push_str(&txt);
                    }
                } else {
                    match stack.last().map(String::as_str) {
                        Some("Author") => cite.cite_author.push_str(&txt),
                        Some("Year") => cite.cite_year.push_str(&txt),
                        Some("RecNum") => cite.cite_recnum.push_str(&txt),
                        _ => {}
                    }
                }
            }
            Ok(Event::CData(ref e)) if in_cite => {
                let txt = String::from_utf8_lossy(e.as_ref()).into_owned();
                if stack.iter().any(|s| s == "author") && stack.iter().any(|s| s == "authors") {
                    cite.cur_author.push_str(&txt);
                } else if stack.iter().any(|s| s == "title") {
                    cite.title.push_str(&txt);
                }
            }
            Err(err) => {
                warnings.push(format!(
                    "{part_name} field #{field_index}: corrupted EndNote XML ({err})"
                ));
                return;
            }
            _ => {}
        }
    }

    if !parsed_any && xml_body.contains("<EndNote") {
        warnings.push(format!(
            "{part_name} field #{field_index}: EndNote field contained no extractable <Cite> metadata"
        ));
    }

    fn finalize_endnote_cite(cite: &CiteCapture) -> Option<ExtractedEntry> {
        let mut raw_authors = cite.authors.clone();
        if raw_authors.is_empty() && !cite.cite_author.trim().is_empty() {
            raw_authors.push(cite.cite_author.trim().to_string());
        }
        let title = cite.title.trim().to_string();
        let rec_num = if !cite.rec_number.trim().is_empty() {
            cite.rec_number.trim().to_string()
        } else {
            cite.cite_recnum.trim().to_string()
        };
        if !cite.has_record && raw_authors.is_empty() && title.is_empty() {
            return None;
        }

        let mut csl = Map::new();
        csl.insert(
            "type".to_string(),
            json!(endnote_ref_type_to_csl(&cite.ref_type_num, &cite.ref_type_attr)),
        );
        if !title.is_empty() {
            csl.insert("title".to_string(), json!(title));
        }

        let container = if !cite.secondary_title.trim().is_empty() {
            cite.secondary_title.trim()
        } else {
            cite.full_title.trim()
        };
        if !container.is_empty() {
            csl.insert("container-title".to_string(), json!(container));
        }
        if !cite.short_title.trim().is_empty() {
            csl.insert("title-short".to_string(), json!(cite.short_title.trim()));
        }
        if !cite.volume.trim().is_empty() {
            csl.insert("volume".to_string(), json!(cite.volume.trim()));
        }
        if !cite.number.trim().is_empty() {
            csl.insert("issue".to_string(), json!(cite.number.trim()));
        }
        if !cite.pages.trim().is_empty() {
            csl.insert("page".to_string(), json!(cite.pages.trim()));
        }
        if !cite.publisher.trim().is_empty() {
            csl.insert("publisher".to_string(), json!(cite.publisher.trim()));
        }
        if !cite.doi.trim().is_empty() {
            csl.insert("DOI".to_string(), json!(strip_doi_prefix(cite.doi.trim())));
        }
        if !cite.url.trim().is_empty() {
            csl.insert("URL".to_string(), json!(cite.url.trim()));
        }

        if !raw_authors.is_empty() {
            let csl_authors: Vec<Value> = raw_authors
                .iter()
                .map(|raw| {
                    let (fam, giv) = split_person_name_for_csl(raw);
                    if giv.is_empty() {
                        json!({ "literal": fam })
                    } else {
                        json!({ "family": fam, "given": giv })
                    }
                })
                .collect();
            csl.insert("author".to_string(), Value::Array(csl_authors));
        }

        let year_str = if !cite.year.trim().is_empty() {
            cite.year.trim()
        } else {
            cite.cite_year.trim()
        };
        if let Some(y) = extract_4digit_year(year_str) {
            if let Ok(yn) = y.parse::<i64>() {
                csl.insert("issued".to_string(), json!({ "date-parts": [[yn]] }));
            }
        }

        let source_uri = if !rec_num.is_empty() {
            Some(format!("urn:wordx:endnote:{rec_num}"))
        } else {
            None
        };

        Some(ExtractedEntry {
            source: EntrySource::EndNote,
            csl,
            source_uri,
            explicit_key: None,
        })
    }
}

fn endnote_ref_type_to_csl(code: &str, name: &str) -> &'static str {
    let lower = name.trim().to_ascii_lowercase();
    match code.trim() {
        "17" => return "article-journal",
        "6" => return "book",
        "5" => return "chapter",
        "10" | "47" => return "paper-conference",
        "32" => return "thesis",
        "27" => return "report",
        "12" => return "webpage",
        _ => {}
    }
    if lower.contains("book section") || lower.contains("chapter") {
        "chapter"
    } else if lower.contains("book") {
        "book"
    } else if lower.contains("conference") || lower.contains("proceedings") {
        "paper-conference"
    } else if lower.contains("thesis") || lower.contains("dissertation") {
        "thesis"
    } else if lower.contains("report") {
        "report"
    } else if lower.contains("web") || lower.contains("electronic") {
        "webpage"
    } else {
        "article-journal"
    }
}

fn split_person_name_for_csl(name: &str) -> (String, String) {
    if let Some((fam, giv)) = name.split_once(',') {
        (fam.trim().to_string(), giv.trim().to_string())
    } else {
        let tokens: Vec<&str> = name.split_whitespace().collect();
        if tokens.len() >= 2 {
            let fam = tokens.last().unwrap().to_string();
            let giv = tokens[..tokens.len() - 1].join(" ");
            (fam, giv)
        } else {
            (name.trim().to_string(), String::new())
        }
    }
}

fn extract_4digit_year(raw: &str) -> Option<String> {
    for win in raw.as_bytes().windows(4) {
        if win.iter().all(|b| b.is_ascii_digit()) {
            if let Ok(s) = std::str::from_utf8(win) {
                if let Ok(y) = s.parse::<u16>() {
                    if (1800..=2100).contains(&y) {
                        return Some(s.to_string());
                    }
                }
            }
        }
    }
    None
}

fn strip_doi_prefix(raw: &str) -> String {
    let trimmed = raw.trim();
    for prefix in [
        "https://doi.org/",
        "http://doi.org/",
        "https://dx.doi.org/",
        "http://dx.doi.org/",
    ] {
        if trimmed.len() >= prefix.len() && trimmed[..prefix.len()].eq_ignore_ascii_case(prefix) {
            return trimmed[prefix.len()..].trim().to_string();
        }
    }
    if trimmed.len() >= 4 && trimmed[..4].eq_ignore_ascii_case("doi:") {
        return trimmed[4..].trim().to_string();
    }
    trimmed.to_string()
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
        if let Some(lit) = issued.get("literal").and_then(|v| v.as_str()) {
            if let Some(y) = extract_4digit_year(lit) {
                return Some(y);
            }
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
    {
        if let Some(first) = arr.first() {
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

fn format_csl_authors_list(csl: &Map<String, Value>) -> Vec<String> {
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
            let giv = a
                .get("given")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match (fam, giv) {
                (Some(f), Some(g)) => Some(format!("{f}, {g}")),
                (Some(f), None) => Some(f.to_string()),
                (None, _) => a
                    .get("literal")
                    .or_else(|| a.get("name"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            }
        })
        .collect()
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

        let authors = format_csl_authors_list(&entry.csl);
        if !authors.is_empty() {
            fields.push(("author", authors.join(" and ")));
        }
        if let Some(title) = str_or_num(entry.csl.get("title")) {
            fields.push(("title", format!("{{{}}}", sanitize_bibtex_field_val(&title))));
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
        for author in format_csl_authors_list(&entry.csl) {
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

    fn sample_zotero_entry(key: &str, family: &str, given: &str, title: &str, doi: &str) -> BibEntry {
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
            "KCHEMKE1",
            "Chemke",
            "Rei",
            "Hadley Cell Contraction",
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
            "&lt;Cite&gt;&lt;Author&gt;Chemke&lt;/Author&gt;&lt;Year&gt;2024&lt;/Year&gt;&lt;RecNum&gt;41&lt;/RecNum&gt;",
            "&lt;record&gt;&lt;rec-number&gt;41&lt;/rec-number&gt;&lt;ref-type name=\"Journal Article\"&gt;17&lt;/ref-type&gt;",
            "&lt;contributors&gt;&lt;authors&gt;&lt;author&gt;Chemke, Rei&lt;/author&gt;&lt;/authors&gt;&lt;/contributors&gt;",
            "&lt;titles&gt;&lt;title&gt;Hadley Cell Contraction&lt;/title&gt;&lt;secondary-title&gt;Nature Climate Change&lt;/secondary-title&gt;&lt;/titles&gt;",
            "&lt;electronic-resource-num&gt;https://doi.org/10.1038/s41558-024-0001&lt;/electronic-resource-num&gt;",
            "&lt;dates&gt;&lt;year&gt;2024&lt;/year&gt;&lt;/dates&gt;&lt;/record&gt;&lt;/Cite&gt;",
            "&lt;Cite&gt;&lt;Author&gt;Smith&lt;/Author&gt;&lt;Year&gt;2023&lt;/Year&gt;&lt;RecNum&gt;72&lt;/RecNum&gt;",
            "&lt;record&gt;&lt;rec-number&gt;72&lt;/rec-number&gt;&lt;ref-type name=\"Conference Paper\"&gt;10&lt;/ref-type&gt;",
            "&lt;contributors&gt;&lt;authors&gt;&lt;author&gt;&lt;style face=\"normal\"&gt;Smith, Alice&lt;/style&gt;&lt;/author&gt;",
            "&lt;author&gt;Jones, Bob&lt;/author&gt;&lt;/authors&gt;&lt;/contributors&gt;",
            "&lt;titles&gt;&lt;title&gt;Neural Weather Forecasting&lt;/title&gt;&lt;secondary-title&gt;ICML Proceedings&lt;/secondary-title&gt;&lt;/titles&gt;",
            "&lt;pages&gt;100-109&lt;/pages&gt;&lt;dates&gt;&lt;year&gt;2023&lt;/year&gt;&lt;/dates&gt;&lt;/record&gt;&lt;/Cite&gt;",
            "&lt;/EndNote&gt; </w:instrText></w:r>",
            "<w:r><w:fldChar w:fldCharType=\"separate\"/></w:r>",
            "<w:r><w:t>(Chemke 2024; Smith et al. 2023)</w:t></w:r>",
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
        assert_eq!(bib_rep.keys, vec!["Chemke2024", "Ref2024", "Smith2023"]);
        let parsed_bib = parse_bibtex(&bib_rep.content).unwrap();
        assert_eq!(parsed_bib.len(), 3);
        assert_eq!(parsed_bib[0].first_author, "Chemke");
        assert_eq!(parsed_bib[2].csl_json["type"], "paper-conference");

        // 2. RIS export & roundtrip parse_ris
        let ris_rep = export_embedded_citations_in_parts(&parts, BibExportFormat::Ris).unwrap();
        assert_eq!(ris_rep.unique_entries, 3);
        let parsed_ris = parse_ris(&ris_rep.content).unwrap();
        assert_eq!(parsed_ris.len(), 3);
        assert_eq!(parsed_ris[2].csl_json["page"], "100-109");

        // 3. CSL-JSON export
        let json_rep = export_embedded_citations_in_parts(&parts, BibExportFormat::CslJson).unwrap();
        let parsed_json: Vec<Value> = serde_json::from_str(&json_rep.content).unwrap();
        assert_eq!(parsed_json.len(), 3);
        assert_eq!(parsed_json[0]["id"], "Chemke2024");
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
        let rep = export_embedded_citations(&doc, BibExportFormat::Bibtex).unwrap();
        assert_eq!(rep.raw_entries_found, 3);
        assert_eq!(rep.unique_entries, 2);
        assert_eq!(rep.keys, vec!["Smith2024", "Smith2024_2"]);
    }
}
