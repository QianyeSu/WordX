use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use wordx_span::RunStyle;

use crate::CiteError;
use crate::backend::{
    BibEntry, CitationBackend, CitationInsertMode, EndnoteTempBuilder, ZoteroLiveBuilder,
    ZoteroPlaceholderBackend, generate_citation_id,
};

/// File-based citation backend supporting BibTeX (`.bib`), RIS (`.ris`), and CSL-JSON (`.json`)
/// files exported from Zotero, Better BibTeX, EndNote, NoteExpress, Mendeley, or CNKI.
#[derive(Debug, Clone)]
pub struct BibFileBackend {
    path: PathBuf,
    entries: Vec<BibEntry>,
}

impl BibFileBackend {
    /// Opens and parses a `.bib`, `.ris`, or CSL-JSON (`.json`) bibliography file (read-only).
    pub fn open(path: &Path) -> Result<Self, CiteError> {
        let raw = wordx_span::read_text_file_bom_aware(path)?;
        let trimmed = raw.trim_start_matches('\u{FEFF}').trim_start();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let is_json = ext.eq_ignore_ascii_case("json")
            || trimmed.starts_with('[')
            || trimmed.starts_with('{');
        let is_ris = !is_json && (ext.eq_ignore_ascii_case("ris") || trimmed.starts_with("TY  -"));

        let entries = if is_json {
            parse_csl_json(&raw)?
        } else if is_ris {
            parse_ris(&raw)?
        } else {
            parse_bibtex(&raw)?
        };
        Ok(Self {
            path: path.to_path_buf(),
            entries,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn entries(&self) -> &[BibEntry] {
        &self.entries
    }

    /// Searches loaded entries with case-insensitive multi-token matching.
    pub fn search_entries(&self, query: &str, limit: usize) -> Vec<BibEntry> {
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(|t| t.to_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let effective_limit = limit.max(1);
        let mut out = Vec::new();
        for entry in &self.entries {
            if tokens.is_empty() || entry_matches_tokens(entry, &tokens) {
                out.push(entry.clone());
                if out.len() >= effective_limit {
                    break;
                }
            }
        }
        out
    }

    /// Resolves exact citation keys or `@citekey` aliases (preserving caller order).
    pub fn get_by_keys(&self, keys: &[&str]) -> Result<Vec<BibEntry>, CiteError> {
        let mut out = Vec::with_capacity(keys.len());
        for &raw in keys {
            let trimmed = raw.trim();
            let k = trimmed.strip_prefix('@').unwrap_or(trimmed).trim();
            if k.is_empty() {
                continue;
            }
            let found = self
                .entries
                .iter()
                .find(|e| {
                    e.key == k
                        || e.uri == trimmed
                        || e.csl_json
                            .get("citation-key")
                            .and_then(|v| v.as_str())
                            .is_some_and(|ck| ck == k)
                })
                .cloned()
                .ok_or_else(|| CiteError::ItemKeyNotFound(k.to_string()))?;
            out.push(found);
        }
        if out.is_empty() {
            return Err(CiteError::EmptyEntries);
        }
        Ok(out)
    }
}

impl CitationBackend for BibFileBackend {
    fn name(&self) -> &'static str {
        "bib-file"
    }

    fn search(&self, query: &str, limit: usize) -> Result<Vec<BibEntry>, CiteError> {
        Ok(self.search_entries(query, limit))
    }

    fn render_citation_xml(
        &self,
        entries: &[BibEntry],
        display_label: &str,
        mode: CitationInsertMode,
    ) -> Result<String, CiteError> {
        match mode {
            CitationInsertMode::Live => {
                let cid = generate_citation_id();
                let label = if !display_label.trim().is_empty() {
                    display_label.to_string()
                } else {
                    format!(
                        "[{}]",
                        entries
                            .iter()
                            .map(|e| format!("{} {}", e.first_author, e.year))
                            .collect::<Vec<_>>()
                            .join("; ")
                    )
                };
                ZoteroLiveBuilder::build_field_xml(&cid, entries, &label, true)
            }
            CitationInsertMode::Placeholder => {
                ZoteroPlaceholderBackend.render_citation_xml(entries, display_label, mode)
            }
            CitationInsertMode::EndnoteTemp => {
                EndnoteTempBuilder::build_temp_xml_styled(entries, &RunStyle::default())
            }
        }
    }
}

fn entry_matches_tokens(entry: &BibEntry, tokens: &[String]) -> bool {
    tokens
        .iter()
        .all(|tok| entry_matches_single_token(entry, tok.as_str()))
}

fn entry_matches_single_token(entry: &BibEntry, tok_lower: &str) -> bool {
    if contains_ci(&entry.key, tok_lower)
        || contains_ci(&entry.first_author, tok_lower)
        || contains_ci(&entry.year, tok_lower)
        || contains_ci(&entry.title, tok_lower)
    {
        return true;
    }

    if let Some(journal) = entry
        .csl_json
        .get("container-title")
        .and_then(|v| v.as_str())
    {
        if contains_ci(journal, tok_lower) {
            return true;
        }
    }

    if let Some(doi) = entry.csl_json.get("DOI").and_then(|v| v.as_str()) {
        if contains_ci(doi, tok_lower) {
            return true;
        }
    }

    if let Some(ck) = entry.csl_json.get("citation-key").and_then(|v| v.as_str()) {
        if contains_ci(ck, tok_lower) {
            return true;
        }
    }

    if let Some(authors) = entry.csl_json.get("author").and_then(|v| v.as_array()) {
        for p in authors {
            for field in ["family", "given", "literal"] {
                if let Some(s) = p.get(field).and_then(|x| x.as_str()) {
                    if contains_ci(s, tok_lower) {
                        return true;
                    }
                }
            }
        }
    }

    false
}

fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let nb = needle_lower.as_bytes();
        return haystack
            .as_bytes()
            .windows(nb.len())
            .any(|w| w.eq_ignore_ascii_case(nb));
    }
    'outer: for (start, _) in haystack.char_indices() {
        let mut h_chars = haystack[start..].chars().flat_map(|c| c.to_lowercase());
        for n_ch in needle_lower.chars() {
            match h_chars.next() {
                Some(h_ch) if h_ch == n_ch => {}
                _ => continue 'outer,
            }
        }
        return true;
    }
    false
}

