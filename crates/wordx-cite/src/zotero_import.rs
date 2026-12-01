use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::backend::generate_citation_id;
use crate::endnote::{extract_4digit_year, strip_doi_prefix};
use crate::zotero_db::{
    is_cjk_institutional_name, is_unsplit_cjk_personal_name, split_cjk_personal_name,
};
use crate::{BibEntry, BibFileBackend, CiteError, ZoteroSqliteBackend};

pub const DEFAULT_ZOTERO_PORT: u16 = 23119;
pub const DEFAULT_CONNECTOR_BATCH_SIZE: usize = 50;
const CONNECT_TIMEOUT_MS: u64 = 1500;
const IO_TIMEOUT_MS: u64 = 3000;
const MAX_SESSION_RETRY: usize = 2;

#[derive(Debug, Clone)]
pub struct ZoteroImportOptions {
    pub collection: Option<String>,
    pub tags: Vec<String>,
    pub db: Option<PathBuf>,
    pub config_db: Option<PathBuf>,
    pub port: Option<u16>,
    pub skip_duplicates: bool,
    pub dry_run: bool,
    /// Split 2–4 character unsplit CJK personal names into `(lastName, firstName)` instead
    /// of emitting single-field `{"name": full}` creators. Institutional names are excluded.
    pub split_cjk_names: bool,
}