/// Parses a BibTeX `.bib` document into normalized [`BibEntry`] records.
pub fn parse_bibtex(input: &str) -> Result<Vec<BibEntry>, CiteError> {
    let text = input.trim_start_matches('\u{FEFF}');
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut entries = Vec::new();

    while i < bytes.len() {
        if bytes[i] != b'@' {
            i += 1;
            continue;
        }
        i += 1;
        let type_start = i;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
        {
            i += 1;
        }
        let entry_type = text[type_start..i].trim().to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || (bytes[i] != b'{' && bytes[i] != b'(') {
            continue;
        }
        let open_ch = bytes[i];
        let close_ch = if open_ch == b'{' { b'}' } else { b')' };
        i += 1;
        let body_start = i;
        let mut depth = 1usize;
        let mut in_quotes = false;
        while i < bytes.len() && depth > 0 {
            let b = bytes[i];
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == b'"' && depth == 1 {
                in_quotes = !in_quotes;
            } else if !in_quotes {
                if b == open_ch {
                    depth += 1;
                } else if b == close_ch {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            i += 1;
        }
        if depth != 0 {
            return Err(CiteError::BibParse(format!(
                "unterminated @{entry_type} BibTeX entry near byte {body_start}"
            )));
        }
        let body = &text[body_start..i];
        i += 1;

        if matches!(entry_type.as_str(), "comment" | "preamble" | "string") {
            continue;
        }
        if let Some(entry) = parse_bibtex_body(&entry_type, body)? {
            entries.push(entry);
        }
    }

    Ok(entries)
}

fn parse_bibtex_body(entry_type: &str, body: &str) -> Result<Option<BibEntry>, CiteError> {
    let Some(comma_idx) = body.find(',') else {
        return Ok(None);
    };
    let key = body[..comma_idx].trim().to_string();
    if key.is_empty() {
        return Ok(None);
    }

    let mut rest = &body[comma_idx + 1..];
    let mut fields: HashMap<String, String> = HashMap::new();

    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(stripped) = rest.strip_prefix(',') {
            rest = stripped;
            continue;
        }
        let Some(eq_idx) = rest.find('=') else {
            break;
        };
        let fname = rest[..eq_idx].trim().to_ascii_lowercase();
        rest = rest[eq_idx + 1..].trim_start();
        let (raw_val, after_val) = read_bibtex_value(rest)?;
        fields.insert(fname, collapse_whitespace(&strip_latex_braces(&raw_val)));
        rest = after_val;
    }

    let title = fields.get("title").cloned().unwrap_or_default();
    let year = fields
        .get("year")
        .or_else(|| fields.get("date"))
        .and_then(|s| extract_year(s))
        .unwrap_or_default();

    let (authors, mut first_author) =
        parse_bibtex_authors(fields.get("author").map(String::as_str).unwrap_or(""));
    if first_author.is_empty() {
        first_author = "Unknown".to_string();
    }

    let uri = format!("urn:wordx:bibtex:{key}");
    let mut csl = Map::new();
    csl.insert("id".to_string(), json!(uri));
    csl.insert("type".to_string(), json!(bibtex_type_to_csl(entry_type)));
    if !title.is_empty() {
        csl.insert("title".to_string(), json!(title));
    }
    insert_opt(
        &mut csl,
        "container-title",
        fields.get("journal").or_else(|| fields.get("booktitle")),
    );
    insert_opt(
        &mut csl,
        "container-title-short",
        fields.get("shortjournal"),
    );
    insert_opt(&mut csl, "volume", fields.get("volume"));
    insert_opt(
        &mut csl,
        "issue",
        fields.get("number").or_else(|| fields.get("issue")),
    );
    insert_opt(&mut csl, "page", fields.get("pages"));
    insert_opt(&mut csl, "DOI", fields.get("doi"));
    insert_opt(&mut csl, "URL", fields.get("url"));
    insert_opt(&mut csl, "publisher", fields.get("publisher"));
    insert_opt(
        &mut csl,
        "_record_number",
        fields
            .get("note")
            .filter(|n| n.starts_with('#'))
            .map(|n| n.trim_start_matches('#').to_string())
            .as_ref(),
    );

    if !authors.is_empty() {
        csl.insert("author".to_string(), Value::Array(authors));
    }
    if let Ok(y) = year.parse::<i64>() {
        csl.insert("issued".to_string(), json!({ "date-parts": [[y]] }));
    }

    Ok(Some(BibEntry {
        key,
        uri,
        title,
        first_author,
        year,
        csl_json: Value::Object(csl),
    }))
}

fn read_bibtex_value(input: &str) -> Result<(String, &str), CiteError> {
    let mut rest = input.trim_start();
    let mut combined = String::new();

    loop {
        if rest.starts_with('{') {
            let bytes = rest.as_bytes();
            let mut i = 1usize;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'{' {
                    depth += 1;
                } else if bytes[i] == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                i += 1;
            }
            if depth != 0 {
                return Err(CiteError::BibParse("unclosed '{' in BibTeX value".into()));
            }
            combined.push_str(&rest[1..i]);
            rest = rest[i + 1..].trim_start();
        } else if rest.starts_with('"') {
            let bytes = rest.as_bytes();
            let mut i = 1usize;
            let mut depth = 0usize;
            while i < bytes.len() {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'{' {
                    depth += 1;
                } else if bytes[i] == b'}' && depth > 0 {
                    depth -= 1;
                } else if bytes[i] == b'"' && depth == 0 {
                    break;
                }
                i += 1;
            }
            if i >= bytes.len() {
                return Err(CiteError::BibParse("unclosed '\"' in BibTeX value".into()));
            }
            combined.push_str(&rest[1..i]);
            rest = rest[i + 1..].trim_start();
        } else {
            let end = rest.find([',', '#', '\n', '\r']).unwrap_or(rest.len());
            combined.push_str(rest[..end].trim());
            rest = rest[end..].trim_start();
        }

        if let Some(after_hash) = rest.strip_prefix('#') {
            rest = after_hash.trim_start();
        } else {
            break;
        }
    }

    Ok((combined, rest))
}

fn parse_bibtex_authors(raw: &str) -> (Vec<Value>, String) {
    if raw.trim().is_empty() {
        return (Vec::new(), String::new());
    }
    let mut authors = Vec::new();
    let mut first_family = String::new();

    for part in split_authors_and(raw) {
        let trimmed = strip_latex_braces(part.trim());
        if trimmed.is_empty() {
            continue;
        }
        let (family, given) = split_person_name(&trimmed);
        if first_family.is_empty() {
            first_family = family.clone();
        }
        if given.is_empty() {
            authors.push(json!({ "literal": family }));
        } else {
            authors.push(json!({ "family": family, "given": given }));
        }
    }

    (authors, first_family)
}

fn split_authors_and(raw: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut last = 0usize;
    let lower = raw.to_ascii_lowercase();
    let mut idx = 0usize;
    while let Some(pos) = lower[idx..].find(" and ") {
        let abs = idx + pos;
        parts.push(&raw[last..abs]);
        last = abs + 5;
        idx = last;
    }
    parts.push(&raw[last..]);
    parts
}

fn split_person_name(name: &str) -> (String, String) {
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

/// Parses an RIS `.ris` bibliography export (EndNote, NoteExpress, Mendeley, Zotero, CNKI).
pub fn parse_ris(input: &str) -> Result<Vec<BibEntry>, CiteError> {
    let text = input.trim_start_matches('\u{FEFF}');
    let mut entries = Vec::new();
    let mut used_keys: HashSet<String> = HashSet::new();

    #[derive(Default)]
    struct RisRec {
        ty: String,
        id: Option<String>,
        authors: Vec<String>,
        title: Option<String>,
        journal: Option<String>,
        short_journal: Option<String>,
        year_raw: Option<String>,
        volume: Option<String>,
        issue: Option<String>,
        sp: Option<String>,
        ep: Option<String>,
        doi: Option<String>,
        url: Option<String>,
        publisher: Option<String>,
        active: bool,
    }

    let mut rec = RisRec::default();
    let mut last_tag: Option<String> = None;

    let flush = |rec: &mut RisRec, entries: &mut Vec<BibEntry>, used_keys: &mut HashSet<String>| {
        if !rec.active {
            return;
        }
        let title = rec.title.take().unwrap_or_default();
        let year = rec
            .year_raw
            .as_deref()
            .and_then(extract_year)
            .unwrap_or_default();

        let mut csl_authors = Vec::new();
        let mut first_author = String::new();
        for a in rec.authors.drain(..) {
            let (fam, giv) = split_person_name(&a);
            if first_author.is_empty() {
                first_author = fam.clone();
            }
            if giv.is_empty() {
                csl_authors.push(json!({ "literal": fam }));
            } else {
                csl_authors.push(json!({ "family": fam, "given": giv }));
            }
        }
        if first_author.is_empty() {
            first_author = "Unknown".to_string();
        }

        let base_key = rec
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                let alpha: String = first_author
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .collect();
                let prefix = if alpha.is_empty() { "Ref" } else { &alpha };
                format!("{prefix}{year}")
            });

        let mut key = base_key.clone();
        let mut suffix = 2usize;
        while used_keys.contains(&key) {
            key = format!("{base_key}_{suffix}");
            suffix += 1;
        }
        used_keys.insert(key.clone());

        let page = match (rec.sp.take(), rec.ep.take()) {
            (Some(s), Some(e)) if !e.is_empty() => Some(format!("{s}-{e}")),
            (Some(s), _) => Some(s),
            _ => None,
        };

        let uri = format!("urn:wordx:ris:{key}");
        let mut csl = Map::new();
        csl.insert("id".to_string(), json!(uri));
        csl.insert("type".to_string(), json!(ris_type_to_csl(&rec.ty)));
        if !title.is_empty() {
            csl.insert("title".to_string(), json!(title));
        }
        insert_opt(&mut csl, "container-title", rec.journal.as_ref());
        insert_opt(
            &mut csl,
            "container-title-short",
            rec.short_journal.as_ref(),
        );
        insert_opt(&mut csl, "volume", rec.volume.as_ref());
        insert_opt(&mut csl, "issue", rec.issue.as_ref());
        insert_opt(&mut csl, "page", page.as_ref());
        insert_opt(&mut csl, "DOI", rec.doi.as_ref());
        insert_opt(&mut csl, "URL", rec.url.as_ref());
        insert_opt(&mut csl, "publisher", rec.publisher.as_ref());
        if let Some(ref raw_id) = rec.id {
            let trimmed = raw_id.trim();
            if !trimmed.is_empty() {
                csl.insert("_record_number".to_string(), json!(trimmed));
            }
        }
        if !csl_authors.is_empty() {
            csl.insert("author".to_string(), Value::Array(csl_authors));
        }
        if let Ok(y) = year.parse::<i64>() {
            csl.insert("issued".to_string(), json!({ "date-parts": [[y]] }));
        }

        entries.push(BibEntry {
            key,
            uri,
            title,
            first_author,
            year,
            csl_json: Value::Object(csl),
        });
        *rec = RisRec::default();
    };

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some((tag, val)) = parse_ris_line(line) {
            last_tag = Some(tag.to_string());
            match tag {
                "TY" => {
                    if rec.active {
                        flush(&mut rec, &mut entries, &mut used_keys);
                    }
                    rec.active = true;
                    rec.ty = val.to_string();
                }
                "ER" => {
                    flush(&mut rec, &mut entries, &mut used_keys);
                    last_tag = None;
                }
                "ID" if rec.active && !val.is_empty() => rec.id = Some(val.to_string()),
                "AU" | "A1" if rec.active && !val.is_empty() => rec.authors.push(val.to_string()),
                "TI" | "T1" if rec.active && !val.is_empty() => {
                    if rec.title.is_none() || tag == "TI" {
                        rec.title = Some(val.to_string());
                    }
                }
                "JO" | "JF" | "T2" if rec.active && !val.is_empty() => {
                    if tag == "JF" && rec.journal.is_none() {
                        rec.journal = Some(val.to_string());
                    } else if tag == "T2" && rec.journal.is_none() {
                        rec.journal = Some(val.to_string());
                    } else if tag == "JO" {
                        if rec.journal.is_none() {
                            rec.journal = Some(val.to_string());
                        } else {
                            rec.short_journal = Some(val.to_string());
                        }
                    }
                }
                "PY" | "Y1" if rec.active && !val.is_empty() => {
                    if rec.year_raw.is_none() || tag == "PY" {
                        rec.year_raw = Some(val.to_string());
                    }
                }
                "VL" if rec.active && !val.is_empty() => rec.volume = Some(val.to_string()),
                "IS" if rec.active && !val.is_empty() => rec.issue = Some(val.to_string()),
                "SP" if rec.active && !val.is_empty() => rec.sp = Some(val.to_string()),
                "EP" if rec.active && !val.is_empty() => rec.ep = Some(val.to_string()),
                "DO" if rec.active && !val.is_empty() => rec.doi = Some(val.to_string()),
                "UR" if rec.active && !val.is_empty() => rec.url = Some(val.to_string()),
                "PB" if rec.active && !val.is_empty() => rec.publisher = Some(val.to_string()),
                _ => {}
            }
        } else if rec.active && !line.trim().is_empty() {
            if matches!(last_tag.as_deref(), Some("TI" | "T1")) {
                if let Some(ref mut t) = rec.title {
                    t.push(' ');
                    t.push_str(line.trim());
                }
            }
        }
    }

    flush(&mut rec, &mut entries, &mut used_keys);
    Ok(entries)
}