impl Default for ZoteroImportOptions {
    fn default() -> Self {
        Self {
            collection: None,
            tags: Vec::new(),
            db: None,
            config_db: None,
            port: None,
            skip_duplicates: true,
            dry_run: false,
            split_cjk_names: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SkippedImportItem {
    pub key: String,
    pub title: String,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub matched_existing_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ZoteroConnectorCollection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library_name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoteroImportReport {
    pub port: u16,
    pub total_parsed: usize,
    pub imported_count: usize,
    pub skipped_count: usize,
    pub skipped_items: Vec<SkippedImportItem>,
    pub imported_titles: Vec<String>,
    pub session_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_collection: Option<ZoteroConnectorCollection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sqlite_db: Option<String>,
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct ExistingFingerprint {
    key: Option<String>,
    doi: Option<String>,
}

pub fn resolve_zotero_port(explicit: Option<u16>) -> u16 {
    if let Some(p) = explicit.filter(|&p| p > 0) {
        return p;
    }
    std::env::var("WORDX_ZOTERO_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(DEFAULT_ZOTERO_PORT)
}

pub fn redact_home_path(raw: &str) -> String {
    let home = std::env::var("HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("USERPROFILE")
                .ok()
                .filter(|s| !s.trim().is_empty())
        });
    redact_home_with(raw, home.as_deref())
}

pub(crate) fn redact_home_with(raw: &str, home: Option<&str>) -> String {
    let Some(home_raw) = home else {
        return raw.to_string();
    };
    let trimmed = home_raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return raw.to_string();
    }
    raw.replace(trimmed, "~")
}

pub fn redact_path_display(path: &Path) -> String {
    redact_home_path(&path.display().to_string())
}

fn csl_type_to_zotero_item_type(csl_type: &str) -> &'static str {
    match csl_type.trim() {
        "article-journal" | "article" | "" => "journalArticle",
        "article-magazine" => "magazineArticle",
        "article-newspaper" => "newspaperArticle",
        "book" => "book",
        "chapter" => "bookSection",
        "paper-conference" => "conferencePaper",
        "thesis" => "thesis",
        "report" => "report",
        "webpage" | "post-weblog" | "post" => "webpage",
        "manuscript" => "manuscript",
        "patent" => "patent",
        "software" => "computerProgram",
        "dataset" => "dataset",
        _ => "document",
    }
}

fn csl_scalar_string(v: &Value) -> Option<String> {
    match v {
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

fn csl_field_str(csl: &Value, keys: &[&str]) -> Option<String> {
    for &key in keys {
        if let Some(val) = csl.get(key).and_then(csl_scalar_string) {
            return Some(val);
        }
    }
    None
}

fn format_csl_date(entry: &BibEntry) -> Option<String> {
    if let Some(parts) = entry
        .csl_json
        .get("issued")
        .and_then(|v| v.get("date-parts"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(Value::as_array)
    {
        let segs: Vec<String> = parts
            .iter()
            .filter_map(|p| match p {
                Value::Number(n) => Some(n.to_string()),
                Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
                _ => None,
            })
            .collect();
        if !segs.is_empty() {
            return Some(match segs.len() {
                1 => segs[0].clone(),
                2 => format!("{}-{:0>2}", segs[0], segs[1]),
                _ => format!("{}-{:0>2}-{:0>2}", segs[0], segs[1], segs[2]),
            });
        }
    }
    if let Some(lit) = entry
        .csl_json
        .get("issued")
        .and_then(|v| v.get("literal"))
        .and_then(csl_scalar_string)
    {
        return Some(lit);
    }
    let trimmed = entry.year.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn push_csl_creator(
    family: Option<&str>,
    given: Option<&str>,
    literal: Option<&str>,
    creator_type: &str,
    split_cjk_names: bool,
    out: &mut Vec<Value>,
) {
    let family = family.map(str::trim).filter(|s| !s.is_empty());
    let given = given.map(str::trim).filter(|s| !s.is_empty());
    let literal = literal.map(str::trim).filter(|s| !s.is_empty());

    if let Some(last) = family {
        if let Some(first) = given {
            out.push(json!({
                "creatorType": creator_type,
                "firstName": first,
                "lastName": last,
            }));
        } else if split_cjk_names {
            if let Some((fam, giv)) = split_cjk_personal_name(last) {
                out.push(json!({
                    "creatorType": creator_type,
                    "firstName": giv,
                    "lastName": fam,
                }));
            } else if is_cjk_institutional_name(last) {
                out.push(json!({
                    "creatorType": creator_type,
                    "name": last,
                }));
            } else {
                out.push(json!({
                    "creatorType": creator_type,
                    "firstName": "",
                    "lastName": last,
                }));
            }
        } else if is_unsplit_cjk_personal_name(last) || is_cjk_institutional_name(last) {
            out.push(json!({
                "creatorType": creator_type,
                "name": last,
            }));
        } else {
            out.push(json!({
                "creatorType": creator_type,
                "firstName": "",
                "lastName": last,
            }));
        }
    } else if let Some(name) = literal {
        if split_cjk_names {
            if let Some((fam, giv)) = split_cjk_personal_name(name) {
                out.push(json!({
                    "creatorType": creator_type,
                    "firstName": giv,
                    "lastName": fam,
                }));
                return;
            }
        }
        out.push(json!({
            "creatorType": creator_type,
            "name": name,
        }));
    }
}

fn append_creators_from_array(
    arr: Option<&Vec<Value>>,
    creator_type: &str,
    split_cjk_names: bool,
    out: &mut Vec<Value>,
) {
    let Some(items) = arr else {
        return;
    };
    for c in items {
        let Some(obj) = c.as_object() else {
            continue;
        };
        let family = obj.get("family").and_then(csl_scalar_string);
        let given = obj.get("given").and_then(csl_scalar_string);
        let literal = obj
            .get("literal")
            .and_then(csl_scalar_string)
            .or_else(|| obj.get("name").and_then(csl_scalar_string));
        push_csl_creator(
            family.as_deref(),
            given.as_deref(),
            literal.as_deref(),
            creator_type,
            split_cjk_names,
            out,
        );
    }
}

/// Converts a parsed `BibEntry` into a Zotero Connector `saveItems` JSON object
/// (emitting unsplit CJK personal names as single-field `"name"` creators).
pub fn bib_entry_to_connector_item(entry: &BibEntry, extra_tags: &[String]) -> Value {
    bib_entry_to_connector_item_with_options(entry, extra_tags, false)
}

/// Converts a parsed `BibEntry` into a Zotero Connector `saveItems` JSON object,
/// optionally splitting 2–4 character CJK personal names into `(lastName, firstName)`.
pub fn bib_entry_to_connector_item_with_options(
    entry: &BibEntry,
    extra_tags: &[String],
    split_cjk_names: bool,
) -> Value {
    let csl = &entry.csl_json;
    let csl_type = csl_field_str(csl, &["type"]).unwrap_or_default();
    let item_type = csl_type_to_zotero_item_type(&csl_type);

    let mut obj = Map::new();
    obj.insert("itemType".to_string(), json!(item_type));

    let title = if !entry.title.trim().is_empty() {
        entry.title.trim().to_string()
    } else {
        csl_field_str(csl, &["title"]).unwrap_or_default()
    };
    if !title.is_empty() {
        obj.insert("title".to_string(), json!(title));
    }

    let mut creators = Vec::new();
    append_creators_from_array(
        csl.get("author").and_then(Value::as_array),
        "author",
        split_cjk_names,
        &mut creators,
    );
    append_creators_from_array(
        csl.get("editor").and_then(Value::as_array),
        "editor",
        split_cjk_names,
        &mut creators,
    );
    if creators.is_empty() {
        let fa = entry.first_author.trim();
        if !fa.is_empty() && fa != "Unknown" {
            push_csl_creator(
                Some(fa),
                None,
                None,
                "author",
                split_cjk_names,
                &mut creators,
            );
        }
    }
    if !creators.is_empty() {
        obj.insert("creators".to_string(), Value::Array(creators));
    }

    if let Some(pub_title) = csl_field_str(csl, &["container-title", "publicationTitle"]) {
        obj.insert("publicationTitle".to_string(), json!(pub_title));
    }
    if let Some(short) = csl_field_str(csl, &["container-title-short", "journalAbbreviation"]) {
        obj.insert("journalAbbreviation".to_string(), json!(short));
    }
    if let Some(vol) = csl_field_str(csl, &["volume"]) {
        obj.insert("volume".to_string(), json!(vol));
    }
    if let Some(issue) = csl_field_str(csl, &["issue", "number"]) {
        obj.insert("issue".to_string(), json!(issue));
    }
    if let Some(pages) = csl_field_str(csl, &["page", "pages"]) {
        obj.insert("pages".to_string(), json!(pages));
    }
    if let Some(date) = format_csl_date(entry) {
        obj.insert("date".to_string(), json!(date));
    }
    if let Some(doi_raw) = csl_field_str(csl, &["DOI", "doi"]) {
        let cleaned = strip_doi_prefix(&doi_raw);
        let doi = if cleaned.is_empty() { doi_raw } else { cleaned };
        obj.insert("DOI".to_string(), json!(doi));
    }
    if let Some(isbn) = csl_field_str(csl, &["ISBN", "isbn"]) {
        obj.insert("ISBN".to_string(), json!(isbn));
    }
    if let Some(issn) = csl_field_str(csl, &["ISSN", "issn"]) {
        obj.insert("ISSN".to_string(), json!(issn));
    }
    if let Some(url) = csl_field_str(csl, &["URL", "url"]) {
        obj.insert("url".to_string(), json!(url));
    }
    if let Some(abs) = csl_field_str(csl, &["abstract", "abstractNote"]) {
        obj.insert("abstractNote".to_string(), json!(abs));
    }
    if let Some(publisher) = csl_field_str(csl, &["publisher"]) {
        obj.insert("publisher".to_string(), json!(publisher));
    }

    // Merge tags from CSL keyword/tags and CLI/MCP extra_tags.
    let mut tag_seen = HashSet::new();
    let mut connector_tags = Vec::new();
    let mut push_tag = |raw: &str| {
        let t = raw.trim();
        if !t.is_empty() && tag_seen.insert(t.to_string()) {
            connector_tags.push(json!({ "tag": t }));
        }
    };
    if let Some(kw) = csl.get("keyword").and_then(Value::as_str) {
        for part in kw.split([',', ';']) {
            push_tag(part);
        }
    }
    if let Some(arr) = csl.get("tags").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                push_tag(s);
            } else if let Some(s) = item.get("tag").and_then(Value::as_str) {
                push_tag(s);
            }
        }
    }
    for t in extra_tags {
        push_tag(t);
    }
    if !connector_tags.is_empty() {
        obj.insert("tags".to_string(), Value::Array(connector_tags));
    }

    // Preserve note/extra and attach Citation Key when known.
    let mut extra_lines = Vec::new();
    if let Some(existing_extra) = csl_field_str(csl, &["extra", "note"]) {
        for line in existing_extra.lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                extra_lines.push(trimmed.to_string());
            }
        }
    }
    let has_citekey_line = extra_lines
        .iter()
        .any(|l| l.to_ascii_lowercase().starts_with("citation key:"));
    if !has_citekey_line {
        let citekey = csl_field_str(csl, &["citation-key"]).or_else(|| {
            let k = entry.key.trim();
            if k.is_empty()
                || ((k.starts_with("ris_") || k.starts_with("csl_"))
                    && !entry.uri.starts_with("urn:wordx:bibtex:"))
            {
                None
            } else {
                Some(k.to_string())
            }
        });
        if let Some(ck) = citekey {
            extra_lines.push(format!("Citation Key: {ck}"));
        }
    }
    if !extra_lines.is_empty() {
        obj.insert("extra".to_string(), json!(extra_lines.join("\n")));
    }

    Value::Object(obj)
}

fn normalize_doi(raw: &str) -> Option<String> {
    let cleaned = strip_doi_prefix(raw).trim().to_ascii_lowercase();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn entry_normalized_doi(entry: &BibEntry) -> Option<String> {
    csl_field_str(&entry.csl_json, &["DOI", "doi"]).and_then(|s| normalize_doi(&s))
}

fn normalize_title(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase())
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

fn entry_normalized_title_year(entry: &BibEntry) -> Option<(String, String)> {
    let title = if !entry.title.trim().is_empty() {
        entry.title.as_str()
    } else {
        entry
            .csl_json
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
    };
    let norm_title = normalize_title(title)?;
    let year = extract_4digit_year(&entry.year)
        .or_else(|| format_csl_date(entry).and_then(|d| extract_4digit_year(&d)))?;
    Some((norm_title, year))
}

fn deduplicate_entries(
    incoming: &[BibEntry],
    existing: &[BibEntry],
    skip_duplicates: bool,
) -> (Vec<BibEntry>, Vec<SkippedImportItem>) {
    if !skip_duplicates {
        return (incoming.to_vec(), Vec::new());
    }

    let mut seen_dois: HashMap<String, Option<String>> = HashMap::new();
    let mut seen_title_years: HashMap<(String, String), ExistingFingerprint> = HashMap::new();

    for ex in existing {
        let ex_doi = entry_normalized_doi(ex);
        let ex_key = if ex.key.trim().is_empty() {
            None
        } else {
            Some(ex.key.clone())
        };
        if let Some(ref doi) = ex_doi {
            seen_dois
                .entry(doi.clone())
                .or_insert_with(|| ex_key.clone());
        }
        if let Some(ty) = entry_normalized_title_year(ex) {
            seen_title_years.entry(ty).or_insert(ExistingFingerprint {
                key: ex_key,
                doi: ex_doi,
            });
        }
    }

    let mut accepted = Vec::new();
    let mut skipped = Vec::new();

    for entry in incoming {
        let doi = entry_normalized_doi(entry);
        let ty = entry_normalized_title_year(entry);

        if let Some(ref d) = doi {
            if let Some(matched) = seen_dois.get(d) {
                skipped.push(SkippedImportItem {
                    key: entry.key.clone(),
                    title: entry.title.clone(),
                    reason: "duplicate_doi".to_string(),
                    matched_existing_key: matched.clone(),
                });
                continue;
            }
        }

        if let Some(ref ty_key) = ty {
            if let Some(fp) = seen_title_years.get(ty_key) {
                let conflicting_dois = matches!((&doi, &fp.doi), (Some(a), Some(b)) if a != b);
                if !conflicting_dois {
                    skipped.push(SkippedImportItem {
                        key: entry.key.clone(),
                        title: entry.title.clone(),
                        reason: "duplicate_title_year".to_string(),
                        matched_existing_key: fp.key.clone(),
                    });
                    continue;
                }
            }
        }

        let self_key = if entry.key.trim().is_empty() {
            None
        } else {
            Some(entry.key.clone())
        };
        if let Some(d) = doi.clone() {
            seen_dois.entry(d).or_insert_with(|| self_key.clone());
        }
        if let Some(ty_key) = ty {
            seen_title_years
                .entry(ty_key)
                .or_insert(ExistingFingerprint { key: self_key, doi });
        }
        accepted.push(entry.clone());
    }

    (accepted, skipped)
}

fn next_session_id() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("wordx-{millis}-{}", generate_citation_id())
}

fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    for (idx, win) in buf.windows(4).enumerate() {
        if win == b"\r\n\r\n" {
            return Some((idx, idx + 4));
        }
    }
    for (idx, win) in buf.windows(2).enumerate() {
        if win == b"\n\n" {
            return Some((idx, idx + 2));
        }
    }
    None
}

fn decode_chunked_body(raw: &[u8]) -> Result<Vec<u8>, CiteError> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let mut line_end = None;
        for i in pos..raw.len() {
            if raw[i] == b'\n' {
                line_end = Some(i);
                break;
            }
        }
        let end = line_end.ok_or_else(|| {
            CiteError::Connector(
                "truncated chunked HTTP response from Zotero Connector".to_string(),
            )
        })?;
        let line_bytes = if end > pos && raw[end - 1] == b'\r' {
            &raw[pos..end - 1]
        } else {
            &raw[pos..end]
        };
        let line_str = std::str::from_utf8(line_bytes).map_err(|e| {
            CiteError::Connector(format!("non-UTF-8 chunk header from Zotero Connector: {e}"))
        })?;
        let hex_len = line_str.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_len, 16)
            .map_err(|e| CiteError::Connector(format!("invalid chunk size '{hex_len}': {e}")))?;
        pos = end + 1;
        if chunk_len == 0 {
            break;
        }
        if pos + chunk_len > raw.len() {
            return Err(CiteError::Connector(
                "incomplete HTTP chunk payload from Zotero Connector".to_string(),
            ));
        }
        out.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len;
        if pos + 2 <= raw.len() && &raw[pos..pos + 2] == b"\r\n" {
            pos += 2;
        } else if pos < raw.len() && raw[pos] == b'\n' {
            pos += 1;
        }
    }
    Ok(out)
}