fn parse_ris_line(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    if bytes.len() >= 6
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1].is_ascii_alphanumeric()
        && bytes[2] == b' '
        && bytes[3] == b' '
        && bytes[4] == b'-'
    {
        let tag = &line[..2];
        let val = line[5..].trim();
        return Some((tag, val));
    }
    None
}

fn strip_latex_braces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch != '{' && ch != '}' {
            out.push(ch);
        }
    }
    out
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn insert_opt(map: &mut Map<String, Value>, key: &str, val: Option<&String>) {
    if let Some(v) = val {
        let t = v.trim();
        if !t.is_empty() {
            map.insert(key.to_string(), json!(t));
        }
    }
}

fn extract_year(raw: &str) -> Option<String> {
    for win in raw.as_bytes().windows(4) {
        if win.iter().all(|b| b.is_ascii_digit()) {
            let s = std::str::from_utf8(win).ok()?;
            if let Ok(y) = s.parse::<u16>() {
                if (1800..=2100).contains(&y) {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn bibtex_type_to_csl(ty: &str) -> &'static str {
    match ty {
        "article" => "article-journal",
        "book" => "book",
        "incollection" | "inbook" => "chapter",
        "inproceedings" | "conference" => "paper-conference",
        "phdthesis" | "mastersthesis" => "thesis",
        "techreport" => "report",
        "misc" | "online" => "webpage",
        _ => "article-journal",
    }
}

fn ris_type_to_csl(ty: &str) -> &'static str {
    match ty.trim() {
        "JOUR" => "article-journal",
        "BOOK" => "book",
        "CHAP" => "chapter",
        "CONF" | "CPAPER" => "paper-conference",
        "THES" => "thesis",
        "RPRT" => "report",
        "ELEC" => "webpage",
        _ => "article-journal",
    }
}

/// Parses a CSL-JSON document (`[...]` or `{ "items": [...] }`) into normalized [`BibEntry`] records.
pub fn parse_csl_json(input: &str) -> Result<Vec<BibEntry>, CiteError> {
    let text = input.trim_start_matches('\u{FEFF}').trim();
    if text.is_empty() {
        return Ok(Vec::new());
    }
    let root: Value = serde_json::from_str(text)?;
    parse_csl_value(&root)
}

pub(crate) fn parse_csl_value(root: &Value) -> Result<Vec<BibEntry>, CiteError> {
    let items: Vec<Value> = match root {
        Value::Array(arr) => arr.clone(),
        Value::Object(map) => {
            if let Some(arr) = map.get("items").and_then(|v| v.as_array()) {
                arr.clone()
            } else if map.contains_key("title")
                || map.contains_key("author")
                || map.contains_key("id")
                || map.contains_key("citation-key")
                || map.contains_key("citekey")
            {
                vec![Value::Object(map.clone())]
            } else {
                return Err(CiteError::BibParse(
                    "CSL-JSON must be an array of items or an object with 'items'".into(),
                ));
            }
        }
        _ => {
            return Err(CiteError::BibParse(
                "CSL-JSON root must be an array or object".into(),
            ));
        }
    };

    let mut entries = Vec::with_capacity(items.len());
    let mut used_keys: HashSet<String> = HashSet::new();
    for item in items {
        let obj = item.as_object().ok_or_else(|| {
            CiteError::BibParse("each CSL-JSON entry must be a JSON object".into())
        })?;
        entries.push(csl_object_to_bib_entry(obj, &mut used_keys));
    }
    Ok(entries)
}

pub(crate) fn csl_object_to_bib_entry(
    obj: &Map<String, Value>,
    used_keys: &mut HashSet<String>,
) -> BibEntry {
    let mut csl = obj.clone();

    if let Some(note_str) = obj.get("note").and_then(|v| v.as_str()) {
        let meta = crate::zotero_db::parse_zotero_extra(note_str);
        if let Some(ck) = meta.citation_key {
            csl.entry("citation-key".to_string())
                .or_insert_with(|| json!(ck));
        }
        if let Some(doi) = meta.doi {
            csl.entry("DOI".to_string()).or_insert_with(|| json!(doi));
        }
        if let Some(url) = meta.csl_vars.get("URL") {
            csl.entry("URL".to_string()).or_insert_with(|| json!(url));
        }
    }

    // Normalize Better BibTeX `citekey` alias if `citation-key` is absent.
    if !csl.contains_key("citation-key") {
        if let Some(ck) = obj
            .get("citekey")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            csl.insert("citation-key".to_string(), json!(ck));
        }
    }

    let title = csl
        .get("title")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    let first_author = extract_csl_first_author(&csl);
    let year = extract_csl_item_year(&csl);

    let explicit_citekey = csl
        .get("citation-key")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_start_matches('@').trim().to_string())
        .filter(|s| !s.is_empty());

    let id_str = csl.get("id").and_then(|v| match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    });
    let key_from_id = id_str.as_deref().and_then(|raw| {
        if let Some(k) = raw
            .strip_prefix("urn:wordx:bibtex:")
            .or_else(|| raw.strip_prefix("urn:wordx:ris:"))
            .or_else(|| raw.strip_prefix("urn:wordx:csljson:"))
        {
            let k = k.trim();
            if k.is_empty() {
                None
            } else {
                Some(k.to_string())
            }
        } else if !raw.contains('/') && !raw.contains(' ') {
            Some(raw.to_string())
        } else {
            None
        }
    });

    let base_key = explicit_citekey.or(key_from_id).unwrap_or_else(|| {
        let alpha: String = first_author
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect();
        let prefix = if alpha.is_empty() { "Ref" } else { &alpha };
        format!("{prefix}{year}")
    });
    let base_key = if base_key.is_empty() {
        "Ref".to_string()
    } else {
        base_key
    };

    let mut key = base_key.clone();
    let mut suffix = 2usize;
    while used_keys.contains(&key) {
        key = format!("{base_key}_{suffix}");
        suffix += 1;
    }
    used_keys.insert(key.clone());

    let uri = id_str
        .as_deref()
        .filter(|s| s.starts_with("http://") || s.starts_with("https://") || s.starts_with("urn:"))
        .map(str::to_string)
        .unwrap_or_else(|| format!("urn:wordx:csljson:{key}"));

    if !csl.contains_key("id") {
        csl.insert("id".to_string(), json!(uri));
    }
    if csl
        .get("type")
        .and_then(|v| v.as_str())
        .is_none_or(|s| s.trim().is_empty())
    {
        csl.insert("type".to_string(), json!("article-journal"));
    }

    BibEntry {
        key,
        uri,
        title,
        first_author,
        year,
        csl_json: Value::Object(csl),
    }
}

fn extract_csl_first_author(csl: &Map<String, Value>) -> String {
    if let Some(arr) = csl
        .get("author")
        .or_else(|| csl.get("editor"))
        .and_then(|v| v.as_array())
    {
        if let Some(first) = arr.first() {
            if let Some(name) = first
                .get("family")
                .or_else(|| first.get("literal"))
                .or_else(|| first.get("name"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return name.to_string();
            }
        }
    }
    "Unknown".to_string()
}

fn extract_csl_item_year(csl: &Map<String, Value>) -> String {
    if let Some(issued) = csl.get("issued") {
        if let Some(dp) = issued
            .get("date-parts")
            .and_then(|v| v.as_array())
            .and_then(|outer| outer.first())
            .and_then(|inner| inner.as_array())
            .and_then(|parts| parts.first())
        {
            match dp {
                Value::Number(n) => return n.to_string(),
                Value::String(s) if !s.trim().is_empty() => {
                    return extract_year(s).unwrap_or_else(|| s.trim().to_string());
                }
                _ => {}
            }
        }
        if let Some(lit) = issued
            .get("literal")
            .or_else(|| issued.get("raw"))
            .and_then(|v| v.as_str())
        {
            if let Some(y) = extract_year(lit) {
                return y;
            }
        }
    }
    if let Some(y) = csl.get("year") {
        match y {
            Value::Number(n) => return n.to_string(),
            Value::String(s) => {
                if let Some(yr) = extract_year(s) {
                    return yr;
                }
            }
            _ => {}
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn parses_bibtex_nested_braces_and_multiple_authors() {
        let bib = r#"
@article{Frierson2013,
  author = {Frierson, Dargan M. W. and Hwang, {Yen-Ting} and Battisti, David S.},
  title = {Contribution of {Ocean Overturning} Circulation to Tropical Rainfall Peak},
  journal = {Nature Geoscience},
  year = {2013},
  volume = {6},
  number = {11},
  pages = {940--944},
  doi = {10.1038/ngeo1987}
}
"#;
        let entries = parse_bibtex(bib).unwrap();
        assert_eq!(entries.len(), 1);
        let e = &entries[0];
        assert_eq!(e.key, "Frierson2013");
        assert_eq!(e.first_author, "Frierson");
        assert_eq!(e.year, "2013");
        assert_eq!(
            e.title,
            "Contribution of Ocean Overturning Circulation to Tropical Rainfall Peak"
        );
        assert_eq!(e.csl_json["author"].as_array().unwrap().len(), 3);
        assert_eq!(e.csl_json["DOI"], "10.1038/ngeo1987");
    }

    #[test]
    fn parses_ris_with_id_pages_and_renders_endnote_temp() {
        let ris = "\
TY  - JOUR
ID  - 42
AU  - Frierson, Dargan M. W.
AU  - Kang, Sarah M.
TI  - Contribution of ocean overturning circulation
JO  - Nature Geoscience
PY  - 2013/11//
VL  - 6
IS  - 11
SP  - 940
EP  - 944
DO  - 10.1038/ngeo1987
ER  -
";
        let entries = parse_ris(ris).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].key, "42");
        assert_eq!(entries[0].first_author, "Frierson");
        assert_eq!(entries[0].year, "2013");
        assert_eq!(entries[0].csl_json["page"], "940-944");

        let xml =
            EndnoteTempBuilder::build_temp_xml_styled(&entries, &RunStyle::default()).unwrap();
        assert!(xml.contains("{Frierson, 2013 #42}"));
    }

    #[test]
    fn bib_file_backend_searches_and_gets_by_keys() {
        let _dir_guard = crate::TempDirGuard::create_unique("wordx_bib_phase3");
        let dir = _dir_guard.path();
        let path = dir.join("wordx_test_bib_phase3.bib");
        fs::write(
            &path,
            "@article{Kim2026,\n author={Kim, H.},\n title={Adaptive shift},\n journal={Science},\n year={2026}\n}\n",
        )
        .unwrap();

        let backend = BibFileBackend::open(&path).unwrap();
        let hits = backend.search_entries("Kim 2026", 5);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, "Kim2026");
        let exact = backend.get_by_keys(&["Kim2026"]).unwrap();
        assert_eq!(exact[0].title, "Adaptive shift");
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn bib_and_ris_search_parity_unicode_and_multi_token() {
        let _dir_guard = crate::TempDirGuard::create_unique("wordx_bib_ris_parity");
        let dir = _dir_guard.path();
        let bib_path = dir.join("wordx_test_bib_parity_issue18.bib");
        let ris_path = dir.join("wordx_test_ris_parity_issue18.ris");

        fs::write(
            &bib_path,
            concat!(
                "@article{Mueller2024,\n",
                "  author={M\\\"uller, Hans and Li, Wei},\n",
                "  title={50\\%_growth in climate models},\n",
                "  journal={Nature Climate Change},\n",
                "  year={2024},\n",
                "  doi={10.1038/s41558-024-0001}\n",
                "}\n",
                "@article{MuellerReal2024,\n",
                "  author={Müller, Hans},\n",
                "  title={气候变化下的Électricité分析},\n",
                "  journal={Science},\n",
                "  year={2024}\n",
                "}\n",
            ),
        )
        .unwrap();

        fs::write(
            &ris_path,
            "TY  - JOUR\nID  - R1\nAU  - Müller, Hans\nTI  - 气候变化下的Électricité分析\nJO  - Science\nPY  - 2024\nER  -\n",
        )
        .unwrap();

        let bib_backend = BibFileBackend::open(&bib_path).unwrap();
        let ris_backend = BibFileBackend::open(&ris_path).unwrap();

        let bib_hits = bib_backend.search_entries("müller 气候 électricité 2024", 10);
        let ris_hits = ris_backend.search_entries("müller 气候 électricité 2024", 10);
        assert_eq!(bib_hits.len(), 1);
        assert_eq!(ris_hits.len(), 1);
        assert_eq!(bib_hits[0].key, "MuellerReal2024");
        assert_eq!(ris_hits[0].key, "R1");

        // Non-matching multi-token AND must return empty
        assert!(
            bib_backend
                .search_entries("Müller Nature 2024", 10)
                .is_empty()
        );
        // DOI + journal + given name multi-token matching
        let doi_hits = bib_backend.search_entries("Wei 10.1038 climate", 10);
        assert_eq!(doi_hits.len(), 1);
        assert_eq!(doi_hits[0].key, "Mueller2024");

        let _ = fs::remove_file(&bib_path);
        let _ = fs::remove_file(&ris_path);
    }

    #[test]
    fn parses_csl_json_array_and_items_wrapper_and_resolves_citekeys() {
        let arr_json = r#"[
          {
            "id": "http://zotero.org/users/99/items/ABCD1234",
            "citation-key": "Smith2024",
            "type": "article-journal",
            "title": "Adaptive Mesh Contraction",
            "author": [{ "family": "Smith", "given": "Alice" }],
            "container-title": "Nature Climate Change",
            "volume": "14",
            "issue": "2",
            "page": "123-130",
            "DOI": "10.1038/s41558-024-0001",
            "issued": { "date-parts": [[2024]] }
          },
          {
            "id": "item2",
            "type": "book",
            "title": "Monsoon Variability",
            "author": [{ "literal": "张三" }],
            "note": "Citation Key: Zhang2023\nDOI: 10.1000/test.2023",
            "issued": { "literal": "2023-05" }
          }
        ]"#;
        let parsed = parse_csl_json(arr_json).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].key, "Smith2024");
        assert_eq!(parsed[0].uri, "http://zotero.org/users/99/items/ABCD1234");
        assert_eq!(parsed[0].first_author, "Smith");
        assert_eq!(parsed[0].year, "2024");
        assert_eq!(parsed[1].key, "Zhang2023");
        assert_eq!(parsed[1].year, "2023");
        assert_eq!(parsed[1].csl_json["DOI"], "10.1000/test.2023");

        let _dir_guard = crate::TempDirGuard::create_unique("wordx_csl_issue77");
        let dir = _dir_guard.path();
        let json_path = dir.join("wordx_test_csl_issue77.json");
        fs::write(&json_path, format!(r#"{{ "items": {arr_json} }}"#)).unwrap();
        let backend = BibFileBackend::open(&json_path).unwrap();
        assert_eq!(backend.entries().len(), 2);
        let hits = backend.search_entries("Smith 10.1038", 5);
        assert_eq!(hits.len(), 1);
        let resolved = backend.get_by_keys(&["@Smith2024", "Zhang2023"]).unwrap();
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].title, "Adaptive Mesh Contraction");
        let _ = fs::remove_file(&json_path);
    }

    #[test]
    fn bib_file_backend_opens_utf8_and_utf16le_bom_bib_ris_and_json() {
        let _dir_guard = crate::TempDirGuard::create_unique("wordx_bib_bom");
        let dir = _dir_guard.path();

        let encode_le = |s: &str| -> Vec<u8> {
            let mut out = vec![0xFF, 0xFE];
            for u in s.encode_utf16() {
                out.extend_from_slice(&u.to_le_bytes());
            }
            out
        };

        let bib = "@article{BomBib2025,\r\n  author = {Ada Lovelace},\r\n  title = {Analytical Engine},\r\n  year = {2025}\r\n}\r\n";
        let mut bib_u8_bom = vec![0xEF, 0xBB, 0xBF];
        bib_u8_bom.extend_from_slice(bib.as_bytes());
        let bib_u8_path = dir.join("u8.bib");
        let bib_le_path = dir.join("le.bib");
        fs::write(&bib_u8_path, &bib_u8_bom).unwrap();
        fs::write(&bib_le_path, encode_le(bib)).unwrap();
        assert_eq!(
            BibFileBackend::open(&bib_u8_path).unwrap().entries()[0].key,
            "BomBib2025"
        );
        assert_eq!(
            BibFileBackend::open(&bib_le_path).unwrap().entries()[0].key,
            "BomBib2025"
        );

        let ris = "TY  - JOUR\r\nID  - BomRis2025\r\nAU  - Lovelace, Ada\r\nTI  - Notes on the Engine\r\nPY  - 2025\r\nER  -\r\n";
        let ris_le_path = dir.join("le.ris");
        fs::write(&ris_le_path, encode_le(ris)).unwrap();
        assert_eq!(
            BibFileBackend::open(&ris_le_path).unwrap().entries()[0].key,
            "BomRis2025"
        );

        let csl = r#"[{"id":"bom1","citation-key":"BomJson2025","type":"article-journal","title":"BOM CSL","issued":{"date-parts":[[2025]]}}]"#;
        let mut json_u8_bom = vec![0xEF, 0xBB, 0xBF];
        json_u8_bom.extend_from_slice(csl.as_bytes());
        let json_u8_path = dir.join("u8.json");
        let json_le_path = dir.join("le.json");
        fs::write(&json_u8_path, &json_u8_bom).unwrap();
        fs::write(&json_le_path, encode_le(csl)).unwrap();
        assert_eq!(
            BibFileBackend::open(&json_u8_path).unwrap().entries()[0].key,
            "BomJson2025"
        );
        assert_eq!(
            BibFileBackend::open(&json_le_path).unwrap().entries()[0].key,
            "BomJson2025"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