fn connector_http_request(
    port: u16,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    extra_headers: &[(&str, &str)],
) -> Result<(u16, String), CiteError> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(CONNECT_TIMEOUT_MS))
        .map_err(|e| {
            CiteError::Connector(format!(
                "cannot reach Zotero Desktop Connector on http://127.0.0.1:{port} ({e}). Ensure Zotero Desktop is running (or pass --port / WORDX_ZOTERO_PORT)."
            ))
        })?;
    stream.set_read_timeout(Some(Duration::from_millis(IO_TIMEOUT_MS)))?;
    stream.set_write_timeout(Some(Duration::from_millis(IO_TIMEOUT_MS)))?;

    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nAccept: application/json\r\n"
    );
    for (k, v) in extra_headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(bytes) = body {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n\r\n", bytes.len()));
        stream.write_all(req.as_bytes())?;
        stream.write_all(bytes)?;
    } else {
        req.push_str("\r\n");
        stream.write_all(req.as_bytes())?;
    }
    stream.flush()?;

    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut hdr_info: Option<(usize, usize)> = None;
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut status_code: u16 = 0;

    loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        if hdr_info.is_none() {
            if let Some((hdr_end, body_start)) = find_header_end(&raw) {
                let hdr_str = std::str::from_utf8(&raw[..hdr_end]).map_err(|e| {
                    CiteError::Connector(format!(
                        "non-UTF-8 HTTP response header from Zotero Connector: {e}"
                    ))
                })?;
                let mut lines = hdr_str.lines();
                let status_line = lines.next().unwrap_or("");
                status_code = status_line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|s| s.parse::<u16>().ok())
                    .ok_or_else(|| {
                        CiteError::Connector(format!(
                            "malformed HTTP status line from Zotero Connector: '{status_line}'"
                        ))
                    })?;
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        let kl = k.trim().to_ascii_lowercase();
                        let vl = v.trim();
                        if kl == "content-length" {
                            content_length = vl.parse::<usize>().ok();
                        } else if kl == "transfer-encoding"
                            && vl.to_ascii_lowercase().contains("chunked")
                        {
                            is_chunked = true;
                        }
                    }
                }
                hdr_info = Some((hdr_end, body_start));
            }
        }
        if let Some((_, body_start)) = hdr_info {
            if let Some(len) = content_length {
                if raw.len() >= body_start + len {
                    break;
                }
            } else if is_chunked {
                let body_slice = &raw[body_start..];
                if body_slice.ends_with(b"0\r\n\r\n") || body_slice == b"0\r\n\r\n" {
                    break;
                }
            }
        }
    }

    let (_, body_start) = hdr_info.ok_or_else(|| {
        CiteError::Connector(format!(
            "empty or incomplete HTTP response from Zotero Connector on port {port}"
        ))
    })?;
    let body_raw = if let Some(len) = content_length {
        let end = (body_start + len).min(raw.len());
        raw[body_start..end].to_vec()
    } else if is_chunked {
        decode_chunked_body(&raw[body_start..])?
    } else {
        raw[body_start..].to_vec()
    };

    let body_text = std::str::from_utf8(&body_raw)
        .map_err(|e| {
            CiteError::Connector(format!(
                "non-UTF-8 HTTP response body from Zotero Connector: {e}"
            ))
        })?
        .to_string();
    Ok((status_code, body_text))
}

fn connector_ping(port: u16) -> Result<(), CiteError> {
    let (status, body) = connector_http_request(port, "GET", "/connector/ping", None, &[])?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(CiteError::Connector(format!(
            "Zotero Connector /connector/ping on port {port} returned HTTP {status}: {}",
            redact_home_path(body.trim())
        )))
    }
}

fn connector_get_selected_collection(
    port: u16,
) -> Result<Option<ZoteroConnectorCollection>, String> {
    let (status, body) = match connector_http_request(
        port,
        "POST",
        "/connector/getSelectedCollection",
        Some(b"{}"),
        &[],
    ) {
        Ok(res) => res,
        Err(e) => return Err(redact_home_path(&e.to_string())),
    };
    if !(200..300).contains(&status) {
        return Err(format!(
            "Zotero Connector /connector/getSelectedCollection returned HTTP {status}"
        ));
    }
    let val: Value = serde_json::from_str(&body)
        .map_err(|e| format!("failed to parse /connector/getSelectedCollection JSON: {e}"))?;
    Ok(Some(ZoteroConnectorCollection {
        id: val.get("id").and_then(Value::as_i64),
        key: val
            .get("key")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        name: val
            .get("name")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        library_id: val.get("libraryID").and_then(Value::as_i64),
        library_name: val
            .get("libraryName")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        targets: val
            .get("targets")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
    }))
}

fn find_collection_target_id_recursive(targets: &[Value], wanted_lower: &str) -> Option<String> {
    for target in targets {
        let name_matches = target
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|n| n.trim().to_ascii_lowercase() == wanted_lower);
        let id_str = target.get("id").and_then(csl_scalar_string);
        let id_matches = id_str
            .as_deref()
            .is_some_and(|id| id.trim().to_ascii_lowercase() == wanted_lower);
        if name_matches || id_matches {
            if let Some(id) = id_str {
                return Some(id);
            }
        }
        if let Some(children) = target.get("children").and_then(Value::as_array) {
            if let Some(found) = find_collection_target_id_recursive(children, wanted_lower) {
                return Some(found);
            }
        }
    }
    None
}

fn resolve_collection_target(
    active: Option<&ZoteroConnectorCollection>,
    wanted: &str,
) -> Option<String> {
    let wanted_lower = wanted.trim().to_ascii_lowercase();
    if wanted_lower.is_empty() {
        return None;
    }
    let col = active?;
    if let Some(found) = find_collection_target_id_recursive(&col.targets, &wanted_lower) {
        return Some(found);
    }
    if col
        .name
        .as_deref()
        .is_some_and(|n| n.trim().to_ascii_lowercase() == wanted_lower)
        || col
            .key
            .as_deref()
            .is_some_and(|k| k.trim().to_ascii_lowercase() == wanted_lower)
    {
        if let Some(id) = col.id {
            return Some(format!("C{id}"));
        }
    }
    None
}

fn connector_save_items_batch(port: u16, batch: &[Value]) -> Result<String, CiteError> {
    let mut attempts = 0usize;
    loop {
        let session_id = next_session_id();
        let payload = json!({
            "sessionID": session_id,
            "uri": "https://wordx.local/import",
            "items": batch,
        });
        let bytes = serde_json::to_vec(&payload)?;
        let (status, body) = connector_http_request(
            port,
            "POST",
            "/connector/saveItems",
            Some(&bytes),
            &[("X-Zotero-Connector-API-Version", "3")],
        )?;
        if matches!(status, 200 | 201 | 204) {
            return Ok(session_id);
        }
        let is_session_exists = status == 409 || body.contains("SESSION_EXISTS");
        if is_session_exists && attempts < MAX_SESSION_RETRY {
            attempts += 1;
            continue;
        }
        return Err(CiteError::Connector(format!(
            "Zotero Connector /connector/saveItems failed with HTTP {status}: {}",
            redact_home_path(body.trim())
        )));
    }
}

fn connector_update_session(
    port: u16,
    session_id: &str,
    target: Option<&str>,
    tags: &[String],
) -> Result<(), CiteError> {
    let mut map = Map::new();
    map.insert("sessionID".to_string(), json!(session_id));
    if let Some(t) = target.filter(|s| !s.trim().is_empty()) {
        map.insert("target".to_string(), json!(t));
    }
    if !tags.is_empty() {
        map.insert("tags".to_string(), json!(tags));
    }
    let bytes = serde_json::to_vec(&Value::Object(map))?;
    let (status, body) = connector_http_request(
        port,
        "POST",
        "/connector/updateSession",
        Some(&bytes),
        &[("X-Zotero-Connector-API-Version", "3")],
    )?;
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(CiteError::Connector(format!(
            "Zotero Connector /connector/updateSession failed with HTTP {status}: {}",
            redact_home_path(body.trim())
        )))
    }
}

/// Imports entries from `.bib`, `.ris`, or CSL-JSON `.json` files into a running
/// local Zotero Desktop instance via its HTTP Connector API (`127.0.0.1:<port>`),
/// deduplicating against `zotero.sqlite` (when available) and within the batch.
pub fn import_bib_files_to_zotero(
    files: &[PathBuf],
    opts: &ZoteroImportOptions,
) -> Result<ZoteroImportReport, CiteError> {
    if files.is_empty() {
        return Err(CiteError::EmptyEntries);
    }

    let port = resolve_zotero_port(opts.port);
    let mut parsed_entries = Vec::new();
    for path in files {
        let backend = BibFileBackend::open(path).map_err(|e| match e {
            CiteError::Io(io_err) => CiteError::BibParse(format!(
                "failed to open bibliography file '{}': {io_err}",
                redact_path_display(path)
            )),
            other => CiteError::BibParse(redact_home_path(&other.to_string())),
        })?;
        parsed_entries.extend(backend.entries().iter().cloned());
    }
    let total_parsed = parsed_entries.len();

    let mut warnings = Vec::new();
    let mut existing_entries = Vec::new();
    let mut sqlite_db = None;

    if opts.skip_duplicates {
        match ZoteroSqliteBackend::discover_and_open(opts.db.as_deref(), opts.config_db.as_deref())
        {
            Ok(backend) => {
                sqlite_db = Some(redact_path_display(backend.db_path()));
                existing_entries = backend.all_citable_entries()?;
            }
            Err(e) => {
                let redacted_err = redact_home_path(&e.to_string());
                if opts.db.is_some() {
                    return Err(CiteError::BibParse(redacted_err));
                }
                warnings.push(format!(
                    "Zotero SQLite database not accessible for pre-import deduplication ({redacted_err}); checking intra-batch duplicates only"
                ));
            }
        }
    }

    let (to_import, skipped_items) =
        deduplicate_entries(&parsed_entries, &existing_entries, opts.skip_duplicates);
    let connector_items: Vec<Value> = to_import
        .iter()
        .map(|e| bib_entry_to_connector_item_with_options(e, &opts.tags, opts.split_cjk_names))
        .collect();
    let imported_titles: Vec<String> = to_import.iter().map(|e| e.title.clone()).collect();
    let skipped_count = skipped_items.len();

    if opts.dry_run || connector_items.is_empty() {
        return Ok(ZoteroImportReport {
            port,
            total_parsed,
            imported_count: if opts.dry_run {
                connector_items.len()
            } else {
                0
            },
            skipped_count,
            skipped_items,
            imported_titles,
            session_ids: Vec::new(),
            collection: opts.collection.clone(),
            tags: opts.tags.clone(),
            active_collection: None,
            sqlite_db,
            dry_run: opts.dry_run,
            warnings,
        });
    }

    connector_ping(port)?;
    let active_collection = match connector_get_selected_collection(port) {
        Ok(col) => col,
        Err(w) => {
            warnings.push(w);
            None
        }
    };

    let target_collection_id = match opts.collection.as_deref() {
        Some(col_name) => match resolve_collection_target(active_collection.as_ref(), col_name) {
            Some(tid) => Some(tid),
            None => {
                warnings.push(format!(
                    "collection '{col_name}' was not listed in /connector/getSelectedCollection targets; passing collection name directly to updateSession"
                ));
                Some(col_name.to_string())
            }
        },
        None => None,
    };

    let mut session_ids = Vec::new();
    for batch in connector_items.chunks(DEFAULT_CONNECTOR_BATCH_SIZE) {
        let session_id = connector_save_items_batch(port, batch)?;
        if target_collection_id.is_some() || !opts.tags.is_empty() {
            connector_update_session(
                port,
                &session_id,
                target_collection_id.as_deref(),
                &opts.tags,
            )?;
        }
        session_ids.push(session_id);
    }

    Ok(ZoteroImportReport {
        port,
        total_parsed,
        imported_count: connector_items.len(),
        skipped_count,
        skipped_items,
        imported_titles,
        session_ids,
        collection: opts.collection.clone(),
        tags: opts.tags.clone(),
        active_collection,
        sqlite_db,
        dry_run: false,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bib_file::{parse_bibtex, parse_csl_json, parse_ris};
    use rusqlite::Connection;
    use std::fs;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    fn make_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "wordx_zotero_import_{tag}_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn create_dedup_sqlite_db(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "
            CREATE TABLE version (schema TEXT PRIMARY KEY, version INT NOT NULL);
            INSERT INTO version VALUES ('userdata', 120);
            CREATE TABLE settings (setting TEXT NOT NULL, key TEXT NOT NULL, value);
            INSERT INTO settings VALUES ('account', 'userID', 12345678);

            CREATE TABLE itemTypes (itemTypeID INTEGER PRIMARY KEY, typeName TEXT);
            INSERT INTO itemTypes VALUES (1, 'journalArticle');

            CREATE TABLE items (
                itemID INTEGER PRIMARY KEY,
                itemTypeID INT NOT NULL,
                dateAdded TEXT,
                dateModified TEXT,
                key TEXT NOT NULL
            );
            INSERT INTO items VALUES
                (10, 1, '2025-01-01', '2026-01-02', 'EXISTDOI'),
                (11, 1, '2025-01-01', '2026-01-03', 'EXISTTY1'),
                (12, 1, '2025-01-01', '2026-01-04', 'TRASHED1');

            CREATE TABLE deletedItems (itemID INTEGER PRIMARY KEY);
            INSERT INTO deletedItems VALUES (12);

            CREATE TABLE fieldsCombined (fieldID INTEGER PRIMARY KEY, fieldName TEXT);
            INSERT INTO fieldsCombined VALUES (1, 'title'), (2, 'date'), (3, 'DOI');

            CREATE TABLE itemDataValues (valueID INTEGER PRIMARY KEY, value);
            INSERT INTO itemDataValues VALUES
                (101, 'Tropical Adaptive Mesh Contraction Under Aerosols'),
                (102, '2020'),
                (103, '10.1038/ngeo1924'),
                (201, 'Monsoon Shifts: Past and Future'),
                (202, '2021-05-01'),
                (301, 'Deleted Item That Can Be Reimported'),
                (302, '2019');

            CREATE TABLE itemData (itemID INT, fieldID INT, valueID INT);
            INSERT INTO itemData VALUES
                (10, 1, 101), (10, 2, 102), (10, 3, 103),
                (11, 1, 201), (11, 2, 202),
                (12, 1, 301), (12, 2, 302);

            CREATE TABLE creatorTypes (creatorTypeID INTEGER PRIMARY KEY, creatorType TEXT);
            INSERT INTO creatorTypes VALUES (1, 'author');
            CREATE TABLE creators (creatorID INTEGER PRIMARY KEY, firstName TEXT, lastName TEXT, fieldMode INT);
            INSERT INTO creators VALUES (1, 'Jane', 'Doe', 0);
            CREATE TABLE itemCreators (itemID INT, creatorID INT, creatorTypeID INT, orderIndex INT);
            INSERT INTO itemCreators VALUES (10, 1, 1, 0), (11, 1, 1, 0), (12, 1, 1, 0);
            ",
        )
        .unwrap();
    }

    #[derive(Debug, Clone)]
    struct RecordedHttpRequest {
        method: String,
        path: String,
        headers: HashMap<String, String>,
        body: String,
    }

    fn read_http_request(stream: &mut TcpStream) -> RecordedHttpRequest {
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let mut hdr_end_opt = None;
        let mut content_len = 0usize;
        loop {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if hdr_end_opt.is_none() {
                if let Some((hdr_end, body_start)) = find_header_end(&raw) {
                    let hdr_str = std::str::from_utf8(&raw[..hdr_end]).unwrap();
                    for line in hdr_str.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.trim().eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse::<usize>().unwrap_or(0);
                            }
                        }
                    }
                    hdr_end_opt = Some((hdr_end, body_start));
                }
            }
            if let Some((_, body_start)) = hdr_end_opt {
                if raw.len() >= body_start + content_len {
                    break;
                }
            }
        }
        let (hdr_end, body_start) = hdr_end_opt.unwrap();
        let hdr_str = std::str::from_utf8(&raw[..hdr_end]).unwrap();
        let mut lines = hdr_str.lines();
        let req_line = lines.next().unwrap();
        let mut parts = req_line.split_whitespace();
        let method = parts.next().unwrap().to_string();
        let path = parts.next().unwrap().to_string();
        let mut headers = HashMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        let body_end = (body_start + content_len).min(raw.len());
        let body = std::str::from_utf8(&raw[body_start..body_end])
            .unwrap()
            .to_string();
        RecordedHttpRequest {
            method,
            path,
            headers,
            body,
        }
    }

    #[test]
    fn maps_bib_ris_and_csl_json_entries_to_zotero_connector_items() {
        let bib = r#"
@article{Smith2020Adaptive,
  author = {Smith, Alice and Polvani, Lorenzo M.},
  title = {Human-induced weakening of the Northern Hemisphere adaptive mesh},
  journal = {Nature Climate Change},
  shortjournal = {Nat. Clim. Chang.},
  year = {2020},
  volume = {10},
  number = {4},
  pages = {310-315},
  doi = {https://doi.org/10.1038/s41558-020-0001-x},
  url = {https://example.org/smith2020}
}
"#;
        let bib_entries = parse_bibtex(bib).unwrap();
        assert_eq!(bib_entries.len(), 1);
        let mapped_bib =
            bib_entry_to_connector_item(&bib_entries[0], &["adaptive-mesh".to_string()]);
        assert_eq!(mapped_bib["itemType"], "journalArticle");
        assert_eq!(
            mapped_bib["title"],
            "Human-induced weakening of the Northern Hemisphere adaptive mesh"
        );
        assert_eq!(mapped_bib["creators"][0]["firstName"], "Alice");
        assert_eq!(mapped_bib["creators"][0]["lastName"], "Smith");
        assert_eq!(mapped_bib["publicationTitle"], "Nature Climate Change");
        assert_eq!(mapped_bib["journalAbbreviation"], "Nat. Clim. Chang.");
        assert_eq!(mapped_bib["volume"], "10");
        assert_eq!(mapped_bib["issue"], "4");
        assert_eq!(mapped_bib["pages"], "310-315");
        assert_eq!(mapped_bib["date"], "2020");
        assert_eq!(mapped_bib["DOI"], "10.1038/s41558-020-0001-x");
        assert_eq!(mapped_bib["url"], "https://example.org/smith2020");
        assert_eq!(mapped_bib["tags"][0]["tag"], "adaptive-mesh");
        assert!(
            mapped_bib["extra"]
                .as_str()
                .unwrap()
                .contains("Citation Key: Smith2020Adaptive")
        );

        let ris = "TY  - BOOK\nTI  - Atmospheric Dynamics\nAU  - Held, Isaac M.\nPY  - 2019\nPB  - Princeton Press\nER  -\n";
        let ris_entries = parse_ris(ris).unwrap();
        let mapped_ris = bib_entry_to_connector_item(&ris_entries[0], &[]);
        assert_eq!(mapped_ris["itemType"], "book");
        assert_eq!(mapped_ris["title"], "Atmospheric Dynamics");
        assert_eq!(mapped_ris["creators"][0]["lastName"], "Held");
        assert_eq!(mapped_ris["publisher"], "Princeton Press");
        assert_eq!(mapped_ris["date"], "2019");

        let csl = r#"[{
            "id": "IPCC2021",
            "citation-key": "IPCC2021AR6",
            "type": "report",
            "title": "Climate Change 2021",
            "author": [{ "literal": "Intergovernmental Panel on Climate Change" }],
            "issued": { "date-parts": [[2021, 8, 9]] },
            "ISBN": "978-1-009-15789-6",
            "ISSN": "2072-7925",
            "abstract": "Physical Science Basis",
            "keyword": "climate, assessment"
        }]"#;
        let csl_entries = parse_csl_json(csl).unwrap();
        let mapped_csl = bib_entry_to_connector_item(&csl_entries[0], &[]);
        assert_eq!(mapped_csl["itemType"], "report");
        assert_eq!(
            mapped_csl["creators"][0]["name"],
            "Intergovernmental Panel on Climate Change"
        );
        assert_eq!(mapped_csl["date"], "2021-08-09");
        assert_eq!(mapped_csl["ISBN"], "978-1-009-15789-6");
        assert_eq!(mapped_csl["ISSN"], "2072-7925");
        assert_eq!(mapped_csl["abstractNote"], "Physical Science Basis");
        assert_eq!(mapped_csl["tags"].as_array().unwrap().len(), 2);
        assert!(
            mapped_csl["extra"]
                .as_str()
                .unwrap()
                .contains("Citation Key: IPCC2021AR6")
        );
    }

    #[test]
    fn deduplicates_against_sqlite_and_within_batch_by_doi_and_title_year() {
        let dir = make_temp_dir("dedup");
        let db_path = dir.join("zotero.sqlite");
        create_dedup_sqlite_db(&db_path);

        let bib_path = dir.join("refs.bib");
        fs::write(
            &bib_path,
            r#"
@article{DupDoi,
  author = {Frierson, Dargan},
  title = {Completely Different Title},
  year = {2013},
  doi = {https://doi.org/10.1038/NGEO1924}
}
@article{DupTitleYear,
  author = {Smith, Alex},
  title = {Monsoon Shifts - Past and Future!},
  year = {2021}
}
@article{DeletedReimport,
  author = {Lee, Mina},
  title = {Deleted Item That Can Be Reimported},
  year = {2019}
}
@article{BrandNewOne,
  author = {Chen, Wei},
  title = {Novel Solver Feedback},
  year = {2024},
  doi = {10.1175/JCLI-D-24-0001.1}
}
@article{IntraBatchDup,
  author = {Chen, Wei},
  title = {Novel Solver Feedback Duplicate Copy},
  year = {2024},
  doi = {https://doi.org/10.1175/jcli-d-24-0001.1}
}
"#,
        )
        .unwrap();

        let opts = ZoteroImportOptions {
            db: Some(db_path),
            dry_run: true,
            ..Default::default()
        };
        let report = import_bib_files_to_zotero(&[bib_path], &opts).unwrap();
        assert_eq!(report.total_parsed, 5);
        assert_eq!(report.imported_count, 2);
        assert_eq!(report.skipped_count, 3);
        assert_eq!(
            report.imported_titles,
            vec![
                "Deleted Item That Can Be Reimported",
                "Novel Solver Feedback"
            ]
        );
        assert_eq!(report.skipped_items[0].key, "DupDoi");
        assert_eq!(report.skipped_items[0].reason, "duplicate_doi");
        assert_eq!(
            report.skipped_items[0].matched_existing_key.as_deref(),
            Some("EXISTDOI")
        );
        assert_eq!(report.skipped_items[1].key, "DupTitleYear");
        assert_eq!(report.skipped_items[1].reason, "duplicate_title_year");
        assert_eq!(
            report.skipped_items[1].matched_existing_key.as_deref(),
            Some("EXISTTY1")
        );
        assert_eq!(report.skipped_items[2].key, "IntraBatchDup");
        assert_eq!(report.skipped_items[2].reason, "duplicate_doi");
        assert_eq!(
            report.skipped_items[2].matched_existing_key.as_deref(),
            Some("BrandNewOne")
        );
        assert!(report.dry_run);
        assert!(report.session_ids.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn connector_roundtrip_ping_collection_save_and_update_session() {
        let dir = make_temp_dir("http_mock");
        let db_path = dir.join("zotero.sqlite");
        create_dedup_sqlite_db(&db_path);

        // Create 52 unique entries in BibTeX to verify batching at 50 items/session + SESSION_EXISTS retry.
        let mut bib = String::new();
        for idx in 1..=52 {
            bib.push_str(&format!(
                "@article{{BatchKey{idx},\n  author = {{Author{idx}, Test}},\n  title = {{Paper Number {idx}}},\n  journal = {{J. Climate}},\n  year = {{2024}},\n  doi = {{10.1000/batch.{idx}}}\n}}\n"
            ));
        }
        let bib_path = dir.join("batch52.bib");
        fs::write(&bib_path, &bib).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let recorded: Arc<Mutex<Vec<RecordedHttpRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded_srv = Arc::clone(&recorded);

        // Expect: 1 ping + 1 getSelectedCollection + 3 saveItems (1st returns 409 SESSION_EXISTS, 2nd succeeds for batch1, 3rd succeeds for batch2) + 2 updateSession = 7 HTTP calls.
        let handle = thread::spawn(move || {
            let mut save_attempts = 0usize;
            for _ in 0..7 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_request(&mut stream);
                let (status_line, resp_body) = match (req.method.as_str(), req.path.as_str()) {
                    ("GET", "/connector/ping") => (
                        "HTTP/1.1 200 OK",
                        r#"{"prefs":{"automaticSnapshots":true}}"#.to_string(),
                    ),
                    ("POST", "/connector/getSelectedCollection") => (
                        "HTTP/1.1 200 OK",
                        json!({
                            "id": 7,
                            "key": "COLROOT1",
                            "name": "Adaptive Paper",
                            "libraryID": 1,
                            "libraryName": "My Library",
                            "targets": [
                                { "id": "C7", "name": "Adaptive Paper", "children": [] },
                                { "id": "C8", "name": "Other", "children": [] }
                            ]
                        })
                        .to_string(),
                    ),
                    ("POST", "/connector/saveItems") => {
                        save_attempts += 1;
                        if save_attempts == 1 {
                            ("HTTP/1.1 409 Conflict", "SESSION_EXISTS".to_string())
                        } else {
                            ("HTTP/1.1 201 Created", "[]".to_string())
                        }
                    }
                    ("POST", "/connector/updateSession") => ("HTTP/1.1 200 OK", "{}".to_string()),
                    other => (
                        "HTTP/1.1 404 Not Found",
                        format!("unexpected request: {other:?}"),
                    ),
                };
                recorded_srv.lock().unwrap().push(req);
                let resp = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });

        let opts = ZoteroImportOptions {
            collection: Some("Adaptive Paper".to_string()),
            tags: vec!["dataset-a".to_string(), "adaptive".to_string()],
            db: Some(db_path),
            port: Some(port),
            skip_duplicates: true,
            dry_run: false,
            ..Default::default()
        };
        let report = import_bib_files_to_zotero(&[bib_path], &opts).unwrap();
        handle.join().unwrap();

        assert_eq!(report.port, port);
        assert_eq!(report.total_parsed, 52);
        assert_eq!(report.imported_count, 52);
        assert_eq!(report.skipped_count, 0);
        assert_eq!(report.session_ids.len(), 2);
        assert_eq!(
            report
                .active_collection
                .as_ref()
                .and_then(|c| c.name.as_deref()),
            Some("Adaptive Paper")
        );

        let reqs = recorded.lock().unwrap();
        assert_eq!(reqs.len(), 7);
        assert_eq!(reqs[0].path, "/connector/ping");
        assert_eq!(reqs[1].path, "/connector/getSelectedCollection");
        // Verify batch sizes (50 then 2) and API header
        let save_reqs: Vec<&RecordedHttpRequest> = reqs
            .iter()
            .filter(|r| r.path == "/connector/saveItems")
            .collect();
        assert_eq!(save_reqs.len(), 3);
        assert_eq!(
            save_reqs[1]
                .headers
                .get("x-zotero-connector-api-version")
                .map(String::as_str),
            Some("3")
        );
        let batch1: Value = serde_json::from_str(&save_reqs[1].body).unwrap();
        let batch2: Value = serde_json::from_str(&save_reqs[2].body).unwrap();
        assert_eq!(batch1["items"].as_array().unwrap().len(), 50);
        assert_eq!(batch2["items"].as_array().unwrap().len(), 2);

        let update_reqs: Vec<&RecordedHttpRequest> = reqs
            .iter()
            .filter(|r| r.path == "/connector/updateSession")
            .collect();
        assert_eq!(update_reqs.len(), 2);
        let upd1: Value = serde_json::from_str(&update_reqs[0].body).unwrap();
        assert_eq!(upd1["target"], "C7");
        assert_eq!(upd1["tags"], json!(["dataset-a", "adaptive"]));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_port_returns_clear_error_and_redacts_home_paths() {
        let dir = make_temp_dir("offline");
        let bib_path = dir.join("single.bib");
        fs::write(
            &bib_path,
            "@article{K1, author={Doe, J.}, title={Test}, year={2024}}\n",
        )
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_port = listener.local_addr().unwrap().port();
        drop(listener);

        let opts = ZoteroImportOptions {
            port: Some(closed_port),
            skip_duplicates: false,
            dry_run: false,
            ..Default::default()
        };
        let err = import_bib_files_to_zotero(&[bib_path], &opts)
            .unwrap_err()
            .to_string();
        assert!(err.contains(&closed_port.to_string()));
        assert!(err.contains("Zotero Desktop"));

        assert_eq!(
            redact_home_with("/home/alice/Zotero/zotero.sqlite", Some("/home/alice/")),
            "~/Zotero/zotero.sqlite"
        );
        assert_eq!(
            redact_home_with(r"C:\Users\bob\Zotero\zotero.sqlite", Some(r"C:\Users\bob")),
            r"~\Zotero\zotero.sqlite"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cjk_unsplit_creators_emit_single_field_or_split_without_splitting_institutions() {
        let csl = r#"[{
            "id": "CJK2025",
            "type": "article-journal",
            "title": "中文作者规范化测试",
            "author": [
                { "family": "张三" },
                { "family": "李四", "given": "" },
                { "family": "欧阳明" },
                { "family": "司马迁" },
                { "family": "上官婉儿" },
                { "family": "诸葛亮" },
                { "family": "东方朔" },
                { "family": "清华大学" },
                { "family": "气象局" },
                { "family": "编辑部" },
                { "family": "Wang", "given": "Wei" }
            ],
            "editor": [
                { "literal": "欧阳震华" },
                { "literal": "人民出版社" }
            ],
            "issued": { "date-parts": [[2025]] }
        }]"#;
        let entries = parse_csl_json(csl).unwrap();
        assert_eq!(entries.len(), 1);

        // Default (split_cjk_names = false): single-field {"name": ...}, never {"firstName": "", "lastName": ...}
        let unsplit = bib_entry_to_connector_item(&entries[0], &[]);
        let creators_unsplit = unsplit["creators"].as_array().unwrap();
        assert_eq!(
            creators_unsplit[0],
            json!({ "creatorType": "author", "name": "张三" })
        );
        assert_eq!(
            creators_unsplit[1],
            json!({ "creatorType": "author", "name": "李四" })
        );
        assert_eq!(
            creators_unsplit[2],
            json!({ "creatorType": "author", "name": "欧阳明" })
        );
        assert_eq!(
            creators_unsplit[7],
            json!({ "creatorType": "author", "name": "清华大学" })
        );
        assert_eq!(
            creators_unsplit[8],
            json!({ "creatorType": "author", "name": "气象局" })
        );
        assert_eq!(
            creators_unsplit[9],
            json!({ "creatorType": "author", "name": "编辑部" })
        );
        assert_eq!(
            creators_unsplit[10],
            json!({ "creatorType": "author", "firstName": "Wei", "lastName": "Wang" })
        );
        assert_eq!(
            creators_unsplit[11],
            json!({ "creatorType": "editor", "name": "欧阳震华" })
        );
        assert_eq!(
            creators_unsplit[12],
            json!({ "creatorType": "editor", "name": "人民出版社" })
        );

        // Opt-in split_cjk_names = true: 1-char & compound Chinese surnames split; institutions untouched.
        let split = bib_entry_to_connector_item_with_options(&entries[0], &[], true);
        let creators_split = split["creators"].as_array().unwrap();
        assert_eq!(
            creators_split[0],
            json!({ "creatorType": "author", "firstName": "三", "lastName": "张" })
        );
        assert_eq!(
            creators_split[1],
            json!({ "creatorType": "author", "firstName": "四", "lastName": "李" })
        );
        assert_eq!(
            creators_split[2],
            json!({ "creatorType": "author", "firstName": "明", "lastName": "欧阳" })
        );
        assert_eq!(
            creators_split[3],
            json!({ "creatorType": "author", "firstName": "迁", "lastName": "司马" })
        );
        assert_eq!(
            creators_split[4],
            json!({ "creatorType": "author", "firstName": "婉儿", "lastName": "上官" })
        );
        assert_eq!(
            creators_split[5],
            json!({ "creatorType": "author", "firstName": "亮", "lastName": "诸葛" })
        );
        assert_eq!(
            creators_split[6],
            json!({ "creatorType": "author", "firstName": "朔", "lastName": "东方" })
        );
        assert_eq!(
            creators_split[7],
            json!({ "creatorType": "author", "name": "清华大学" })
        );
        assert_eq!(
            creators_split[8],
            json!({ "creatorType": "author", "name": "气象局" })
        );
        assert_eq!(
            creators_split[9],
            json!({ "creatorType": "author", "name": "编辑部" })
        );
        assert_eq!(
            creators_split[10],
            json!({ "creatorType": "author", "firstName": "Wei", "lastName": "Wang" })
        );
        assert_eq!(
            creators_split[11],
            json!({ "creatorType": "editor", "firstName": "震华", "lastName": "欧阳" })
        );
        assert_eq!(
            creators_split[12],
            json!({ "creatorType": "editor", "name": "人民出版社" })
        );

        // Fallback first_author entry without CSL author array
        let fallback_entry = BibEntry {
            key: "FB1".to_string(),
            uri: "urn:wordx:test:FB1".to_string(),
            title: "Fallback CJK Author".to_string(),
            first_author: "欧阳明".to_string(),
            year: "2025".to_string(),
            csl_json: json!({ "type": "article-journal", "title": "Fallback CJK Author" }),
        };
        let fb_unsplit = bib_entry_to_connector_item(&fallback_entry, &[]);
        assert_eq!(
            fb_unsplit["creators"][0],
            json!({ "creatorType": "author", "name": "欧阳明" })
        );
        let fb_split = bib_entry_to_connector_item_with_options(&fallback_entry, &[], true);
        assert_eq!(
            fb_split["creators"][0],
            json!({ "creatorType": "author", "firstName": "明", "lastName": "欧阳" })
        );
    }

    #[test]
    fn import_with_split_cjk_names_sends_split_creators_and_excludes_institutions() {
        let dir = make_temp_dir("cjk_http");
        let ris_path = dir.join("cjk_refs.ris");
        fs::write(
            &ris_path,
            "TY  - JOUR\nTI  - 学术排版测试\nAU  - 张三\nAU  - 欧阳明\nAU  - 信息中心\nAU  - 水利部\nAU  - 环保署\nAU  - 中科院\nAU  - 某协会\nAU  - 某公司\nAU  - 某银行\nAU  - 科学研究院\nPY  - 2025\nER  -\n",
        )
        .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let recorded: Arc<Mutex<Vec<RecordedHttpRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let recorded_srv = Arc::clone(&recorded);

        let handle = thread::spawn(move || {
            for _ in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_request(&mut stream);
                let (status_line, resp_body) = match (req.method.as_str(), req.path.as_str()) {
                    ("GET", "/connector/ping") => (
                        "HTTP/1.1 200 OK",
                        r#"{"prefs":{"automaticSnapshots":true}}"#.to_string(),
                    ),
                    ("POST", "/connector/getSelectedCollection") => (
                        "HTTP/1.1 200 OK",
                        json!({ "id": 1, "key": "COL1", "name": "My Library", "targets": [] })
                            .to_string(),
                    ),
                    ("POST", "/connector/saveItems") => ("HTTP/1.1 201 Created", "[]".to_string()),
                    other => ("HTTP/1.1 404 Not Found", format!("unexpected: {other:?}")),
                };
                recorded_srv.lock().unwrap().push(req);
                let resp = format!(
                    "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
                stream.flush().unwrap();
            }
        });

        let opts = ZoteroImportOptions {
            port: Some(port),
            skip_duplicates: false,
            dry_run: false,
            split_cjk_names: true,
            ..Default::default()
        };
        let rep = import_bib_files_to_zotero(&[ris_path], &opts).unwrap();
        handle.join().unwrap();
        assert_eq!(rep.imported_count, 1);

        let reqs = recorded.lock().unwrap();
        let save_req = reqs
            .iter()
            .find(|r| r.path == "/connector/saveItems")
            .unwrap();
        let body: Value = serde_json::from_str(&save_req.body).unwrap();
        let creators = body["items"][0]["creators"].as_array().unwrap();
        assert_eq!(
            creators[0],
            json!({ "creatorType": "author", "firstName": "三", "lastName": "张" })
        );
        assert_eq!(
            creators[1],
            json!({ "creatorType": "author", "firstName": "明", "lastName": "欧阳" })
        );
        for inst in &creators[2..] {
            assert!(
                inst.get("name").is_some(),
                "institutional author should remain single-field: {inst}"
            );
            assert!(inst.get("firstName").is_none());
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
